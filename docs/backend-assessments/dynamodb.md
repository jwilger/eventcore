# DynamoDB (#247): defer

A transactional frontier gives a resumable log but makes unrelated writers contend on one item. On-demand billing still helps idle services; it doesn't remove this ceiling or the cost of polling. Don't ship a first-party adapter on this evidence. No supported versions; design target is single-account, single-Region DynamoDB Standard, API `2012-08-10`, Rust [`aws-sdk-dynamodb` 1.82.0](https://docs.rs/aws-sdk-dynamodb/1.82.0/aws_sdk_dynamodb/types/error/struct.TransactionCanceledException.html), [current backend contract](../guide/src/how-to/custom-backend.md). No global-table failover assumption.

## One atomic request

Use base-table items with separate key namespaces. A missing stream head means zero; never delete heads. Build one [TransactWriteItems](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_TransactWriteItems.html) with a parallel action-to-purpose map:

- One conditional `Update` per written head, requiring the expected version and setting expected plus event count. For initial zero require a missing item. One `ConditionCheck` per **other** expected head using the same predicate. Never both actions on one item. With zero events send all checks together, no writes; only an empty expectation set with no events needs no call.
- For N > 0 strongly read the global frontier F (initialize to zero). Include an `Update` conditioned on F setting it to F+N. For each emitted event i (one-based), conditionally `Put` both `(stream, next version) → type + raw JSON` and `position F+i → stream + version`, requiring absent keys. Count versions independently per stream, preserving emission order. Use distinct position partition keys. No GSI. Guard overflow; encode positions as unsigned big-endian 128-bit UUID bytes, not UUIDv7 timestamps.
- Atomic cancellation leaves no partial rows. Request `ALL_OLD` on failed head conditions. For an ordered `ConditionalCheckFailed` on a head, use its returned version (zero for confirmed absence) to report `VersionConflict { stream_id, expected, actual }`. A stale head can also cause a duplicate event key. Never infer a stream conflict from that key, a frontier race or generic cancellation alone.

The Rust accessor can return an empty slice; AWS documentation warns against relying on populated reasons outside Java. If ambiguous after **definite cancellation**, revalidate all heads together with `TransactGetItems`; report only a witnessed mismatch at that new validation point, not a guessed failure-time value. If still current, replan frontier races, back off with jitter on transaction conflicts/throttling, and bound retries. Persistent unexplained collisions, malformed data, validation errors, permissions and exhausted retries are operation-specific `StoreFailure` with source. Verify reason ordering, returned images and checks-only transactions live before relying on them.

On lost response retry the **identical** request with the same `ClientRequestToken` only within the [ten-minute window](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/transaction-apis.html); a changed plan needs a fresh token after confirmed abort. Don't replan an unknown outcome. Beyond that window stop with an indeterminate failure and reconcile, or require a persistent caller ID plus a conditional receipt with request fingerprint in the same transaction (+1 action, bytes and write cost). A later head isn't proof of success.

## Why resume works and what it costs

[Streams propagation](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/transaction-apis.html) can interleave transactions. Use Streams only to wake workers. Strongly read F, then [strongly Get](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/HowItWorks.ReadConsistency.html) each position in `(checkpoint,F]` and its immutable target. Each committed CAS extends a contiguous prefix atomically; a delayed writer with an older F must abort, never fill a hole below a checkpoint. No multi-read snapshot needed. Stop on a missing row; never jump over it. Apply historical type and stream filters before limiting, scan past nonmatches and report selected decode errors at their positions. For individual streams likewise capture the head and read through that fixed version.

[Constraints](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Constraints.html): W written and R read-only streams cost `W + R + 2N + (N > 0)` distinct actions. Check ≤100 actions, key limits, ≤400 KiB per stored item including attribute names, and **≤4 MiB aggregate item size**, not serialized HTTP body size. Budget every distinct target: existing checked heads, updated heads and frontier, event and position rows. Use conservative schema bounds for existing items and the larger of old/new sizes per update; don't count only the attributes in the request. Bound potential failure images separately. A wire budget for expressions, escaping and base64 expansion is optional adapter policy, not that transaction limit. Reject before submission or propagate service validation as `StoreFailure`; never split. Only the trusted writer may mutate storage: conditional puts alone don't prevent privileged overwrite or delete. Require a tested append-only access boundary.

### Local transaction and recovery measurements

Run the [standalone probe](dynamodb-probe.py) from the repository root with `uv run --offline --no-project docs/backend-assessments/dynamodb-probe.py` after caching its inline dependencies (omit `--offline` for package installation only). CPython 3.14.8, Moto 5.2.7 `mock_aws`, boto3 1.45.11. The probe clears its process environment, disables AWS credential files and metadata, uses dummy keys and rejects socket connections and DNS lookups. It uses short string keys and `{}` payloads, not the proposed binary encoding.

- A checks-only transaction accepted absent A and B at version 2 without changing the table. Expecting B=0 instead failed both checks-only and an append to A with B read-only. In both, reason index 1 identified B and `ALL_OLD` returned `head:b`, version 2. Writing stale B failed at indices 1 (same image) and 3 (duplicate event, no image). All other slots had code `None`. Strong scans before and after every cancellation matched.
- Hold A,C,A planned at F=0. Commit B,B, consume B1 and persist checkpoint 1. Submitting the delayed plan failed at indices 2 (frontier image 2), 4 and 6 (occupied positions). Replan at 2; a fresh client reloaded checkpoint 1 and read exactly B2,A1,C1,A2. This tests resume across clients, not process durability, lease fencing or ambiguous commits.
- Three runs of 20 sequential four-event appends took 228.0/232.5/237.6 ms including planning. Draining all 80 in order took 110.9/109.7/108.2 ms respectively. SDK send hooks counted 20 transactions (1,926–1,946 body bytes each), 20 strong planning Gets and 161 strong drain Gets. All 20 `ReturnConsumedCapacity=TOTAL` responses per run had empty capacity lists, **not evidence of zero cost**.
- Force eight disjoint single-event plans at F=85 before submitting any. One committed, seven cancelled on frontier and position; sequential replans recovered all eight in order. That took 15 planning Gets and 15 transactions instead of eight each (excluding 14 diagnostic scans). This is a forced stale-plan schedule, not a measured AWS conflict rate. Moto timings include Python and emulator overhead; they cannot establish AWS throughput, billing, throttling or Rust SDK error behavior.

### Deterministic model (run with `python3 -`)

Enumerate all six merges of two ordered record pairs, then race two plans from the same frontier. Sizes are fixture assumptions, not SDK serialization measurements.

```python
from itertools import combinations
misses = 0
for slots in combinations(range(4), 2):
    a, b = iter([1, 2]), iter([3, 4])
    checkpoint = delivered = 0
    for i in range(4):
        p = next(a if i in slots else b)
        if p > checkpoint:  # unsafe: checkpoint max observed reserved position
            checkpoint, delivered = p, delivered + 1
    misses += delivered < 4
assert misses == 5

heads, log = {}, []
def apply(f, expected, events):
    for s, v in expected.items():
        if heads.get(s, 0) != v:
            return s, v, heads.get(s, 0)
    if events and f != len(log):
        return 'replan'
    for s in events:
        heads[s] = heads.get(s, 0) + 1
        log.append(s + str(heads[s]))

apply(0, {'b': 0}, 'bb')
checkpoint = 1
assert apply(0, {'a': 0, 'c': 0}, 'aca') == 'replan'
apply(2, {'a': 0, 'c': 0}, 'aca')
assert log[checkpoint:] == ['b2', 'a1', 'c1', 'a2']
before = heads.copy(), log.copy()
for events in ('', 'a', 'b'):
    assert apply(5, {'a': 2, 'b': 0}, events) == ('b', 0, 2)
assert apply(5, heads.copy(), '') is None and before == (heads, log)

def fits(updates, checks, events, wire, wire_cap=None):
    # Byte bounds: (before, after) per update including frontier;
    # existing checked items; (event, position) per emitted event.
    sizes = [max(pair) for pair in updates] + checks
    sizes += [size for pair in events for size in pair]
    return (len(sizes) <= 100 and max(sizes, default=0) <= 400*1024
            and sum(sizes) <= 4*1024**2
            and (wire_cap is None or wire <= wire_cap))
updates = [(64, 65), (64, 64)]
batch = [(1024, 64)] * 49
assert fits(updates, [], batch, 100000) and not fits(updates, [64], batch, 100000)
assert fits([], [64]*100, [], 30000) and not fits([], [64]*101, [], 30000)
assert not fits([(400000, 64), (64, 64)], [400000]*10, [(64, 64)], 5000)
assert not fits(updates, [], [(409601, 64)], 420000)
assert fits(updates, [], [(400000, 64)]*10, 5400000)
assert not fits(updates, [], [(400000, 64)]*10, 5400000, wire_cap=4*1024**2)
# one written stream, no read-only heads, all items <=1 KiB
n = 4
print(misses, 2*(1+1+2*n), 1+2*n, 1000//2)  # 5 20 9 500
```

**AWS estimates, not measurements.** [Capacity accounting](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/read-write-operations.html): four events cost 20 transactional write units (two per started KiB per written item), one strong frontier read to plan, and nine strong read units per projector draining that batch (one per started 4 KiB per Get). Even an idle 1 Hz poll costs 86,400 frontier reads/day per projector. Budget two transactional read units per small additional condition check pending live metering. A ≤1 KiB frontier alone consumes two writes per commit: [1,000 write units/s per partition](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/bp-partition-key-design.html) implies at most 500 successful appends/s before contention, competing traffic or retries. Four-event batches yield at most 2,000 events/s under those assumptions. Excludes command reads, leases, checkpoints, retries, storage and receipts. Sharding the frontier loses the prefix proof without a merge barrier.

## Short-lived workers and recovery

Store owner nonce, epoch, heartbeat and checkpoint per projector. `try_acquire` once by conditional update; only confirmed live ownership is contention. On crash, a standby must observe an unchanged heartbeat for a lease interval (monotonic elapsed time) then CAS that exact state to a new epoch. Budget enough invocation time for takeover or use a longer-lived supervisor. Renew while active; `check_leadership` fails closed on loss or uncertainty. Condition every `save_checkpoint_on_session` including retries and release on owner/epoch, never fall back to plain save. Allow explicit rebuild rewind. Stop before invocation timeout; don't depend on Drop or TTL deletion. After takeover or uncertain save, strongly reload progress. Fence external writes too or make effects idempotent by position: a paused worker may resume after losing leadership. After restore verify prefix and stream integrity before rebuilding checkpoints; backups can capture partially propagated transactions.

**Reopen only with** a workload accepting that ceiling and an owner for SDK upgrades, IAM, regional test tables, paid capacity and cleanup. Run `eventcore_testing::backend_contract_tests!`, race and restart tests, lost responses, lease takeover with a frozen old worker, cancellation and size boundaries, and measure `ConsumedCapacity` and throttling under contention in AWS. Only the local model and emulator ran here; no AWS or adapter tests.
