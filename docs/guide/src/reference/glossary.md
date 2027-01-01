# Glossary

Each entry defines a term as this book uses it and links to the chapter that
explains it. Names in code font are EventCore types, traits or functions.

**Aggregate.** In domain-driven design, a cluster of domain objects that is
loaded, changed and saved as a unit, with one stream for each instance and the
stream as the fixed consistency boundary. EventCore has no aggregates. See
[Event sourcing from first principles](../foundations/event-sourcing.md#the-unit-of-consistency)
and [EventCore for event sourcers](../coming-from/event-sourcing.md).

**Append.** To add events to the end of a stream. Streams are append-only:
EventCore has no operation that changes or removes a stored event. See
[Streams and consistency boundaries](../concepts/streams.md).

**`apply`.** The method of `CommandLogic` that folds one event into a command's
state, and the method of `Projector` that applies one event to a read model.
See [How a command executes](../concepts/command-execution.md) and
[Projections](../concepts/projections.md).

**At-least-once delivery.** What `run_projection` provides: every selected
event is passed to the projector's `apply` until `apply` succeeds for it,
possibly several times, because the checkpoint is saved separately, after the
event is applied. A decoding failure stops the run by default. An explicit
skip lets the checkpoint advance without a successful apply. On PostgreSQL
`run_projection` is deprecated because an event can be passed over
([#67](https://github.com/jwilger/eventcore/issues/67)). See
[Projections](../concepts/projections.md#checkpoints-and-the-delivery-guarantee).

**Atomic write.** A write in which all of a command's events are stored or
none are, across every stream they target. See
[Streams and consistency boundaries](../concepts/streams.md#the-consistency-boundary).

**Attempt.** One pass of `execute` through a command, including its reads,
decision and any append. A version conflict ends the attempt and starts
another if the retry policy allows it. See
[How a command executes](../concepts/command-execution.md#the-lifecycle-of-one-attempt).

**Automation.** The Event Modeling pattern in which a process reacts to
recorded events by issuing a command, with no person involved. In EventCore it
is a projector that feeds a to-do list and a processor that calls `execute`
for each item. Readers who know sagas and process managers build them this
way. See [Event modeling](../foundations/event-modeling.md#automation) and
[Automations](../tutorial/06-automations.md).

**Backend.** A crate that implements the store traits: `eventcore-memory`,
`eventcore-sqlite`, `eventcore-postgres` or `eventcore-fs`. See
[Choose a backend](../how-to/choose-a-backend.md).

**Backoff.** The delay `execute` waits before another attempt after a version
conflict, set by the `BackoffStrategy` in a retry policy. See
[Concurrency and retries](../concepts/concurrency.md#the-retry-policy).

**Batch mode.** The default mode of `run_projection`: it reads pages of up to
1,000 events until it gets an empty page. Events written while the run is
in progress can keep it going. The PostgreSQL
transactional runner's batch run is different: it continues to the newest
event that existed when it started. See
[Projections](../concepts/projections.md#batch-and-continuous-modes).

**Boundary.** Short for consistency boundary.

**Business rule violation.** The API name for a refusal:
`CommandError::BusinessRuleViolation`. See [Errors](../concepts/errors.md).

**Checkpoint.** The position of the last event a projector finished with,
stored under the projector's name. By default the next run resumes there. See
[Projections](../concepts/projections.md#checkpoints-and-the-delivery-guarantee).

**Clone.** A git clone of a file store's directory. Each clone that writes has
its own replica identity. See
[Store events in files and merge with git](../how-to/file-store.md).

**Command.** A request to change the system, named in the imperative, which can
be refused. In EventCore it is a struct that implements `CommandLogic`: it
declares the streams it reads, folds their events into state, and returns the
events to record. See
[How a command executes](../concepts/command-execution.md).

**`CommandError`.** The error type `execute` returns: a business rule
violation, a concurrency error, an event store error or a validation error.
See [Error reference](errors.md).

**`CommandLogic`.** The trait a command implements, with an `Event` type, a
`State` type, `apply` and `handle`. See
[How a command executes](../concepts/command-execution.md#the-shape-of-a-command).

**Command state.** The value a command's `apply` folds from the events of its
streams and its `handle` decides from. It belongs to one command, starts from
`Default::default()`, and is discarded after the attempt. See
[How a command executes](../concepts/command-execution.md).

**Command-state snapshot.** A stored copy of one command's folded state,
together with the stream versions it covers, that lets later executions read
only newer events. It is opt-in for each command. "Snapshot" alone means this.
See [Command-state snapshots](../concepts/snapshots.md).

**`ConcurrencyError`.** The `CommandError` variant returned when a command has
met a version conflict on every attempt its retry policy allows. One failed
append is a version conflict, not a `ConcurrencyError`. See
[Concurrency and retries](../concepts/concurrency.md).

**Consistency boundary.** The set of streams a command read, declared plus
discovered, all of which are version-checked on every append, even an empty
one. See
[Streams and consistency boundaries](../concepts/streams.md#the-consistency-boundary).

**Continuous mode.** A runner keeps polling for new events after it catches
up. Stop [`run_projection`](../concepts/projections.md#batch-and-continuous-modes)
by dropping its future. For the [PostgreSQL transactional runner](../how-to/postgres-transactional-projections.md#run-continuously),
cancel its token and await the task.

**Contract suite.** The behavioral tests in `eventcore-testing`, generated by
the `backend_contract_tests!` macro, that all four backends pass and a backend
of your own must pass. The suite races single-stream and overlapping
multi-stream appends on one shared store, not across independent stores
or processes. See
[Write an event store backend](../how-to/custom-backend.md).

**Decision.** What `handle` does: from the command's fields and the command
state, it either refuses or returns the events to record. See
[How a command executes](../concepts/command-execution.md).

**Declared stream.** A stream a command names before it runs, through a
`#[stream]` field or its `CommandStreams` implementation. See
[Streams and consistency boundaries](../concepts/streams.md#declaring-the-streams-a-command-uses).

**Delivery order.** The order in which a store hands events to a projector,
which is the order of their positions. It is not the order in which things
happened in the business. See
[Streams and consistency boundaries](../concepts/streams.md#versions-and-positions).

**Discovered stream.** A stream a command adds to its consistency boundary
while it runs, returned by its stream resolver after earlier streams have been
read; finding one is called dynamic discovery. It is read, version-checked and
writable like a declared stream. See
[Streams and consistency boundaries](../concepts/streams.md#discovering-streams-at-run-time).

**Durable store.** An event store that keeps events across restarts of the
process: SQLite, PostgreSQL or the file store, as opposed to the in-memory
store. See [A durable store](../tutorial/08-durable-store.md).

**Dynamic Consistency Boundary (DCB).** A pattern from outside EventCore in
which events in one sequence carry tags (labels that say which things an event
concerns), and a decision's boundary is a query over event types and tags.
EventCore's boundaries are sets of whole streams and do not implement it. See
[EventCore for event sourcers](../coming-from/event-sourcing.md#how-this-relates-to-dynamic-consistency-boundaries).

**Event.** An immutable record of something that happened in the domain, named
in the past tense. In EventCore it is a value of a type that implements the
`Event` trait, serialized as JSON and stored in exactly one stream. See
[Events](../concepts/events.md).

**Event Modeling.** A method for designing a system as a timeline of events,
with the commands that record them and the read models derived from them,
divided into slices. See [Event modeling](../foundations/event-modeling.md).

**Event sourcing.** Storing every change as an event and deriving current
state from the events, in place of storing current state and overwriting it.
See [Event sourcing from first principles](../foundations/event-sourcing.md).

**Event store.** The storage that holds the streams. In EventCore it is a
value of a backend's store type, which `execute` reads streams from and
appends to; "the store" for short. See
[Choose a backend](../how-to/choose-a-backend.md).

**Event type name.** The string returned by `Event::event_type_name()`, stored
with every event of that Rust type. `run_projection` selects it and any
names in `Event::PREVIOUS_EVENT_TYPE_NAMES`. A command's read ignores it. See
[Events](../concepts/events.md#how-projections-read-events).

**Eventual consistency.** The property of a read model that it will reflect
every stored event, and at any given instant may not yet reflect the latest
ones. A to-do list, and so an automation, lags in the same way. See
[Event sourcing from first principles](../foundations/event-sourcing.md#eventual-consistency).

**`execute`.** The function that runs a command against a store: it reads the
command's streams, folds state, calls `handle`, and appends any events. It
retries version conflicts under the command's retry policy. See
[How a command executes](../concepts/command-execution.md).

**Expected version.** The version a stream had when a command read it. All
four stores check every expected version on append, even when the command
returns no events. A mismatch is a version conflict. See
[Concurrency and retries](../concepts/concurrency.md).

**Experimental feature.** An API behind a Cargo feature whose name starts with
`experimental-`. It is off by default and outside the stable compatibility
guarantee. See [What experimental means](../experimental/overview.md).

**Fact.** Something that happened in the domain. An event is its stored
record. See
[Event sourcing from first principles](../foundations/event-sourcing.md#events).

**Failure strategy.** A projector's answer, returned from `on_error` as a
`FailureStrategy`, to a failed `apply`: `Fatal` ends the run, `Skip` moves
past the event, and `Retry` applies it again after a delay. See
[Projections](../concepts/projections.md#when-apply-fails).

**Fold.** Computing a value from a sequence of events by starting from an
empty value and producing the next value from the previous one and each event
in order. See
[Event sourcing from first principles](../foundations/event-sourcing.md#deriving-state-by-folding).

**Fork.** In the file store, two or more transactions that wrote to the same
stream from the same base version. Read-only participants do not count.
Joining the histories in an ordinary append leaves the fork unsettled. See
[What a fork is](../how-to/file-store.md#what-a-fork-is).

**Fork resolver.** The function passed to `FileEventStore::reconcile` that
decides whether to settle a fork and what events, if any, to add. It sees
the forked stream's events on each divergent branch, not their shared
history. The store decodes all fork contexts before the first callback.
A fork resolver is unrelated to a stream resolver. See
[Settle forks with a resolver](../how-to/file-store.md#settle-forks-with-a-resolver).

**Given/When/Then.** The form of a state change's scenario: given these events
have happened, when this command is issued, then these events are recorded or
the command is refused. A state view's scenario is Given/Then. See
[Event modeling](../foundations/event-modeling.md#specifications) and
[Testing](../tutorial/07-testing.md).

**`handle`.** The method of `CommandLogic` that makes the decision: it
receives the command state and returns the events to record or an error. It is
synchronous and is given no store, clock or service. See
[How a command executes](../concepts/command-execution.md).

**Idempotent.** Said of an operation that changes nothing when it runs a
second time. Projectors, and the commands that automations issue, need this
property because delivery is at least once. EventCore has no built-in
deduplication. See
[Concurrency and retries](../concepts/concurrency.md#idempotency).

**Information completeness.** The property of an event model that every field
of every event, command and read model can be traced to where its value comes
from. See
[Event modeling](../foundations/event-modeling.md#information-completeness).

**Jitter.** The random factor between 0.8 and 1.2 by which exponential backoff
multiplies each delay before applying `max_delay`. It helps keep commands
that conflicted together from retrying in step. See
[Concurrency and retries](../concepts/concurrency.md#the-retry-policy).

**Known defect.** A behavior of the library that is tracked as an open issue.
The book says what happens, what it costs and how to live with it, and links
the issue, wherever it describes the behavior.

**Lane.** A horizontal band of an event model: screens and automations at the
top, commands and read models in the middle, events at the bottom. EventCore
has no counterpart. See
[Event modeling](../foundations/event-modeling.md).

**Leadership.** The right to run a projector under its name, which
`run_projection` acquires through a leadership lock before it reads anything.
`LeadershipBusy` means another holder has the lock, `CoordinationFailed`
means the request failed, and `LeadershipLost` means a check failed during
the run. How far the lock reaches depends on the [backend](../concepts/projections.md#leadership).
On PostgreSQL the transactional runner and resets share that lock in the
same database, but not the legacy checkpoint.

**Mapping.** In the experimental modeling layer, a named function from one or
more source fields to one target field, which the model check reads. See
[The modeling layer and model check](../experimental/modeling.md).

**Metrics hook.** A `MetricsHook` set on a retry policy, which `execute` calls
once before each retry's delay. See
[Concurrency and retries](../concepts/concurrency.md#observing-retries) and
[Observe execution](../how-to/observability.md).

**`NewEvents`.** The collection of events `handle` returns, built from a `Vec`
with `.into()`. `NewEvents::default()` is the empty collection. When the event
implements `Debug`, so does `NewEvents`, which lets a [test of `handle`](../concepts/command-execution.md#why-apply-and-handle-are-plain-functions)
use `unwrap_err()` or `expect_err()`.

**Optimistic concurrency.** Concurrency control without locks held during a
decision: nobody waits, and each writer proves at the moment of writing that
nothing it read has changed. See
[Concurrency and retries](../concepts/concurrency.md#optimistic-concurrency).

**Page.** The events `run_projection` reads in one poll: at most 1,000. See
[Projections](../concepts/projections.md#one-run-step-by-step).

**Payload.** The stored form of an event's data: the `serde_json`
serialization of the event value. See
[Events](../concepts/events.md#what-is-stored).

**Poison event.** An event that makes a projector's `apply` fail every time it
is applied. See
[Run projections in production](../how-to/projections-in-production.md).

**Position.** A `StreamPosition`: an opaque value that places an event in the
sequence a store delivers to projectors, across all streams. Checkpoints store
it. Despite the type's name, it is not a place within one stream. See
[Streams and consistency boundaries](../concepts/streams.md#versions-and-positions).

**Process manager.** A pattern from aggregate-based designs in which a
stateful component reacts to events and issues commands over time. It is often
used as another name for a saga. EventCore provides no type for one; you build
it as an automation. See
[EventCore for event sourcers](../coming-from/event-sourcing.md#translating-an-existing-design).

**Processor.** The part of an automation that reads the to-do list and issues
a command for each item. In EventCore it is application code that calls
`execute`. See [Event modeling](../foundations/event-modeling.md#automation).

**Progress.** The PostgreSQL transactional runner's counterpart of a
checkpoint: the last delivery position the projector has committed, either
with a read-model update or as an explicit skip. See
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md).

**Projection.** The process that builds and maintains a read model by reading
events in order and updating the model for each one. In EventCore it is a
running `run_projection` feeding a projector. See
[Projections](../concepts/projections.md).

**Projector.** The code that says how each event changes a read model. In
EventCore it is your type that implements the `Projector` trait, whose `apply`
is called with each event and its position. See
[Projections](../concepts/projections.md#the-projector-trait).

**Read model.** Data derived from events and shaped for one kind of query,
such as a table or an in-memory map. Event Modeling also calls it a view. See
[Event sourcing from first principles](../foundations/event-sourcing.md#read-models).

**Read-only stream.** A stream a command reads and appends nothing to. It is
part of the consistency boundary and is version-checked like the others. See
[Streams and consistency boundaries](../concepts/streams.md#the-consistency-boundary).

**Rebuild.** To replay history into an empty read model. Use `from_beginning()`
to skip the checkpoint load for one `run_projection` call, or use a fresh
name to build a second model alongside the first. See
[Projections](../concepts/projections.md#rebuilding-a-read-model).

**Reconciliation.** Recording an explicit decision about a file-store fork.
A resolution transaction marks the stream, base version and exact set of
competing transaction IDs it settles. It can carry events or just the
decision. Given the same complete history, matching decisions with the same
serialized events in order produce [identical files](../how-to/file-store.md#when-two-clones-resolve-the-same-fork).

**Refusal.** The outcome of a command whose `handle` found that the request
breaks a business rule. No event is recorded. For a single stream, `execute`
returns `CommandError::BusinessRuleViolation` directly. After reading more
than one distinct stream, it first checks their versions with an empty
append. A conflict triggers the usual retry policy. See
[Errors](../concepts/errors.md#businessruleviolation).

**Replay checkpoint.** Inside a command-state snapshot of a multi-stream
command, the state as it stood after each stream was folded, with the versions
covered so far. See
[Command-state snapshots](../concepts/snapshots.md#several-streams-and-replay-checkpoints).

**Replica conflict.** A warning that two concurrent transactions carry the
same replica identity. They may come from two branches in one clone or from
a copied identity. `StoreStatus::replica_conflicts()` reports these pairs
separately from forks; they do not affect `is_clean()` or block reconciliation.

**Replica identity.** The UUID that identifies one clone of a file store as a
writer, also called its replica ID: `FsConfig::with_replica_id` sets it and
`FileEventStore::replica_id` returns it. Ordinary appends use this ID;
fork resolutions use a synthetic ID. See
[Store events in files and merge with git](../how-to/file-store.md#replica-identity-and-copied-directories).

**Retry.** Another attempt at a command after a version conflict. `execute`
retries nothing else. See
[Concurrency and retries](../concepts/concurrency.md).

**Retry policy.** The `RetryPolicy` passed to `execute`: how many distinct
streams each attempt may use, how many times to retry a version conflict and
how long to wait between attempts. See
[Concurrency and retries](../concepts/concurrency.md#the-retry-policy).
The PostgreSQL transactional runner has a separate
[`ProjectionRetryPolicy`](configuration.md#projectionretrypolicy) shared by
`on_error` and `on_commit_error`.

**Root.** In the experimental modeling layer, a field the model check accepts
without a mapping because its value comes from outside the model. See
[The modeling layer and model check](../experimental/modeling.md).

**Runner.** The loop that feeds a projector. `run_projection` is the polling
runner: it reads pages, calls the projector and saves the checkpoint. The
PostgreSQL transactional runner is the loop inside
`run_transactional_projection`. See
[Projections](../concepts/projections.md).

**Saga.** In aggregate-based designs, a sequence of single-aggregate steps
coordinated by extra code, with compensating actions for the steps that must
be undone; loosely also called a process manager. EventCore provides none. A
saga that only keeps streams consistent becomes one command, and a process
that spans time or systems becomes an automation. See
[Event sourcing from first principles](../foundations/event-sourcing.md#when-one-decision-needs-two-histories)
and
[EventCore for event sourcers](../coming-from/event-sourcing.md#translating-an-existing-design).

**Scenario.** One example of a slice's behavior, written as Given/When/Then or
Given/Then. See
[Event modeling](../foundations/event-modeling.md#specifications).

**Screen.** In an event model, a sketch of the user interface that shows which
data a person sees and which they enter. EventCore has no counterpart. See
[Event modeling](../foundations/event-modeling.md#the-building-blocks).

**Slice.** One instance of one Event Modeling pattern, cut vertically through
the lanes: one state change, one state view, one automation or one
translation. It is the unit of specification and of work. See
[Event modeling](../foundations/event-modeling.md#slices).

**Snapshot.** See command-state snapshot.

**Snapshot ID.** The key a command-state snapshot is stored under, returned by
`command_state_snapshot_id`. It must determine everything that shapes the
state: the command, its streams, and a version of the state's shape. See
[Command-state snapshots](../concepts/snapshots.md#choosing-the-snapshot-id).

**Source and destination.** The two sides of a PostgreSQL transactional
projection: the source is the database that holds the events, and the
destination is the database that holds the read model and the projector's
progress. See
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md).

**Specification.** The scenarios of one slice, taken together. See
[Event modeling](../foundations/event-modeling.md#specifications).

**State change.** The Event Modeling pattern in which a command records
events. In EventCore it is a command. See
[Event modeling](../foundations/event-modeling.md#state-change) and
[EventCore for event modelers](../coming-from/event-modeling.md).

**State view.** The Event Modeling pattern in which a read model is derived
from events and shown somewhere. In EventCore it is a projector and the read
model it writes. See
[Event modeling](../foundations/event-modeling.md#state-view) and
[EventCore for event modelers](../coming-from/event-modeling.md).

**Stream.** An ordered, append-only sequence of events that share a subject,
such as one member or one copy, identified by a stream ID. Every event belongs
to exactly one stream. See
[Streams and consistency boundaries](../concepts/streams.md#what-a-stream-is).

**`StreamDeclarations`.** The non-empty, ordered list of distinct stream IDs a
command returns from `CommandStreams::stream_declarations`, which
`#[derive(Command)]` generates from the `#[stream]` fields. See
[Streams and consistency boundaries](../concepts/streams.md#declaring-the-streams-a-command-uses).

**Stream ID.** The name of a stream, held in a `StreamId`: a trimmed,
non-empty string of at most 255 characters that contains none of `*`, `?`,
`[` and `]`. See
[Streams and consistency boundaries](../concepts/streams.md#stream-ids).

**Stream resolver.** A command's implementation of `StreamResolver`, which
`execute` calls after reading each stream to ask which further streams to
read. It is unrelated to the file store's fork resolver. See
[Streams and consistency boundaries](../concepts/streams.md#discovering-streams-at-run-time).

**Stream version.** For an event, its place within its own stream, counted
from 1. For a stream, the number of events it holds, with 0 for a stream that
was never written. See
[Streams and consistency boundaries](../concepts/streams.md#versions-and-positions).

**TEML.** A YAML format for event models, published at
[teml.org](https://teml.org/), which the experimental `eventcore-check` tool
reads. See
[Checking scenarios with eventcore-check](../experimental/eventcore-check.md).

**`TestScenario`.** The Given/When/Then test builder in `eventcore-testing`.
It records the given events in an in-memory store, executes a command, and
asserts on the resulting events or error. See
[Testing](../tutorial/07-testing.md).

**To-do list.** The read model that drives an automation: it lists the work
outstanding, and the events the automation's command records take items off
it. See [Event modeling](../foundations/event-modeling.md#automation).

**Transactional projection.** A projection run by the PostgreSQL backend's
transactional runner, whose read model update and progress commit in one
database transaction. See
[Project transactionally in PostgreSQL](../how-to/postgres-transactional-projections.md).

**Translation.** The Event Modeling pattern in which information from an
external system is recorded as an event in your own system's terms. In
EventCore it is adapter code that parses the input and executes a command. See
[Event modeling](../foundations/event-modeling.md#translation).

**Unresolved fork.** A fork left open when the resolver returns
`ResolutionOutcome::Unresolvable(reason)`. `ReconcileReport::unresolved_forks()`
lists each such fork and its reason. Only the report keeps the reason. See
[Settle forks with a resolver](../how-to/file-store.md#settle-forks-with-a-resolver).

**Upcasting.** Transforming stored events of an old shape into a new shape as
they are read. EventCore has no hook for it; old shapes are handled with serde
attributes and new variants. See
[Evolve event schemas](../how-to/schema-evolution.md).

**Version conflict.** One failed append: the store writes nothing and rejects
it because a stream in the command's consistency boundary is no longer at its
expected version. `execute` responds with another attempt, and returns
`ConcurrencyError` only when the retry policy is exhausted. See
[Concurrency and retries](../concepts/concurrency.md).
