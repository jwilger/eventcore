# MongoDB (#251): defer

A team already running MongoDB for read models could avoid a second database service, backup pipeline and on-call playbook. More importantly, a MongoDB-specific projector could commit document changes and its fenced checkpoint in **one transaction**. A relational event store with progress in SQL and views in MongoDB can't do that across the two stores with a local transaction. This benefit comes from colocating progress with the view; it doesn't require moving the event log. The ordinary EventCore runner doesn't pass a MongoDB session to application effects.

No supported versions. The evidence below is for MongoDB Community 8.0.40, FCV 8.0, on a replica set, against the [backend requirements](../guide/src/how-to/custom-backend.md) at `59101a9`. The primitives worked, but every emitting command would contend on a single document, and the leadership test fences progress, not arbitrary effects. Revisit a community adapter if a MongoDB operator can own the failure tests and demonstrate acceptable contention at their load. No adapter or contract-suite run here.

## Reproduce the database probes

One disposable Linux amd64 container, three WiredTiger processes, `mongosh` 2.14.4, Docker-compatible Podman 6.2.1. No published ports or host mounts. Run in a subshell; exit it to clean up. Use only this temporary set for the stepdown.

```sh
image=docker.io/library/mongo@sha256:1330e3debc7dd71e268736767218376a66726de6bd8a0c401eaf15291204b181
cid=$(docker run --rm -d --network none --entrypoint sleep "$image" 1800) || exit 1
trap 'docker rm -fv "$cid"' EXIT
docker exec "$cid" sh -ec 'for p in 27017 27018 27019; do
  mkdir /tmp/$p
  mongod --replSet rs --port $p --bind_ip localhost --dbpath /tmp/$p \
    --logpath /tmp/$p/log --oplogSize 64 --wiredTigerCacheSizeGB 0.25 --fork
done'
docker exec "$cid" mongosh --quiet --eval 'rs.initiate({_id:"rs",members:
  [0,1,2].map(i=>({_id:i,host:"localhost:"+(27017+i)}))})'
uri='mongodb://localhost:27017,localhost:27018,localhost:27019/probe?replicaSet=rs'
docker exec -it "$cid" mongosh --quiet "$uri"
```

Wait for a primary. Use separate explicit sessions, not an auto-retrying callback. In the shell, `db` is the independent writer; for each transaction use this setup (`t` is the transactional database):

```js
const wc = {w:'majority', j:true}
const opts = {readConcern:{level:'snapshot'}, writeConcern:wc}
const s = db.getMongo().startSession(), t = s.getDatabase('probe')
db.h.insertMany(['a','b','c','f'].map(_id => ({_id,v:0})), {writeConcern:wc})
db.createCollection('e')
// First row of the table. Repeat with the substitutions below.
s.startTransaction(opts)
t.h.findOne({_id:'a'})
t.h.updateOne({_id:'b'}, {$inc:{v:1}})
t.e.insertOne({_id:'unsafe'})
db.h.updateOne({_id:'a'}, {$inc:{v:1}}, {writeConcern:wc})
// Guarded rows only: t.h.updateOne({_id:'a'}, {$inc:{touch:1}})
s.commitTransaction()
```

Run in order without resetting. Use a distinct string event `_id` per attempt. On error call `s.abortTransaction()` instead of committing. Inspect `db.h.find()` and `db.e.countDocuments()` outside the transaction. These deliberately separate head validation from global ordering so a common counter can't mask the race.

| Attempt | Interleaving and observed result | Committed b version / event count |
| --- | --- | --- |
| Snapshot only | Read a=0, stage b and event, outside writer advances a to 1. **Stale transaction committed.** | 1 / 1 |
| Guard | Read a=1, stage b and event, outside writer advances a to 2, then increment `touch` on a. Code 112, `TransientTransactionError`. | 1 / 1 |
| Empty | Read a=2, omit both b and event, outside writer advances a to 3, then touch a. Same 112. | 1 / 1 |
| First use | Read absent x instead of a, stage b and event, outside insert `{_id:'x',v:1}`, transactional insert `{_id:'x',v:0}`. Same 112. | 1 / 1 |
| Current empty | No racing writer. Increment only `touch` on a and c together. Commit succeeded; both touches 1, versions still 3 and 0. | 1 / 1 |

