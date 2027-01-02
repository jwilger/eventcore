# eventcore-macros

Procedural macros for [EventCore](https://docs.rs/eventcore). Applications
normally use the `macros` feature of `eventcore`, enabled by default. The
expansions refer to `::eventcore`, so adding this crate alone is not enough.

`#[derive(Command)]` declares which streams a command reads.
`#[derive(StreamIdentity)]` lets a domain-specific wrapper around a
`StreamId` identify a stream. See the
[first command tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html)
and the [derive reference](https://docs.rs/eventcore-macros).

The modeling derives and `mapping!` are separate, experimental APIs. Enable
`experimental-modeling` on `eventcore` to get both the macros and their
[runtime types](https://jwilger.github.io/eventcore/experimental/modeling.html).
