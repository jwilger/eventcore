# Call EventCore from a web handler

To put an HTTP endpoint in front of a command and a read model, you decide
what to build once and share, how each outcome of
[`execute`](https://docs.rs/eventcore/latest/eventcore/fn.execute.html)
becomes a status code, how a client gets a consistent read after its own
write, and how a repeated request stays harmless. This guide takes those in
order. You should have written commands and a projector (the
[tutorial](../tutorial/01-first-command.md) covers both) and know the
variants of `CommandError` ([Errors](../concepts/errors.md)).

The examples use no web framework. They are the functions a framework's
handler calls once it has decoded the request, and `Response` is a status
code and a body. In axum, `App` below would live in
`State<Arc<App<PostgresEventStore>>>`. The same shape serves code that
receives another system's message, such as a webhook, and turns it into a
command (a translation, in
[Event Modeling](../foundations/event-modeling.md) terms).

## Build the shared state once

A handler needs the event store, a retry policy, and a way to read the read
models. Build them at startup and share one value across all requests:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:app}}
```

A shared reference to a store is itself a store, so a handler holding
`&App<S>` calls `execute(&app.store, ...)` without cloning the store.
**After 3.1.0**, you can also share the store itself as an `Arc<S>`. Pass
`Arc::clone(&store)` to `execute` to keep your handle, or move `store`
straight into the call if you are done with it. For `run_projection`, pass
`&store`. Neither call needs `store.as_ref()`.

Every store EventCore ships is `Send + Sync`, so one value serves all worker
threads. They differ in whether they are `Clone`:

| Store | `Clone` | To share it |
| --- | --- | --- |
| `PostgresEventStore` | Yes; clones share one connection pool | Clone it or borrow it |
| `FileEventStore` | Yes | Clone it or borrow it |
| `SqliteEventStore` | No | Borrow it or clone an `Arc` handle |
| `InMemoryEventStore` | No | Borrow it or clone an `Arc` handle |

[`RetryPolicy`](https://docs.rs/eventcore/latest/eventcore/struct.RetryPolicy.html)
is `Clone`, and `execute` consumes one per call, so keep a configured policy
in the shared state and clone it per request; clones share the policy's
metrics hook. The future `execute` returns is `Send`, so handlers can be
spawned onto the tasks of a multi-threaded runtime:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:spawned}}
```

## Parse input into a command at the edge

Convert raw strings into domain types before `execute` is involved, and
answer 400 when the conversion fails. Stream IDs come first:
`StreamId::try_new` enforces [the rules](../concepts/streams.md#stream-ids)
for one. After 3.1.0, you can return `eventcore::StreamIdError` from a
parser or include it in your own error enum. That lets the handler distinguish
an empty ID from one containing a glob character without parsing a message.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:parse}}
```

The date is an input too: `LendCopy` computes the due date from `today`, and
the handler is where the clock is read.

A 400 from this step says the request could not be understood and no command
ran. A refusal from `execute` says the request was understood, but a
business rule prevented the loan in the state the command read.

## Execute and map the result

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:lend_handler}}
```

On success, `execute` returns an
[`ExecutionResponse`](https://docs.rs/eventcore/latest/eventcore/struct.ExecutionResponse.html),
which reports the number of attempts and nothing else: no events, positions
or stream versions. Anything the response body needs has to come from the
command's own input.

Each variant of
[`CommandError`](https://docs.rs/eventcore/latest/eventcore/enum.CommandError.html)
is a different situation for the client:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:error_response}}
```

`BusinessRuleViolation` wraps the error your `handle` returned. To choose
between statuses, downcast it to your own error type, which works when the
rule was raised with a typed error:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/library.rs:library_error}}
```

For a rule raised with a string, as in `require!(condition, "message")`,
downcast the boxed source to `eventcore::BusinessRuleMessage` and call
`as_str()` to borrow the message. Every string refusal has that same type.
Use a domain error enum for refusals a client must tell apart.

`LendCopy` reads both the member and the copy. Before returning a refusal,
`execute` checks both versions with an empty append. If either changed,
`execute` retries the command under its usual policy. For example, if the
member returned a loan in the meantime, the retry might lend the copy.

`ConcurrencyError` means every attempt the retry policy allowed met a version
conflict, and nothing was written. The example answers 503 because the
client did nothing wrong and the identical request may succeed a moment
later. Some APIs answer 409; if you do, keep it distinct from the 409 of a
refusal, which tells the client a rule prevented the loan.

