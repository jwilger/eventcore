# FoundationDB (#243): defer first-party support

The ordering design works without a counter. The blockers are safe native-client ownership, enforcing immutable history and testing recovery on a real cluster. No version is supported. Evaluation target: matching Linux client/server [7.3.80](https://apple.github.io/foundationdb/release-notes/release-notes-730.html), API 730, Rust `foundationdb` [0.9.2 with `fdb-7_3`](https://docs.rs/crate/foundationdb/0.9.2/features), against the [workspace contract](../guide/src/how-to/custom-backend.md).

## Append and resume

Use disjoint tuple prefixes in one database. Normally read **all** `H(stream)` heads (absent = 0) at one read version, not snapshot-mode reads that omit conflicts. Compare even read-only participants. On mismatch discard everything and return `VersionConflict { stream_id, expected, actual }` for a mismatching head. With no events, return after validation: the common read version is the linearization point, not a pretend commit. With no expectations either, this is vacuous.

In emission order increment each stream's local version, set immutable `E(stream,version) → (type,raw JSON)` and use `SET_VERSIONSTAMPED_KEY` for `G(stamp,ordinal) → (stream,version)`; set each changed head once. Use the [C mutation format](https://apple.github.io/foundationdb/api-c.html) (ten placeholder bytes and a trailing four-byte little-endian offset) via Rust [`atomic_op`](https://docs.rs/foundationdb/0.9.2/foundationdb/struct.Transaction.html). One commit publishes all or none. A competing head write since the read invalidates the transaction, including a change to a read-only participant. On definite retryable abort (e.g. 1020) use bounded backoff and redo **all** reads with the original expectations; a storage conflict alone isn't a stale decision. See [isolation and retries](https://apple.github.io/foundationdb/developer-guide.html).

The stamp is the big-endian 8-byte commit version **and** 2-byte serialization order within that version. Append a checked big-endian 6-byte zero-based ordinal to form the exact 16 UUID bytes of `StreamPosition`; don't set UUID flags. A consistent read seeing a stamp sees the entire committed prefix through it; an unfinished earlier starter cannot later publish a lower stamp. Thus scanning strictly after the full checkpoint includes remaining siblings and every later commit, even across restarts. Never infer adjacency. Capture the last visible key as a drain bound. Resolve pointers in order, apply historical type and stream filters before limiting, continue past unmatched pages and surface selected decode failures at their positions. A missing pointer target is corruption, not EOF.

For a long stream read `H` once, then range-read `(last,H]` in fresh short transactions, checking continuity. Append-only rows make later snapshots safe without holding an old read version. Restrict writes to a trusted service: ordinary key writes can replace or clear history. Require a tested access boundary excluding raw writers, clears and restores under live cursors before claiming database-level protection.

## Limits, failures and leadership

[Limits](https://apple.github.io/foundationdb/known-limitations.html): design below five seconds from first read, 10,000-byte keys, 100,000-byte values and 10,000,000 affected bytes (including mutations and conflict ranges, not read values). Check encoded sizes, including prefixes and metadata; reject oversized envelopes rather than storing external blobs. Use `get_approximate_size` with margin, not as a guarantee. Never split an append. Preserve size, timeout, exhausted retry and other failures as operation-specific `StoreFailure` with cause.

[1021 `commit_unknown_result`](https://apple.github.io/foundationdb/api-error-codes.html) is not a definite abort. Stop automatic retries; expose indeterminate commit failure. For recoverable submissions require a durable caller operation ID and request fingerprint: normally read and conditionally create a receipt in the same transaction, returning prior success only on exact match. Retry only through that protocol (absence alone doesn't disprove an in-flight commit). Budget receipt bytes separately. Without a stable ID, reconcile before resubmission; a newer head cannot identify the winner.

Per projector, `try_acquire` transactionally claim a fresh epoch and heartbeat; only confirmed occupancy is contention. A standby can take over via compare-and-set after observing an unchanged heartbeat for a lease interval on a monotonic clock. Renew and `check_leadership` against that epoch; stop on loss or uncertainty. `save_checkpoint_on_session` must read the epoch and write progress in one transaction on **every** attempt, never fall back to an unguarded save. Allow rewind on rebuild. Release only the matching epoch; cancellation needs no async Drop. After crash or ambiguous save, reacquire and reload durable progress. A paused worker can still perform external effects: require sink fencing or idempotency by position, not exactly-once claims. After database rollback isolate a new source generation and rebuild projections.

## Reproduce the design check

Run this block with `python3 -` (tested with CPython 3.14.8). This is a serializable **model**, not an FDB run. It assumes atomic visibility, forces a shared commit version, reverses completion relative to start, and checks every checkpoint cut. Byte counts are lower bounds, not client measurements.

```python
from uuid import UUID
heads, log = {}, {}
def commit(expected, events, version, order):
    for s, v in expected.items():
        if heads.get(s, 0) != v:
            return s, v, heads.get(s, 0)
    stamp = version.to_bytes(8, 'big') + order.to_bytes(2, 'big')
    for i, s in enumerate(events):
        heads[s] = heads.get(s, 0) + 1
        log[UUID(bytes=stamp + i.to_bytes(6, 'big'))] = s + str(heads[s])

slow = {'a': 0, 'b': 0}
# Both transactions at version 70 become visible at the same read version.
commit({'c': 0}, 'cc', 70, 0)
commit({'d': 0}, 'd', 70, 1)
first_page = sorted(log)[:1]
assert [log[k] for k in sorted(log)] == ['c1', 'c2', 'd1']
# A delayed transaction becomes visible only at a later version.
commit(slow, 'aba', 71, 0)
keys = sorted(log)
assert [log[k] for k in keys] == ['c1', 'c2', 'd1', 'a1', 'b1', 'a2']
assert first_page == keys[:1]
for k in keys:
    assert [p for p in sorted(log) if p > k] == keys[keys.index(k)+1:]
before = heads.copy(), log.copy()
for events in ('', 'd', 'a'):
    assert commit({'d': 1, 'a': 0}, events, 72, 0) == ('a', 0, 2)
assert commit(heads.copy(), '', 72, 0) is None and before == (heads, log)
# 32-byte event key, 32-byte index key, 16-byte pointer, one 40-byte head
size = lambda n: 40 + n * (32 + 100000 + 32 + 16)
assert size(99) < 10000000 < size(100)
print(len(keys), size(99), size(100))  # 6 9907960 10008040
```

For N events on W written streams this costs `2N + W` mutations plus all head reads; replay adds one target lookup per index entry. The moving index tail can still concentrate load. Even 99 fitting the lower bound is not admission proof.

**Reconsider when** an owner can supply `libfdb_c`, cluster file and lifecycle management: [`boot`](https://docs.rs/foundationdb/0.9.2/foundationdb/fn.boot.html) is unsafe, once per process, with shutdown required; the workspace forbids unsafe code. Prefer an externally initialized database handle. Budget native packaging and upgrade CI, isolated subspaces on a real cluster, `eventcore_testing::backend_contract_tests!`, concurrent head races, forced lost replies, restart mid-page, long reads, limit probes, failover and stale-leader saves. None ran here.
