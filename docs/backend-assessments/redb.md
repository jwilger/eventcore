# redb — [#248](https://github.com/jwilger/eventcore/issues/248)

**Recommendation: community adapter, not first-party support.** A Rust application with one database owner can get durable, indexed local storage without building or shipping SQLite. That is a real packaging benefit, not a demonstrated speed advantage. Keep [SQLite](../guide/src/how-to/sqlite.md) for SQL tooling, independently opened clients and established format compatibility. The [file store](../guide/src/how-to/file-store.md) already avoids a database engine and supports Git merges, but builds an in-memory index from transaction files at open. redb persists its trees in one binary file; it does not offer text diffs or mergeable replicas.

This is a standalone storage experiment, **not** an EventCore backend or a support commitment. Only redb **5.0.1**, default `std`, `ExclusiveWriter`, local Linux/Btrfs was exercised. No EventCore traits, feature, migrations or contract-suite pass are claimed.

## Atomic append and checkpoint safety

The prototype uses numeric stream IDs and four ordered tables: `heads[id] → version`, `stream[id, version] → position`, `global[position] → (id, version, bytes)` and `meta[0] → tail`, `meta[1] → test checkpoint`. Keys and counters are `u64`. Each append:

1. Acquires redb's sole write transaction **before** reading heads. Compares every registered expectation until the first mismatch, treating absence as zero. Returns the mismatching ID, expected and observed versions, not a generic lock error. A valid empty append aborts successfully after validation.
2. In emission order, checks registration, increments the stream head and global tail with checked arithmetic, inserts both index entries (rejecting replacements), and updates both counters inside the transaction. Commits once, with default `Immediate` durability. No position escapes before commit.

**Why a resuming projector cannot skip a late commit:** committed positions form a prefix. Starting with tail `t`, the only writer can stage `t+1` through `t+n`. Readers see either the old prefix or the whole extension. No second writer can publish a higher position meanwhile. An abort leaves `t` unchanged; on commit the next writer starts at `t+n`. By induction a checkpoint taken from a committed event cannot have an unpublished predecessor. Resume strictly above the saved position, in ascending order. This assumes an immutable log, the same database history and a checkpoint saved only after handling or explicitly skipping the event. It does not guarantee exactly-once effects. For EventCore, encode the counter monotonically as a `StreamPosition` UUID (e.g. zero-extended `Uuid::from_u128`), not a clock UUID allocated before the transaction. Check all conversions to `usize` stream versions and fail on overflow.

### Observed assertions

- After `[1, 2, 1]`, expecting heads `(1:2, 2:0)` failed with `(stream_id=2, expected=0, actual=1)` for writes to both, to 1 alone and to neither. Current empty validation succeeded. Staging `[2, 1]` and aborting left exactly the original rows, stream mappings, heads and tail 3, both during staging and after abort.
- **Fixed end:** captured stream 1 at version 2, read position 1, appended version 3 at position 5. A fresh transaction bounded by the original end returned only position 3; an updated suffix returned 3 and 5. The old read transaction still saw four global rows while the writer completed. For production, capture the end at open, then copy bounded pages over `(cursor, end]` into owned buffers and drop guards, iterators and transactions before yielding. Long snapshots delay page reuse. Keep the database owner alive; closing invalidates outstanding readers.
- **Delayed commit:** persisted checkpoint 5, staged stream 4 at 6, started a competing stream 5 append. The second writer confirmed `try_begin_write` returned `WouldBlock` before signalling readiness. After a 30 ms Tokio timer the competitor was unfinished and a fresh read above 5 was empty. Released the first writer by committing; after both commits and reopen, checkpoint 5 resumed to streams `[4, 5]` at positions 6 and 7.
- **Contention:** eight barrier-started threads per round shared one database, alternating ten single-stream and ten overlapping two-stream rounds. Exactly 20 winners and 140 conflicts on stream 6 (expected `v`, actual `v+1`). Reopen verified all 37 events in order, every mapping, head and table count, including absence of losers' private writes.
- **Unclean reopen:** a child committed stream 3 then exited without destructors with two further events staged. Reopening yielded `[1, 2, 1, 3]`, tail 4 and matching indexes. A SQLite child likewise committed one row, staged two and exited; reopening recovered one row, head and tail 1. This tests process exit before commit, not power loss, torn writes, disk full or ambiguous commit acknowledgements.