Import `EventStoreError` from `eventcore` to match the error inside
`CommandError::EventStoreError`. The example maps `StoreFailure { .. }` to
503: the store could not be reached or failed mid-operation, for example
because SQLite timed out waiting for the write lock. Record the operation and any
[source error](observability.md#diagnose-a-store-failure) privately,
before turning the error into a response. Never put database
messages or the error's `Debug` output in the response. A 503 does not mean
the command is safe to repeat.

Every other store variant that can reach a handler is a defect in the
service: `DeserializationFailed` is a stored event that no longer fits its
Rust type (see
[Evolve event schemas](schema-evolution.md)), and `UndeclaredStream` is a
command that emitted an event for a stream it did not declare. Answer 500 and
raise an alert. `VersionConflict` does not appear here, because `execute`
turns conflicts into retries and then into `ConcurrencyError`.

The example also answers 500 for `ValidationError`. If the command exceeds
`RetryPolicy::max_streams`, the message identifies the limit and the first
excess stream. Log it privately. `execute` stops without calling `handle`,
writing or retrying.

`execute` has no timeout. The [stream limit](../concepts/streams.md#discovering-streams-at-run-time)
does not bound time spent in a resolver, and `max_delay` caps each
exponential wait after jitter, not the whole request. With the default
policy of four retries and exponential backoff from 10 ms, a command that
conflicts on every attempt sleeps for about 150 ms in total (each delay
varies by up to 20%), on top of five rounds of reads and five append
attempts. If a handler has a deadline, wrap the call in
`tokio::time::timeout`, and treat an elapsed timeout like a lost response:
the command may or may not have committed. On [SQLite](sqlite.md#read-a-stream-without-holding-the-connection),
a write already submitted to the blocking pool can still commit after the
deadline. Make [repeated requests](#make-retried-requests-harmless) harmless.

## Serve reads from a read model

A projector is moved into
[`run_projection`](https://docs.rs/eventcore/latest/eventcore/fn.run_projection.html),
so a handler cannot reach into it. Give the projector and the handlers a
shared handle to the read model: an `Arc` around a lock when it is in
process, a connection pool when it is in a database.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/library.rs:catalog}}
```

A read handler takes the lock, looks up the answer, and releases it, without
touching the event store:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:read_handler}}
```

[Run projections in production](projections-in-production.md) covers running
the projection as a long-lived task.

## Let a client read its own write

`execute` returns when the events are committed. A projection sees them on a
later poll, so for a short time the read model
[is behind](../foundations/event-sourcing.md#eventual-consistency): a client
that lends a copy and immediately fetches the catalog can be told the copy is
on the shelf. The `ExecutionResponse` carries no position, so a handler
cannot ask whether a projection has reached the events it wrote.

The cheapest remedy is to answer from what the handler already knows: that
the command committed, and its input. That is usually enough to build the
response body.

The handler can also wait for the read model to show the change. It polls
the read model for the effect it expects and responds once that appears,
with an upper bound on the wait:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/web_handlers.rs:lend_then_wait}}
```

Waiting needs a condition that identifies the write. Budget for the
projection's [next poll](projections-in-production.md#choose-the-polling-intervals):
`empty_poll_backoff` after an empty page (1 second by default), `poll_interval`
after a short nonempty page (100 ms), or no delay after a full page. A
backlog can add more time. When the wait runs out the write has still
happened, so the handler must not report failure; 202 says the change is
accepted and not yet visible.

When the answer is the state of one stream, the handler can read that stream
from the store and fold it, and the result is as current as the read. The
read goes through [`EventStore::read_stream`](../tutorial/01-first-command.md#execute-it-and-read-the-stream-back).
Bring `eventcore::EventStore` into scope. This replays the whole stream on
every request, so keep it for short streams.

Or leave it to the client: return 201, document that reads are eventually
consistent, and have the client update its own display from the response.

Do not run the projection inside the handler to force a catch-up: a batch
`run_projection` call returns `ProjectionError::LeadershipBusy` while the
long-lived projection holds the same lock. Even if it gets leadership, the
batch keeps polling until it sees an empty page. Sustained writes can keep
the request waiting indefinitely.

## Make retried requests harmless

Clients and proxies repeat requests when a response is lost, a timeout fires
or a user clicks twice. EventCore does not deduplicate commands
([Idempotency](../concepts/concurrency.md#idempotency) explains), so two
executions of one command are two commands, and your `handle` decides
whether the second does harm.

Often it does none, because the first execution changed the state the second
reads: lending a copy that is already out is refused. That protects the data
and gives the retrying client an error for a request that succeeded. To
answer the repeat with success, record the request's identity in the event
and recognize it in the command state. The `request` field is this guide's
one addition to the tutorial's `LendCopy` and `CopyLent`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_howto/library.rs:lend_copy_logic}}
```

On a repeat, `apply` has already put the key into the state and `handle`
[returns no events](../concepts/command-execution.md#commands-that-emit-nothing).
If all the versions still match, `execute` reports success without writing,
so the repeat is answered as the original was. A version conflict makes
`execute` retry, checking the key again against the new state.

The pattern has limits. The state remembers a key only as long as your
`apply` keeps it: this example keeps the key of the copy's latest loan,
which covers a retry window and not a replay months later, and keeping every
key would grow the state with the stream. The key is recognized only by
commands that read the stream it was written to. And a repeat is matched on
the key alone, so a client that reuses a key for a different request gets a
success that refers to the first one; refuse that case in `handle` if it
matters to you.
