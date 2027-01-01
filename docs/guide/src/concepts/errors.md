# Errors

Somewhere at the edge of your application, in an HTTP handler or a job
runner, a `match` turns the result of `execute` into a response. To write it
you need to know who produces each error and what a caller should do with it.
[Error reference](../reference/errors.md) lists every variant of every error
type, and the model behind that list is set out here.

## The model

`execute` returns `Result<ExecutionResponse, CommandError>`.
[`CommandError`](https://docs.rs/eventcore/latest/eventcore/enum.CommandError.html)
has four variants, and they sort failures by who has to act next.

| Variant | Produced by | Retried by `execute` | Meaning for the caller |
| --- | --- | --- | --- |
| `BusinessRuleViolation` | Your `handle` | No | The command was refused. Tell the user why. |
| `ConcurrencyError` | The executor | Yes, until the policy ran out | Others kept changing the same streams. Nothing was written. Try later or report busy. |
| `EventStoreError` | The store, or the executor while building the write | No | Infrastructure failed or the code has a defect. Log it and do not show it to the user. |
| `ValidationError` | Your code, and two default methods | No | A command or snapshot was malformed. |

`execute` never retries an error just because `handle` returned it. It can
retry a **version conflict** while checking that decision, though. A store
failure during an append that carries events can leave the outcome unknown,
as discussed under [`EventStoreError`](#eventstoreerror).

## `BusinessRuleViolation`

This variant wraps an error of your choosing in a
`Box<dyn Error + Send + Sync>`. It is the ordinary, expected way for a command
to refuse, and it displays as the wrapped error's own message with no prefix.
Whether you produce it from a typed error or from a string decides what the
caller can do with the refusal.

A typed error is a domain type that converts into `CommandError`. Define the
type, and implement `From` with
[`CommandError::business_rule_violated`](https://docs.rs/eventcore/latest/eventcore/enum.CommandError.html#method.business_rule_violated):

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/domain.rs:library_error}}
```

With the conversion in place, a typed error works as the second argument of
[`require!`](https://docs.rs/eventcore/latest/eventcore/macro.require.html),
with `?`, and with `.into()`. `require!(condition, error)` returns
`Err(error.into())` from the enclosing function when the condition is false.
`LendCopy::handle` in
[How a command executes](command-execution.md#the-shape-of-a-command) uses it
for most of its rules.

The caller recovers the domain value by downcasting the boxed error:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/errors.rs:downcast}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/errors.rs:typed_error}}
```

A string error is the short form. `CommandError` implements `From<String>` and
`From<&str>`, so `require!(condition, "message")`, the formatting form
`require!(condition, "have {}, need {}", have, need)`, and
`Err("message".into())` all produce a `BusinessRuleViolation` that carries
only text. `JoinLibrary` refuses a blank name this way:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/errors.rs:string_error}}
```

Use a typed error for any rule a caller might treat differently from another:
to choose an HTTP status, to translate a message, to offer a specific next
step. Keep strings for rules that can only ever be shown or logged. Matching
on message text is fragile, and the type that wraps the string is an
implementation detail.

If the command read just one stream, `execute` returns the refusal without
checking the version again. After reading more than one distinct stream,
`execute` checks every expected version with an empty append. This applies
to **any** error from `handle`. If the check succeeds, the original error
reaches the caller with its type intact. A version conflict triggers the
usual retry or `ConcurrencyError` if retries have run out. Any other store
error reaches the caller as `EventStoreError` instead of the refusal.
[What `handle` can rely on](command-execution.md#what-handle-can-rely-on)
shows why the check matters.

## `ConcurrencyError`

`ConcurrencyError(n)` means every permitted attempt ended in a version
conflict, and `n` is the policy's `max_retries`. You see it only after the
[retry policy](concurrency.md#the-retry-policy) is exhausted, or on the first
conflict if the policy allows no retries. A version conflict that a retry
resolved is never reported as an error.

Nothing was written. The command is safe to execute again, and whether to do
so is a policy decision for the caller: an interactive request usually reports
that the system is busy, and a background job usually waits and repeats.

On PostgreSQL this error can hide a failure that is not a conflict, a known
defect ([#105]): the backend treats SQLSTATE `23505` (unique violation) and
`P0001` (the default for `RAISE EXCEPTION`) on insert as version conflicts,
even from an index or trigger of your own. `execute` retries until the policy
runs out. The `postgres.version_conflict` warning carries the database error.
Neither a missing privilege (`42501`) nor an [append-only trigger](../how-to/postgres.md#failure-modes)
refusal (`P0002`) is a version conflict.

## `EventStoreError`

This variant wraps the backend-level error type,
[`eventcore_types::EventStoreError`](https://docs.rs/eventcore-types/latest/eventcore_types/enum.EventStoreError.html).
`execute` does not retry any of its causes. Through `execute` you can meet:

- `StoreFailure { operation }`: the store could not complete a read, an
  append, or a snapshot load or save. This is the only cause that may be
  transient.
- `DeserializationFailed`: an event in a stream the command read could not be
  decoded as the command's event type. See
  [How commands read events](events.md#how-commands-read-events). It will
  recur until the code can read the stream.
- `SerializationFailed`: an event returned by `handle` could not be written as
  JSON.
- `UndeclaredStream`: an event targeted a stream
  [outside the command's boundary](streams.md#how-events-reach-streams).

The last three are defects in the application and need a code change.
`VersionConflict`, the remaining variant you might expect, does not reach you
here: the executor turns version conflicts into retries and finally into
`ConcurrencyError`.

`StoreFailure` names the operation and drops the underlying error, a known
defect ([#95]). A disk that is full, a refused connection and a permission
error all arrive as the same value, so the caller cannot choose between
retrying and giving up, and the error you log says only `append_events
operation failed`. The PostgreSQL and SQLite backends log the database error
through `tracing` at the point of failure, and the file store records the I/O
error nowhere. Collect the backends' `tracing` output and correlate by time;
[Observe execution](../how-to/observability.md) shows the setup.

One `StoreFailure` is a lost race in disguise. When two connections write to
one SQLite file, the writer that loses SQLite's lock race gets `StoreFailure`
where a version conflict would be accurate, so `execute` does not retry it, a
known defect ([#88]). Write to a SQLite file through one store value, or retry
`StoreFailure` on append in your own code if your commands are idempotent.

`EventStoreError` is not re-exported by the `eventcore` crate ([#64]). With
`eventcore` alone you can match `CommandError::EventStoreError(_)` and print
or log the value; to match on the inner variants, add `eventcore-types` as a
dependency. Most applications do not need to, because the useful response to
all of them is to log the error with its message and return a generic failure.

A `StoreFailure` while committing events can leave the outcome unknown,
because the store may have committed before the connection was lost. If you
retry the command in that situation, it may be applied a second time. An
[idempotent](concurrency.md#idempotency) command makes that retry safe.

## `ValidationError`

`ValidationError(String)` is for input that is malformed rather than refused.
EventCore itself produces it in one situation: a command returns a snapshot ID
from `command_state_snapshot_id` without overriding the methods that serialize
and deserialize its state, whose default implementations return this error.
Beyond that the variant is yours. The snapshot methods should return it when
stored state cannot be read (see [Command-state snapshots](snapshots.md)), and
`handle` may return it for a command that should never have been constructed.

Prefer to make invalid commands unrepresentable instead. A `StreamId` cannot
be built from an empty string, and `AcquireCopies::new` in
[Streams](streams.md#declaring-the-streams-a-command-uses) refuses an empty
list. Validation at construction fails before `execute` is called, with an
error type that describes the input, and keeps `handle` about business rules.

## `ProjectionError`

`run_projection` returns
[`ProjectionError`](../reference/errors.md#projectionerror). Three variants
concern [leadership](projections.md#leadership):

- `LeadershipBusy { projector }` means another holder has the named lock.
  This is the normal result for a standby. Try again later.
- `CoordinationFailed(source)` means acquisition failed for a reason the
  coordinator did not identify as contention. As with `LeadershipBusy`,
  the runner has not read or applied any events.
- `LeadershipLost(source)` means a leadership check failed during the run.
  The runner stops. Work already done may be repeated on restart.

The last two preserve the coordinator error through `std::error::Error::source`.
Report it rather than treating an outage as a reason to stand by.

A failure to *release* leadership is different. `run_projection` awaits
release and [logs a warning](../how-to/observability.md#projections) on
error, but returns the original success or failure.

`Failed` covers failures while processing the projection. The message tells
a human which operation failed:

- A [decode failure](projections.md#when-an-event-cannot-be-decoded) stops the
  run by default, before `apply`. The message identifies the projector, row
  position, stream and stored type and includes the decoder diagnostic.
- If [`apply` fails](projections.md#when-apply-fails) and the projector answers
  `Fatal` or runs out of retries, the runner logs at error level. Both the log
  and the message include the projector name, position and `Debug` output of
  the last error. Treat these diagnostics as application data, not text to
  show a client.
- A failed checkpoint load ends the run immediately. A page read or a
  checkpoint save has its own retries while leadership holds. If a
  save failed after the read model changed, a restart can repeat the update.
  See [Checkpoints](projections.md#checkpoints-and-the-delivery-guarantee).

A terminal decode or `apply` failure leaves the checkpoint before that row.
Restarting without fixing an incompatible payload or a permanent projector
error will stop at the same place.

[#64]: https://github.com/jwilger/eventcore/issues/64
[#88]: https://github.com/jwilger/eventcore/issues/88
[#95]: https://github.com/jwilger/eventcore/issues/95
[#105]: https://github.com/jwilger/eventcore/issues/105