**Ordering.** In a new transaction increment `h.f.v` (the `v` field of `_id:'f'`) by one and insert into `e` with numeric `_id:1` and `raw` equal to the string `[ 18446744073709551615, {"$date":1,"a.b":2}, 1.00 ]`. Pause before commit. A second session with the same options trying to increment f got 112; abort it. `db.e.find({_id:{$gt:0}}).readConcern('majority').toArray()` returned `[]` (numeric positions only). Commit the first, restart the second, increment f and insert `_id:2` together, commit. Ascending numeric scan returned `[1,2]`; strict string equality on `raw` returned true.

**Election and recovery.** In `probe`, run the following, then reconnect with the same URI as soon as a new primary is elected. In this run `db.hello().primary` changed from `localhost:27017` to `localhost:27018`.

```js
db.p.insertOne({_id:'p',owner:'L',epoch:1,pos:1,until:new Date(Date.now()+60000)},
               {writeConcern:wc})
rs.stepDown(45,10)
```

```js
const w = {writeConcern:{w:'majority',j:true}}
const p = db.p.find().readConcern('majority').next()
db.e.find({_id:{$gt:p.pos}}).sort({_id:1}).readConcern('majority').toArray()
const claim = () => db.p.updateOne({_id:'p',$expr:{$lte:['$until','$$NOW']}},
  [{$set:{owner:'R',epoch:{$add:['$epoch',1]},until:{$add:['$$NOW',60000]}}}],w).matchedCount
const save = (owner,epoch,pos) => db.p.updateOne(
  {_id:'p',owner,epoch,$expr:{$gt:['$until','$$NOW']}},{$set:{pos}},w).matchedCount
print(claim())
sleep(Math.max(0,p.until-Date.now()+300))
print(claim(),save('L',1,99),save('R',2,2),save('R',2,2))
```

Majority read recovered L/1 at position 1; resume returned only 2. The first claim matched **0** despite the election. After expiry the counts were **1, 0, 1, 1**: takeover, stale save rejected, new save, repeated save. A fresh shell saw R/2 at position 2 and an empty tail. This was a planned election between commits, not a network partition, lost commit response, disk restart or oplog rollover.

## What an adapter would have to guarantee

