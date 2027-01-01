# Read models

The library can decide; now it learns to answer: where a copy is, and what a
member has out. This chapter builds both read models, runs them once and
continuously, and states what a projector has to tolerate. You need the crate
from [Discovering streams at run time](04-dynamic-streams.md).

Commands answer "may this happen" by reading one or two streams. A question
such as "which copies are on the shelf" spans every copy stream, too many to
read for each query. A
[read model](../foundations/event-sourcing.md#read-models) is data kept up to
date from the events as they are recorded, shaped for the question it answers.
In EventCore a *projector* is your type that applies one event to the read
model, and a *projection* is a projector being run against a store.

## The catalog

The read model itself is plain data, with no EventCore types in it beyond
`StreamId`. Start `src/projections.rs` with it:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/projections.rs:catalog}}
```

`record` is a fold, like a command's `apply`, with two differences. It sees
the events of every stream, and it keeps what a reader of the catalog wants
(titles, due dates) where a command keeps what a rule needs. The two kinds of
state are separate on purpose: `CopyStatus` and `Availability` look alike
today, and each is free to change without the other.

## A projector

A projector implements
[`Projector`](https://docs.rs/eventcore/latest/eventcore/trait.Projector.html).
`run_projection` takes ownership of the projector and does not give it back,
so a read model that anything else will query has to be shared. The tutorial
shares it through an `Arc<Mutex<_>>`. Add to `src/projections.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/projections.rs:shared}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/projections.rs:catalog_projector}}
```

`Event` is the type events are decoded as. A projection asks the store for
events whose stored type name equals `LibraryEvent::event_type_name()`, which
is every event the library records, whatever stream it is in. `Error` is what
`apply` returns when it cannot process an event; by default the projection then
stops and the run fails, and a projector can override `on_error` to skip the
event or have it retried. `Context` is a value created with `Default` at the
start of a run and passed to every `apply`; the tutorial has no use for it.

`apply` is synchronous. It receives one event, by value, and updates the read
model. The `position` argument identifies the event's place in the store's
delivery order. A projector that writes to a database can store it with its
data, so that the data and a record of how far it has got are saved together.

`name` identifies this projector to the store, which keeps the projector's
progress under it. The name must be unique among your projectors and must
stay the same from one deployment to the next.

The second read model follows the same pattern, reading `LoanOpened` and
`LoanClosed` and ignoring everything else. It completes
`src/projections.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/projections.rs:open_loans}}
```

## Run a projection

Add the chapter's modules to `src/lib.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/main.rs:lib_ch5}}
```

One of this chapter's tests waits for work that happens on another task. It
checks the result repeatedly and returns as soon as it is ready. The 15-second
timeout allows for slow disk writes in later chapters and bounds the wait even
if a check itself stalls while awaiting a result. It cannot interrupt blocking
code. Put the helper in `src/eventually.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/eventually.rs:eventually}}
```

[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html)
takes a projector, a reference to the store, and a
[`ProjectionConfig`](https://docs.rs/eventcore/latest/eventcore/struct.ProjectionConfig.html).
Start `src/read_models_test.rs` with the imports and a first test:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/read_models_test.rs:imports}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/read_models_test.rs:catalog_test}}
```

The default configuration is *batch mode*. Here is how a batch catches up:

1. It acquires leadership for the projector's name on the store. If another
   run holds the lock, this run returns `ProjectionError::LeadershipBusy`
   without waiting. If the lock request itself fails, it returns
   `ProjectionError::CoordinationFailed`.
2. It loads the
   [*checkpoint*](../concepts/projections.md#checkpoints-and-the-delivery-guarantee)
   stored under that name: the position of the last event this projector
   processed, if any.
3. It reads up to 1,000 matching events after the checkpoint. If the page is
   empty, the run returns `Ok(())`.
4. For each event in turn, it calls `apply` and then saves the event's
   position as the new checkpoint. After the last event on the page, it goes
   straight back to step 3.

One run can therefore build the catalog from more than 1,000 events. It does
not take a snapshot: it can also pick up new loans recorded while it runs.
If new events keep arriving fast enough, the run may never find an empty page.

Because of the checkpoint, a second run with the same name continues where
the first stopped. Add to `src/read_models_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/read_models_test.rs:checkpoint_resume}}
```

## Keep it running

A read model that is queried while the application runs needs to follow the
store. `ProjectionConfig::continuous` selects *continuous mode*, in which the
projection polls for new events until it fails or its future is dropped. Run
it on its own task and abort the task to stop it. This test completes
`src/read_models_test.rs`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/library/read_models_test.rs:continuous}}
```

The test shortens both polling delays so that it finishes quickly. A full
page of 1,000 events sends the runner straight back for the next page. By
default it waits 100 milliseconds after a shorter, nonempty page and one
second instead after an empty page.
[Configuration and defaults](../reference/configuration.md#projectionconfig)
lists every setting.

The test has to wait for the catalog to catch up, and so does your application:
a command that has returned `Ok` has recorded its events, and a read model may
not show them yet. That is the
[eventual consistency](../foundations/event-sourcing.md#eventual-consistency)
of read models, and it is why commands decide from streams and never from a
read model.

`cargo test` now runs fifteen tests:

```text
test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.03s
```

## What a projector must tolerate

An event can be delivered more than once. `apply` is called first and the
checkpoint is saved second. If the process stops between the two, the next
run loads the older checkpoint and delivers that event again. If the save
fails, the runner retries just the save, not `apply`. By default, after five
unsuccessful retries it stops with `ProjectionError::Failed`. Restarting then
can also repeat the event.

Write `apply` so that applying an event twice leaves the same result
as applying it once. Both read models here do: the catalog sets a copy's
availability, and open loans inserts and removes by key. A read model that
incremented a counter would drift.

If a stored `LibraryEvent` no longer decodes, the projection stops by default
with the checkpoint still before that event. This happens before `apply`, so
`on_error` cannot help. A separate
[decode policy](../concepts/projections.md#when-an-event-cannot-be-decoded)
can skip it, but skipping a `CopyLent` could leave a borrowed copy on the
shelf in the catalog. Keep old events readable instead; see
[Evolve event schemas](../how-to/schema-evolution.md).

Events arrive one at a time in the store's delivery order. On the in-memory
store that is the order in which they were appended: each stream's events
oldest first, and the events of one command in the order `handle` returned
them. [Projections](../concepts/projections.md) states all three guarantees
exactly, with the differences between stores.

A checkpoint is stored by the event store, and a read model is stored wherever
you put it. Here both are in memory and vanish together. Once the store is
durable they no longer do, and [A durable store](08-durable-store.md) deals
with the consequence.

Read models answer questions for people. [Automations](06-automations.md)
uses one to drive the system itself.
