# eventcore-types

The shared interfaces and values for [EventCore](https://docs.rs/eventcore).
This crate defines what a command reads, what an event store must guarantee,
and how readers, checkpoints and projector leadership fit together. It does
not execute commands or connect to a database.

Application code can usually import these types from `eventcore`. Depend on
`eventcore-types` directly when implementing an adapter without pulling in
the command runtime. Keep its version aligned with the other EventCore crates.

Read the [backend contract](https://jwilger.github.io/eventcore/how-to/custom-backend.html)
and the [API reference](https://docs.rs/eventcore-types). Use
[eventcore-testing](https://docs.rs/eventcore-testing) to check an adapter.