- **Validate by writing.** In one [transaction](https://www.mongodb.com/docs/manual/core/transactions/) on the primary with the options above, visit every expected ID in stable order. Use `findOneAndUpdate` by ID with a real guard increment returning the pre-image, or insert a guarded head if absent (logical zero). Compare the old version with the original expectation. On mismatch abort everything and return `VersionConflict { stream_id, expected, actual }` from that observation. Never delete heads. Advance logical versions only by the number emitted to each stream. Even zero events require all guards; only an entirely empty request can bypass storage. Bound counters and reject overflow.
- **Retry the right operation.** A [stale snapshot](https://www.mongodb.com/docs/manual/core/transactions-production-consideration/) can still read the old head. A write conflict is not itself a version mismatch. After a definite transient abort, retry the whole transaction with unchanged expectations, bounded backoff and jitter. For a definite duplicate on initial head creation, revalidate in a fresh transaction; another guard may have created version zero. Don't assume upsert retries (notably from 8.1). A retry of the guarded race above must report a/1/2 if still at 2, not b or code 112. Unexplained unique collisions, cache/size failures and exhausted retries are operation-specific `StoreFailure` with source.
- **Unknown commit is different.** Follow the [driver retry specification](https://specifications.readthedocs.io/en/latest/transactions-convenient-api/transactions-convenient-api/): for `UnknownTransactionCommitResult` retry only commit on the same session and transaction within deadline, not after `MaxTimeMSExpired`. If unresolved, surface an indeterminate storage failure; don't rerun the command or infer success from a moved head. Reliable reconciliation across process loss needs a stable request ID and matching fingerprint/receipt committed with the append. No such caller key is assumed here.
- **Persist the order.** For N events increment one global frontier from F to F+N inside that same transaction. Insert immutable events with unique numeric `_id` F+1 through F+N in emission order, unique `(stream, version)` index, type name and `RawValue::get()` as a BSON string, not parsed Extended JSON. Use checked positive Int64 positions mapped to big-endian UUID integers for `StreamPosition`. No reservations outside the transaction, ObjectId order or wall clocks. Restrict event access to insert/read. Respect the [16 MiB BSON document limit](https://www.mongodb.com/docs/manual/reference/limits/), cache pressure and default sub-minute transaction lifetime; never split an append.

**Why a checkpoint cannot skip a late commit:** start at F=0. Each successful counter write conflicts with any competing write based on the old frontier. Its commit publishes exactly the next contiguous range and the new frontier together; abort publishes neither. By induction, a committed position P implies the entire prefix through P already exists. A paused writer either blocks progress past its range or aborts and must allocate anew above the winner. Without that coupling, reserving 1, committing 2, checkpointing 2 and then committing 1 loses 1 forever.

Read a consistent majority-committed snapshot per page, ascending in `(checkpoint,F]`; fail on holes, apply stream and historical type filters before limiting and retain positioned decode errors. Fix the end version on opening a stream read. Retain the log independently of the oplog. [Change-stream resume](https://www.mongodb.com/docs/manual/changeStreams/) requires sufficient oplog history; use notifications only to wake polling. After extended downtime or an invalid token, resume from the durable position, not from “now”.

**Fence progress.** Keep one persistent document per projector name. Initialize missing records race-safely; acquire without waiting, using server time for both expiry and renewal, unique owner per acquisition and increasing epoch. Only confirmed contention means busy. Renew and check under the live owner/epoch predicate; stop on uncertainty. Use that same predicate for `save_checkpoint_on_session` on every attempt, never fall back to an unguarded save. Replace rather than maximize position (rebuild can rewind). Release conditionally without deleting progress or epoch; expiry handles crashes. Clock skew or a paused process can leave old application code running after takeover. Require idempotent effects or atomically fence view writes with progress in a session-aware runner; a prior leadership check alone is insufficient.

## Operating and CI cost

Standalone servers lack multi-document transactions. Target a journaled three-data-member replica set first. For W written and R read-only heads, even a validation-only request modifies R documents; an emitting request modifies W+R heads plus one shared frontier and inserts N indexed events, before replication, retries and optional receipts. Budget for majority latency, extra oplog traffic, polling, lease renewal and permanent event/index storage. Measure abort rates and tail latency on both unrelated and overlapping commands before promising capacity.

Exclude [sharded clusters](https://www.mongodb.com/docs/manual/core/transactions-sharded-clusters/) initially. They require `mongos`, replica-set shards, synchronized `snapshot` reads, majority journaling and no arbiters on participating shards for cross-shard writes. Precreate collections/indexes. Chunk moves can abort transactions; distributed commit adds coordination without removing the frontier. Sharding events by stream breaks global `_id` uniqueness enforcement; sharding by position conflicts with the [unique index prefix rule](https://www.mongodb.com/docs/manual/core/index-unique/) for `(stream, version)`. A separate ordered index and stream-keyed records would add another N inserts and cross-shard reads.

Before support, pin and exercise a [Rust driver](https://www.mongodb.com/docs/drivers/rust/current/fundamentals/transactions/) and server patch matrix. Run `eventcore_testing::backend_contract_tests!` on fresh databases plus deterministic races, interrupted commit/reconciliation, restart, election during append and save, stale-leader effects and replay beyond oplog retention. Each failover job needs three servers, election readiness and fault control; sharding adds config servers, routers, multiple sets and migration tests. Maintaining those fixtures, driver error-label handling, lease recovery and schema upgrades is the main cost beyond the adapter itself.
