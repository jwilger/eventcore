# EventCore

EventCore is an event-sourcing library for Rust. A command can use several
streams in one decision. For example, lending a book depends on both the
copy being available and the member having room for another loan. EventCore
checks both versions and stores all the resulting events atomically. If a
version changed, it can rebuild the state and retry the command.

Start with the [first command tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html)
or read [how command execution works](https://jwilger.github.io/eventcore/concepts/command-execution.html).

## Choose a store

The default `macros` feature includes the command derives. No store is
selected by default. For SQLite, run `cargo add eventcore --features sqlite`.
For PostgreSQL, enable `postgres` instead. On the development branch after
3.1.0, `memory` and `fs` also select a store. With 3.1.0, add
`eventcore-memory` or `eventcore-fs` directly.

- [Compare stores](https://jwilger.github.io/eventcore/how-to/choose-a-backend.html)
- [Build a read model](https://jwilger.github.io/eventcore/tutorial/05-read-models.html)
- [API reference](https://docs.rs/eventcore) — select your installed version here;
  the [guide](https://jwilger.github.io/eventcore/) follows `main`.
- [Source and issue tracker](https://github.com/jwilger/eventcore)