## Runtime and ownership boundary

On single-thread Tokio, a 10 ms timer fired after **100.14 ms** when `begin_write` ran inline behind a writer held for 100 ms, versus **10.81 ms** with `spawn_blocking`. `try_begin_write` returned `WouldBlock`. Bound admission before dispatching blocking work; serialize writes including checkpoints, offload open, repair, reads and close too. Do not wait on a consumer while holding a transaction. Cancellation cannot undo an already running blocking commit; keep ownership through completion and do not classify I/O or busy errors as version conflicts.

With the default writer open, independent writable **and** read-only opens returned `DatabaseAlreadyOpen` both locally and in a child. Share one `Arc` owner, not independently constructed coordinators. A separate guard probe used a shared set of names: a clone could not take `orders` twice, could take `other`, and could reacquire `orders` after drop. The guard alone kept the file locked until released. A production guard must also cover queued checkpoint writes, including on cancellation. Process death releases the OS lock; a persistent “taken” row would not.

redb 5 also offers `SingleWriter` with read-only followers and `MultiWriter` with serialized transactions on Linux, Apple platforms and Windows. **Neither was tested or recommended here.** Transaction exclusion is not projector leadership between polls. Independent runners would need a shared nonblocking per-name lock and guarded saves, with takeover and crash tests, as distinct from an in-memory set. Require reliable local file locks, a stable file identity and compatible clients; exclude network mounts, live replacement and mixed locking protocols.

## Build, recovery and format

- redb 5.0.1 declares Rust 1.90 (workspace minimum 1.95). `cargo tree -p redb` showed only `libc` 0.2.192 on this target. With `CC=false` and a fresh target directory, redb built; bundled rusqlite failed in `libsqlite3-sys` 0.41.0 invoking the C compiler. Bundling avoids a separately installed SQLite runtime, not the target C build; system linking needs a compatible target library instead. redb removes that database-specific step, not the Rust target, linker or OS requirements. No actual cross-target build or binary-size comparison was performed.
- Default redb crash repair can walk the database to validate checksums and rebuild allocator state; quick repair trades more commit work for faster recovery. SQLite WAL recovers on first access after a crash; preserve the WAL with the database, or use a consistent backup. Neither recovery time nor large-file behavior was measured.
- redb 5.0.1 writes file format v3. Upstream promises reasonable upgrade effort, not arbitrary backward readability: v2 needs redb 2.6 for upgrade, and 5.0 changed some `Option` encodings even within v3. Do not mix 5.x with live ≤4.2 clients on Linux. SQLite documents its long-lived SQLite 3 format separately from schema evolution. Version the adapter schema and codecs explicitly, reject unknown versions, back up offline and verify migration on copies before switching.

## Measured storage costs

Linux x86-64, Ryzen AI 7 PRO 450, Btrfs under `/tmp`, Nix dev shell, rustc 1.99.1, release build, Tokio 1.55.1. Compared redb 5.0.1 with bundled rusqlite 0.44.0 (linked SQLite 3.55.0, verified WAL and `synchronous=FULL`). These are direct engine probes, **not** timings of `eventcore-sqlite` or `execute`.

[Five rounds](redb-probe/measurements.csv) with fresh files per engine and batch size, alternating engine order by round. Medians below; brackets are append minima and maxima. Replay columns are medians of per-round means.

| Engine | Events/commit | Append 4,096 events (s) | Global replay, 4,096 (µs) | One stream, 512 (µs) |
| --- | ---: | ---: | ---: | ---: |
| redb | 1 | 23.03 [21.62–24.04] | 468.39 | 109.03 |
| SQLite | 1 | 17.41 [16.82–20.70] | 406.63 | 70.67 |
| redb | 16 | 1.51 [1.33–1.83] | 479.50 | 102.83 |
| SQLite | 16 | 1.47 [1.08–2.25] | 427.37 | 46.50 |

