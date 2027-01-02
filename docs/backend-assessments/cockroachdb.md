# CockroachDB — [#250](https://github.com/jwilger/eventcore/issues/250)

**Defer. Do not point the PostgreSQL adapter at CockroachDB.** Two connections
both reported that they owned the same session advisory lock. Even if the
migrations ran, this would permit two leaders. A distributed deployment could
survive losing a node, but it needs a distinct adapter, not a connection flag.
No CockroachDB version is supported.

## What ran

From the repository root run `bash docs/backend-assessments/cockroachdb-probe.sh /path/to/cockroach` with an approved v26.4.0 binary and Docker. The [reproduction script](cockroachdb-probe.sh) creates a disposable container, runs the migrations and counter benchmarks, then kills one gateway and tests recovery. The Linux amd64 archive used here had SHA-256 `f1d233d0e0496a03335837846efd68a143ac2770f836807d39d57ebd8bd0ef2d`. Migration errors, a `40001` and a killed process are expected; check for `CockroachDB design probes passed` and exit status zero. Do not use the insecure settings on a reachable network.

Three v26.4.0 Linux amd64 processes (build `4cbf1d0648dc`), each with its own
store, 64 MiB cache and 128 MiB SQL memory, ran inside one network-isolated
container. Start three nodes with `cockroach start` on separate loopback SQL
and HTTP ports, all joining the same list of three addresses, then run
`cockroach init` once. This used an ephemeral [development cluster](https://www.cockroachlabs.com/docs/v26.4/licensing-faqs)
without a key. `cockroach node status` reported three live nodes and `SHOW
RANGES FROM TABLE heads` showed three voting replicas. The clients were
`psql` and `pgbench` from the PostgreSQL 17 image. This tests separate gateways
and process failure, not independent disks, network partitions or region loss.

Against `defaultdb`, run the [event migrations](../../eventcore-postgres/migrations)
in order with `psql -1 -v ON_ERROR_STOP=1` and a `-f` per file. Then, on the
disposable database only, run individual scripts without stopping on error to
identify independent incompatibilities. This probes the SQL, not SQLx startup.

- With `autocommit_before_ddl=on`, the server reported committing before the
  first DDL. The table remained after migration 3 failed. The shared atomic
  migration/ledger transaction in [migration.rs](../../eventcore-postgres/src/migration.rs)
  cannot assume PostgreSQL behavior here.
- Migrations 3 and 9 rejected `PERFORM set_config(...)`; even standalone
  `set_config('eventcore.expected_versions','{}',true)` returned `42704`.
  Update and delete triggers installed; the [TRUNCATE trigger](../../eventcore-postgres/migrations/0008_prevent_event_truncation.sql)
  did not. [CockroachDB trigger limitations](https://www.cockroachlabs.com/docs/v26.4/triggers)
  matter for both immutability and delivery.
- The [delivery migration](../../eventcore-postgres/projection-migrations/0001_delivery_source.sql)
  failed on `LOCK TABLE`, `GET DIAGNOSTICS` and setting the function search
  path. Installing the destination table alone does not make the source safe.
- Open sessions on two gateways. `SELECT pg_try_advisory_lock(28)` returned
  **true in both** before either disconnected. In contrast, inside two
  overlapping transactions `pg_try_advisory_xact_lock(28)` returned true then
  false. [Transaction locks](https://www.cockroachlabs.com/docs/v26.4/postgresql-compatibility#advisory-locks)
  expire at commit, not when the projector finishes.

## Separate design probes

Use default `SERIALIZABLE`, with `heads(id TEXT PRIMARY KEY, v INT NOT NULL)`
initialized to `('a',0), ('b',0), ('z',0)`, `events(pos INT PRIMARY KEY, op TEXT
UNIQUE, val TEXT)` and `leader(id INT PRIMARY KEY, epoch INT, cp INT)` initially
`(1,1,0)`. Here `z` is reserved for the global tail; use a separate table in
an adapter. Each step below was exercised independently of the broken triggers.

1. **Serialization restart.** A began and read `a=0`. B incremented `a` and
   committed. A tried to increment it and received `40001` (`WriteTooOldError`).
   A new transaction observed `a=1,b=0` and no events. On restart, compare the
   **original** expected versions against fresh heads. Never replace those
   expectations to make an old decision pass.
2. **Stale decision.** A separate conditional insert for B guarded by
   `a=0 AND b=0` inserted zero rows. A was read-only. Its conflict is
   `(a, expected 0, actual 1)`, not a generic database retry. For a real append,
   fetch every expected head in one serializable transaction, treating missing
   as zero; on any mismatch roll back before allocating positions. Do the same
   validation for zero events. Only after validation, advance heads and insert
   all events and positions together. A conflict goes back to the executor for
   a fresh decision. A bounded storage retry after a definite abort must not
   invoke the handler again.
3. **Ambiguous result.** Suppress the commit result at the application boundary
   after inserting receipt `('four',1,4)` keyed by operation ID, advancing the
   tail and inserting event 4 in a single transaction. Retrying the receipt
   insert on another gateway with `ON CONFLICT DO NOTHING RETURNING pos`
   inserted zero rows; reading the receipt recovered position 4. Four events
   remained. This simulates a missing acknowledgement, not an observed SQLSTATE
   `40003`. A real adapter needs a stable operation ID and must verify the
   complete request matches before returning a stored result. Absence alone
   does not prove abort. Without that protocol, surface an indeterminate
   outcome; never retry it as `40001` or a version conflict. See
   [transaction errors](https://www.cockroachlabs.com/docs/v26.4/transactions).

### Checkpoint and failover

For each single-event write use a new `op` in this statement:

```sql
WITH x AS (UPDATE heads SET v=v+1 WHERE id='z' RETURNING v)
INSERT INTO events SELECT v,'op1','first' FROM x RETURNING pos;
```

After committing 1, rolling back an allocation of 2 left the tail at 1 and
no second event. Save checkpoint 1. Hold a new allocation of 2 open. A write
on a second gateway was still waiting after 250 ms and returned 3 after 2
committed. A third gateway read `2,3` in position order above 1. Concurrent
scans can also wait on outstanding intents; do not assume nonblocking reads.

The same tail row serializes all extensions of the committed prefix. For a
batch of size *n*, advance it by *n* and insert exactly that range in the same
transaction. An abort exposes neither change. No later transaction can publish
a higher range without the earlier committed tail, so a fresh consistent scan
strictly above a handled position cannot miss a late lower commit. This needs
immutable history, no independent sequence allocation and no stale replica reads.

Kill the process serving the first gateway while its session is open. Its
connection broke. A surviving gateway incremented the epoch to 2, recovered
checkpoint 1, read `2,3` and saved 3 with `WHERE epoch=2`. Reconnecting via the
third gateway with epoch 1 updated zero rows; the checkpoint remained 3.
After write 4 the resumed scan saw only 4. This tests **fencing**, not automatic
election. A production design needs conditional lease takeover and renewal,
fencing every model write and checkpoint together, and separate protection for
external effects. A reconnect must not silently inherit the old epoch.

### Price of the shared tail

With all nodes up, `pgbench -n -c 8 -j 4 -t 30 --max-tries=20` ran
`BEGIN; UPDATE bench SET n=n+1 WHERE k=0; COMMIT;` against one preseeded
counter versus `k=:client_id+1` against eight distinct counters. Three runs of
240 transactions per case, alternating which went first, had no client retries
or failures. Median throughput was **63 vs 389 transactions/s** and mean latency
in the median runs was **126.5 vs 20.6 ms**, respectively. This isolates the
counter, not event serialization or end-to-end throughput.

A second, fresh cluster running the linked script measured **2,717 vs 9,459 transactions/s** (2.94 vs 0.85 ms). The script uses stores in the container's writable layer. Host load, filesystem durability and range placement weren't controlled across runs. The direction of the difference reproduced; neither the absolute throughput nor the slowdown factor is a production estimate.

Reconsider only with demand for multi-node SQL and a maintainer for separate
DDL, grants, retry/receipt semantics and fenced leadership. Budget CI for each
supported server version with at least three nodes, migration interruption,
quorum loss, ambiguous commit injection, recovery and contention measurements,
plus the [shared backend suite](../guide/src/how-to/custom-backend.md). The
probes do not establish adapter conformance.
