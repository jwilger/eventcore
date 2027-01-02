# EventCore

EventCore is a Rust library for building event-sourced applications. An
event-sourced application records each change as an event, a fact that is
never edited afterwards, and works out its current state from that history.
You write commands, which decide what events to record, and projectors, which
turn recorded events into the read models your application queries.

## The problem it solves

Events are kept in streams, each the ordered history of one thing: one library
member, one physical copy of a book. Most event-sourcing libraries tie a
decision to a single stream. A rule that depends on two histories (a copy may
be lent only if it is on the shelf and the member is under the loan limit)
then needs a saga: a sequence of separate writes with compensation for the
ones that must be undone.

In EventCore a command declares every stream its decision depends on.
EventCore reads them all, runs the decision, and stores the resulting events
in those streams together or not at all. The write succeeds only if none of
the streams the command read has changed since it read them. If one has,
nothing is stored and the command runs again against the new history. A
business rule that spans several streams is therefore one command, with no
saga.

A command can also read one stream, learn from its history which other streams
matter, and have those included in the same decision.

## Example

This program lends one copy of a book. The decision reads the copy's stream
and the member's stream, and writes one event to each.

```rust
use eventcore::{
    Command, CommandError, CommandLogic, Event, NewEvents, RetryPolicy, StreamId, execute, require,
};
use eventcore_memory::InMemoryEventStore;
use serde::{Deserialize, Serialize};

// Events are facts. Each one belongs to the stream whose ID it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum LibraryEvent {
    CopyLent { copy: StreamId, member: StreamId },
    LoanOpened { member: StreamId, copy: StreamId },
}

impl Event for LibraryEvent {
    fn stream_id(&self) -> &StreamId {
        match self {
            LibraryEvent::CopyLent { copy, .. } => copy,
            LibraryEvent::LoanOpened { member, .. } => member,
        }
    }

    fn event_type_name() -> &'static str {
        "LibraryEvent"
    }
}

// The command names the two streams its decision depends on.
#[derive(Command)]
struct LendCopy {
    #[stream]
    copy: StreamId,
    #[stream]
    member: StreamId,
}

// What the decision needs to know, folded from both histories.
#[derive(Default)]
struct LendingState {
    copy_is_out: bool,
    open_loans: usize,
}

impl CommandLogic for LendCopy {
    type Event = LibraryEvent;
    type State = LendingState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        match event {
            LibraryEvent::CopyLent { .. } => state.copy_is_out = true,
            LibraryEvent::LoanOpened { .. } => state.open_loans += 1,
        }
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        require!(!state.copy_is_out, "the copy is already out");
        require!(state.open_loans < 3, "the member has three open loans");

        // One event for each stream, stored together or not at all.
        Ok(vec![
            LibraryEvent::CopyLent {
                copy: self.copy.clone(),
                member: self.member.clone(),
            },
            LibraryEvent::LoanOpened {
                member: self.member.clone(),
                copy: self.copy.clone(),
            },
        ]
        .into())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = InMemoryEventStore::new();
    let copy = StreamId::try_new("copy-7")?;
    let ada = StreamId::try_new("member-12")?;
    let grace = StreamId::try_new("member-31")?;

    let lend_to = |member: &StreamId| LendCopy {
        copy: copy.clone(),
        member: member.clone(),
    };

    // Ada borrows the copy: both streams gain an event.
    execute(&store, lend_to(&ada), RetryPolicy::new()).await?;

    // Grace asks for the same copy and is refused; nothing is stored.
    let refused = execute(&store, lend_to(&grace), RetryPolicy::new()).await;
    assert!(matches!(
        refused,
        Err(CommandError::BusinessRuleViolation(_))
    ));

    Ok(())
}
```

`apply` builds the command's state from the events already in its streams,
and `handle` decides. `execute` does the rest: it reads the streams, stores
the events, and retries when another writer got there first. The
[tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html) builds this lending
library step by step, with dates, holds, read models and a durable store.

## Install

To run the example above with the published 3.1.0 crates, use:

```toml
[dependencies]
eventcore = "3.1"
eventcore-memory = "3.1"
serde = { version = "1", features = ["derive"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The development version after 3.1.0 requires **Rust 1.95 or later**.
All EventCore crates share one version number, so use the same version for each. The
`eventcore` crate on `main` has these features:

| Feature                    | Default | Effect                                                         |
| -------------------------- | ------- | -------------------------------------------------------------- |
| `macros`                   | on      | Re-exports `Command` and `StreamIdentity` derives              |
| `memory`                   | off     | Adds the in-memory backend as `eventcore::memory`              |
| `fs`                       | off     | Adds the file backend as `eventcore::fs`                       |
| `postgres`                 | off     | Adds the PostgreSQL backend as `eventcore::postgres`           |
| `sqlite`                   | off     | Adds the SQLite backend as `eventcore::sqlite`                 |
| `sqlite-encryption`        | off     | Enables `sqlite` and links SQLCipher for encryption at rest    |
| `experimental-modeling`    | off     | Adds the experimental modeling layer, `eventcore::model`       |
| `experimental-model-check` | off     | Adds the experimental model check on top of the modeling layer |

On `main`, select any combination of stores with one EventCore dependency.
For example, replace the two EventCore dependencies above with this line
and change the import to `use eventcore::memory::InMemoryEventStore;`:

```toml
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["memory"] }
```

The `memory`, `fs` and `sqlite-encryption` features are new after 3.1.0.
On 3.1.0, depend directly on `eventcore-memory`, `eventcore-fs` or
`eventcore-sqlite` with its `encryption` feature, respectively. Features whose names start
with `experimental-` are outside the compatibility guarantee;
[What experimental means](https://jwilger.github.io/eventcore/experimental/overview.html) gives the
terms.

## Crates

| Crate                | Purpose                                                                                                                                                                                                                              |
| -------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `eventcore`          | What an application uses: `execute`, `run_projection`, the retry policy, the `Command` derive, and the types a command or projector names                                                                                            |
| `eventcore-types`    | The traits an event store implements (`EventStore`, `EventReader`, `CheckpointStore`, `ProjectorCoordinator`) and the types in their signatures. On `main`, applications can import `EventStore` from `eventcore`                    |
| `eventcore-macros`   | The derive macros. Reached through `eventcore`, never depended on directly                                                                                                                                                           |
| `eventcore-memory`   | In-memory event store for tests and development                                                                                                                                                                                      |
| `eventcore-sqlite`   | SQLite event store, with optional SQLCipher encryption                                                                                                                                                                               |
| `eventcore-postgres` | PostgreSQL event store and transactional projection runner                                                                                                                                                                           |
| `eventcore-fs`       | File-based event store whose files a git repository can version and merge                                                                                                                                                            |
| `eventcore-testing`  | Contract test suites for backends, failure-injecting stores, and a Given/When/Then helper for command tests                                                                                                                          |
| `eventcore-check`    | Experimental checker for event model scenarios: a library and a command-line tool                                                                                                                                                    |
| `eventcore-examples` | The compiled and tested examples the guide is built from                                                                                                                                                                             |

[Crates and feature flags](https://jwilger.github.io/eventcore/reference/crates.html) lists every
feature and every exported item.

## Backends

A command or a projector runs unchanged on any of the four event stores. They
differ in where the events live and how many processes may write at once. The
file store keeps checkpoints and leadership in separate types, so running a
projector on it takes a small wrapper, which its chapter shows.

| Backend    | Choose it for                                                                                                                 |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------- |
| In-memory  | Tests, examples and prototypes. Nothing survives the process                                                                  |
| SQLite     | A desktop or command-line application, or a service that runs as one process                                                  |
| PostgreSQL | A service that runs as several processes, or read models that must change in the same transaction as the projector's progress |
| File store | A tool whose data lives in a git repository and synchronizes through `git push` and `git pull`                                |

On PostgreSQL, use [transactional projections](https://jwilger.github.io/eventcore/how-to/postgres-transactional-projections.html).
`run_projection` is deprecated on that backend: its UUID checkpoint can miss
later commits when writes overlap or writers' clocks differ.

[Choose a backend](https://jwilger.github.io/eventcore/how-to/choose-a-backend.html) compares them in
detail, including the places where they behave differently. If none fits,
[Write an event store backend](https://jwilger.github.io/eventcore/how-to/custom-backend.html) shows
how to build one and hold it to the published contract suite.

## Documentation

The [EventCore Guide](https://jwilger.github.io/eventcore/) tracks `main`.
Its parts serve different readers:

- **New to event sourcing.** Start with
  [Foundations](https://jwilger.github.io/eventcore/foundations/event-sourcing.html), which teaches
  the ideas without any EventCore API, then follow the
  [Tutorial](https://jwilger.github.io/eventcore/tutorial/01-first-command.html), which builds one
  application from a first command to a durable store.
- **Arriving from another event-sourcing tool.**
  [EventCore for event sourcers](https://jwilger.github.io/eventcore/coming-from/event-sourcing.html)
  maps what you know onto this design, and
  [EventCore for event modelers](https://jwilger.github.io/eventcore/coming-from/event-modeling.html)
  does the same for Event Modeling. Then read
  [Concepts](https://jwilger.github.io/eventcore/concepts/streams.html), which states exactly what
  each part of EventCore guarantees.
- **Operating it.** The how-to guides cover one job each, among them
  [running on PostgreSQL](https://jwilger.github.io/eventcore/how-to/postgres.html),
  [projections in production](https://jwilger.github.io/eventcore/how-to/projections-in-production.html),
  [schema evolution](https://jwilger.github.io/eventcore/how-to/schema-evolution.html) and
  [observability](https://jwilger.github.io/eventcore/how-to/observability.html).
- **Looking something up.** The reference part has
  [configuration and defaults](https://jwilger.github.io/eventcore/reference/configuration.html), the
  [error reference](https://jwilger.github.io/eventcore/reference/errors.html) and a
  [glossary](https://jwilger.github.io/eventcore/reference/glossary.html).

For a book matching a particular checkout, build it locally with
[mdBook](https://rust-lang.github.io/mdBook/), which the Nix development shell
provides:

```sh
nix develop -c mdbook build docs/guide
```

The book is written to `target/book`. Every Rust listing in it is included
from a test file, nearly all of them under `eventcore-examples/tests/`, where
it is compiled and run. API
documentation is on [docs.rs](https://docs.rs/eventcore), and the reasons
behind the design are recorded in [`docs/adr`](docs/adr/README.md).

## Status

EventCore is at version 3.1 and follows semantic versioning. All four stores
pass the same contract test suite. On `main`, even a command that emits no
events checks its read versions. A refusal based on multiple streams also
checks them together before returning the error. See
[command execution](https://jwilger.github.io/eventcore/concepts/command-execution.html).

Before upgrading, read the chapter for your backend. For example, the
[file store](https://jwilger.github.io/eventcore/how-to/file-store.html#merge-two-clones)
now records explicit decisions when reconciling forks. Check the
[issue tracker](https://github.com/jwilger/eventcore/issues) for open reports.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) describes the development setup and the
pull request process. To report a vulnerability, follow
[SECURITY.md](SECURITY.md).

## License

EventCore is released under the MIT License. See [LICENSE](LICENSE).