- One synchronous writer, 256 bytes of `0x2a` per event. Transaction `i` writes stream `i % 8`, expecting `floor(i / 8) × batch_size`. SQLite uses cached statements, `BEGIN IMMEDIATE`, a position primary key, unique `(id, version)` index and separate heads and tail. It updates counters once per batch; redb updates per event and constructs a batch vector. Opening, SQLite schema setup and closing are outside append timing; redb creates tables on first append.
- Close and reopen, verify one warm-up scan per query, then time 50 full scans copying payloads into owned vectors, global first and stream 0 second. SQLite orders by position or stream version; redb iterates the global tree or follows stream entries to global rows. No JSON decoding, filters, paging, async dispatch or projector work in these timings.
- SQLite had lower median costs here; single-event redb appends took about 32% longer. Batching mattered more than engine choice and the batched append ranges overlap. Small warm data, different update strategies, uncontrolled host load and filesystem sync costs limit generalization. This does not measure cold replay, sustained contention or the file store.

## Reproduction and remaining work

The [standalone probe](redb-probe/src/main.rs) and [guard and timer example](redb-probe/examples/scope.rs) use their own locked dependencies, outside the EventCore workspace. From the repository root, run in a temporary copy so the database files and build artifacts stay out of your checkout. The main probe prints append times in milliseconds and replay times in microseconds.

```sh
root=$PWD
work=$(mktemp -d)
(cd docs/backend-assessments/redb-probe && cp -R Cargo.toml Cargo.lock src examples "$work/")
cd "$work"
nix develop "$root" --no-write-lock-file -c cargo run --release --locked
nix develop "$root" --no-write-lock-file -c cargo run --release --locked --example scope
nix develop "$root" --no-write-lock-file -c cargo tree --locked -p redb
# Negative control: the second build is expected to fail.
nix develop "$root" --no-write-lock-file -c env CC=false CARGO_TARGET_DIR="$PWD/target/no-cc" cargo build --locked -p redb
nix develop "$root" --no-write-lock-file -c env CC=false CARGO_TARGET_DIR="$PWD/target/no-cc" cargo build --locked -p rusqlite
```

Before reconsidering first-party support, require a maintainer and a demonstrated deployment need. The [backend contract](../guide/src/how-to/custom-backend.md) still requires real typed errors instead of probe assertions, append-only protection (redb exposes mutation and deletion, not SQL triggers; keep raw handles private and test overwrite rejection), JSON/type routing, filters before limits, positioned decode errors, named replaceable checkpoints and cancellation-safe coordination. Run `eventcore_testing::backend_contract_tests!` with fresh files and snapshots disabled unless implemented. Budget CI for supported Rust and redb versions, platform file locks, cross-build smoke tests, restart and interrupted writes, concurrent readers/writers, leader death and migration fixtures. Add end-to-end command and projection tests and large-log recovery measurements. These ongoing costs are hard to justify for packaging alone.

### Sources

- [redb 5.0.1 package and MSRV](https://docs.rs/crate/redb/5.0.1/source/Cargo.toml), [status and compatibility](https://docs.rs/crate/redb/5.0.1/source/README.md), [release and locking changes](https://docs.rs/crate/redb/5.0.1/source/CHANGELOG.md)
- [Database transactions and close behavior](https://docs.rs/redb/5.0.1/redb/struct.Database.html), [sharing modes](https://docs.rs/redb/5.0.1/redb/enum.ConcurrencyMode.html), [durability and quick repair](https://docs.rs/redb/5.0.1/redb/struct.WriteTransaction.html), [format header](https://docs.rs/crate/redb/5.0.1/source/src/tree_store/page_store/header.rs)
- [rusqlite build options](https://docs.rs/crate/rusqlite/0.44.0), [SQLite WAL](https://sqlite.org/wal.html), [SQLite file format](https://sqlite.org/fileformat2.html), [SQLite compatibility](https://sqlite.org/formatchng.html), [Tokio blocking tasks](https://docs.rs/tokio/1.55.1/tokio/task/fn.spawn_blocking.html)
