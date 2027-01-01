//! Criterion benchmarks for EventCore.
//!
//! This crate has no API. Its library target is empty, and the benchmarks
//! are the four files in `benches/`. It is not published. Use it to measure
//! the effect of a change on command execution or on a backend, by comparing
//! a run before the change with a run after it.
//!
//! # Run them
//!
//! From the repository root:
//!
//! ```sh
//! cargo bench -p eventcore-bench                      # every benchmark
//! cargo bench -p eventcore-bench --bench execute      # one file
//! cargo bench -p eventcore-bench -- store/append      # benchmarks whose name contains a string
//! ```
//!
//! Criterion prints each benchmark's time with the change since the previous
//! run, and writes HTML reports under `target/criterion/`.
//!
//! | Benchmark file | Measures |
//! | --- | --- |
//! | `execute` | `eventcore::execute` from start to finish on the in-memory store: a first command on an empty stream, a command that folds 10, 100 or 1,000 earlier events, and a transfer across two streams. |
//! | `store_operations` | `append_events` with 1, 10 or 100 events and `read_stream` over 10, 100 or 1,000 events, called directly on the in-memory, SQLite and PostgreSQL stores. |
//! | `serialization` | Serializing and deserializing one event with `serde_json`, to show how much of a command's time is spent outside the store. |
//! | `model_check` | The experimental model check over 100, 1,000 and 10,000 nodes, and the cost of a command written through the modeling layer against the same command written directly. |
//!
//! The PostgreSQL benchmarks connect to `POSTGRES_HOST` and `POSTGRES_PORT`
//! (default `localhost:5433`, the server `docker-compose up -d` starts) as
//! user `postgres` with password `postgres`. If the connection fails they
//! print a message and are skipped, and the other benchmarks still run.
//!
//! The figures describe one machine and one build. Compare runs made on the
//! same machine, and read
//! [Choose a backend](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/how-to/choose-a-backend.md)
//! for how the backends differ in what they guarantee.
