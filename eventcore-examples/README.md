# eventcore-examples

The runnable examples behind the [EventCore Guide](https://jwilger.github.io/eventcore/).
The examples are integration tests, not functions to import. Start with the
[lending library tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html),
then open the [test sources](https://github.com/jwilger/eventcore/tree/main/eventcore-examples/tests)
for the full modules and assertions around each listing.

From a checkout of the [repository](https://github.com/jwilger/eventcore),
run `cargo test -p eventcore-examples --test library` for the tutorial or
`cargo test -p eventcore-examples --test guide_concepts` for the concept
chapters. For the PostgreSQL examples, first follow the
[development setup](https://github.com/jwilger/eventcore/blob/main/CONTRIBUTING.md).
Also set `DATABASE_URL` to the disposable test database: the tutorial skips
its PostgreSQL test when this variable is unset, even if `POSTGRES_HOST` and
`POSTGRES_PORT` are set.

The [crate source on main](https://github.com/jwilger/eventcore/blob/main/eventcore-examples/src/lib.rs)
maps the other test targets to guide chapters.
