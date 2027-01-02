# Concurrency and retries

Two desks scan the same copy in the same second. Both commands read a history
in which the copy is on the shelf, and only one of them can be right. What
follows covers which pairs of commands conflict, what EventCore does when
they do, how to tune it, and which concurrency problems it leaves to you. It
builds on [How a command executes](command-execution.md).

## Optimistic concurrency

EventCore never locks a stream while a command decides. A command reads its
streams, decides, and then asks the store to append its events on one
condition: that every stream it read is still the length it was. This is
optimistic concurrency control, which
[Event sourcing from first principles](../foundations/event-sourcing.md#two-writers-and-the-version-check)
introduces.

When the condition fails, the store writes nothing and rejects the append with
a version conflict. `execute` then runs the command again from the beginning,
and the second decision may differ from the first. In the test below two desks
try to lend the same copy. The first desk has already read the copy's stream
and seen it on the shelf when the second desk's loan commits:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/concurrency.rs:lost_race}}
```

The first desk did not receive a concurrency error. Its first attempt hit a
version conflict, its second attempt read a history in which the copy was out,
and `handle` refused on the business rule. The caller sees the answer it would
have seen had it arrived a moment later. A version conflict that a retry
resolves is visible only in
[`ExecutionResponse::attempts`](https://docs.rs/eventcore/latest/eventcore/struct.ExecutionResponse.html#method.attempts)
and in your metrics.

## What conflicts and what does not

An append conflicts if any stream the command read has changed since that
read. This holds even for an empty append. The stream does not have to be
one the command writes to. Reading it is enough, as
[the `PlaceHold` example](streams.md#the-consistency-boundary) shows.

The following do not conflict:

- Commands whose sets of streams do not overlap. Lending `copy-7` to
  `member-12` and `copy-8` to `member-30` at the same instant both commit on
  the first attempt.
- Commands that read the same stream when neither writes to it.
- A command and a projection. Projections read what has been committed and
  take no part in version checks.
- A command and an earlier change it has already seen. Only changes that land
  between a stream's read and the append count.

The last item marks the limit of the protection. The check covers the window
inside one call to `execute` and not the time a person spends looking at a
screen. If a librarian opens a member's record, waits a minute, and submits a
change, the command reads the member's stream when it executes, a minute after
the screen was drawn. EventCore offers no way for a caller to say "I expect
this stream to be at version 12". If a decision must depend on what the user
saw, send what they saw as a field of the command and compare it with the
state in `handle`.

On [SQLite](../how-to/sqlite.md#how-writers-share-a-file), an append with
events takes the database write lock before checking versions. A second
connection that gets the lock after the first commits sees the new versions.
A stale expectation triggers the usual retry. If the lock wait itself times
out, the result is `StoreFailure`, which `execute` does not retry.

With the default policy a contended command may run `handle` five times and
discard all but the last result, so your code has to be safe to run again;
[Why `apply` and `handle` are plain functions](command-execution.md#why-apply-and-handle-are-plain-functions)
states the rule.

## The retry policy

[`RetryPolicy`](https://docs.rs/eventcore/latest/eventcore/struct.RetryPolicy.html)
controls how many times `execute` tries again after a version conflict and how
long it waits between attempts. `RetryPolicy::new()` and
`RetryPolicy::default()` are the same policy: up to 4 retries after the first
attempt, which is at most 5 attempts, with exponential backoff from a 10 ms
base and no metrics hook. The policy also limits each attempt to
[1,024 distinct streams](streams.md#discovering-streams-at-run-time) by
default, even when retries are disabled.

Only a version conflict at append triggers a retry. The same policy applies
when `handle` returns no events and when `execute` checks an error from
`handle` after reading more than one distinct stream. In both cases the
append is empty. A conflict discards the decision; any other store failure
ends execution. A single-stream refusal needs no append and returns at once.

`BackoffStrategy::Exponential { base_ms }` starts at `base_ms` and doubles
that base for each further retry. EventCore multiplies each delay by a
random factor between 0.8 and 1.2 to keep commands that conflicted together
from retrying in step. With the defaults, the four waits are about 10, 20,
40 and 80 milliseconds.

`RetryPolicy::max_delay(DelayMilliseconds)` caps each exponential wait
**after** this jitter. With the default cap of 5,000 ms, a 4,500 ms delay
multiplied by 1.2 results in a 5,000 ms wait, not 5,400 ms. A cap of zero
removes the wait without disabling retries. The cap is not a deadline for
the command.

`BackoffStrategy::Fixed { delay_ms }` waits exactly `delay_ms` every time
by default. It suits tests and cases where you want a predictable bound:
the total wait is at most `max_retries × delay_ms`.

If commands often conflict together but you don't want the delay to grow,
set `RetryPolicy::fixed_jitter(true)` with `Fixed`. Each retry draws a new
factor between 0.8 and 1.2 and applies it to the original delay. For a 100 ms
base, even the fourth retry waits about 80–120 ms. Neither fixed mode uses
`max_delay`.

`max_retries(0)` disables retrying. The first version conflict is returned to
the caller as a `ConcurrencyError`, which is the right choice when the caller
has its own retry loop.

### Observing retries

A [`MetricsHook`](https://docs.rs/eventcore/latest/eventcore/trait.MetricsHook.html)
is called once before each retry's delay, with a
[`RetryContext`](https://docs.rs/eventcore/latest/eventcore/struct.RetryContext.html)
holding the streams the failed attempt read, the number of the retry about to
be made (starting at 1), and the delay about to be slept.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/concurrency.rs:metrics_hook}}
```

The hook runs on the executing task, so it should record and return. It is not
called for the first attempt or when retries are exhausted, and it is not told
which stream conflicted. EventCore also emits a `tracing` warning for each
retry and `command failed after exhausting retries` at ERROR when retries
run out. Both events and the hook list the streams read in order, including
discovered streams, whether or not the command uses snapshots.
[Observe execution](../how-to/observability.md) lists the fields.

### When retries run out

If the last permitted attempt also conflicts, `execute` returns
`CommandError::ConcurrencyError(n)`, where `n` is the policy's `max_retries`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_concepts/concurrency.rs:retries_exhausted}}
```

The error carries only that number. It does not identify the stream or the
versions involved; the PostgreSQL and SQLite backends log those as `tracing`
warnings when they detect the conflict. Nothing was written, and
[Errors](errors.md#concurrencyerror) covers what a caller can do next. A
steady rate of this error means some stream is in too many boundaries at once.

## Stream design decides contention

Because the unit of conflict is the stream, the way you divide history into
streams decides which operations can proceed in parallel. Had the library one
stream, `library`, holding every event, every command would read it, every
pair of commands would conflict, and two desks could never complete a loan at
the same moment.
With one stream per member and one per copy, a loan conflicts only with other
activity on that copy or that member.

The test for any stream boundary is whether its conflicts are useful. A
conflict is useful when the other command could have changed this command's
decision, and waste when it could not. Two loans to the same member must
conflict, or the three-loan limit could be broken. A loan and an unrelated
hold on the same copy also conflict, though neither affects the other. That
is the cost of keeping a copy's facts in one stream, and it is small because
one copy sees little traffic.

A stream that many commands read and none of them write follows the same
arithmetic. Reading it costs almost nothing while it is rarely written. Every
write to it invalidates the expected version of every command that has read
it but not yet appended, so a shared stream that is written often becomes a
point of contention for the whole system. A `settings` stream that every
command reads for the loan period is cheap if settings change twice a year
and expensive if something appends to it every second. You can also pass the
value as a command field, taking the stream out of the boundary altogether.

Fairness is not guaranteed. Under sustained contention on one stream, a given
command can lose every race and exhaust its retries while others succeed.
[Design guidelines](design-guidelines.md#choose-streams-by-what-decisions-read-together)
works through how to choose streams with this in mind.

## Idempotency

A command is idempotent when running it a second time changes nothing.
EventCore has nothing built in for this. It keeps no memory of the commands it
has executed, stored events carry no command ID or correlation ID, and
`execute` returns no event IDs that a caller could use to recognise its own
earlier write. The same command value executed twice is read, folded and
decided twice.

Repeats happen whenever a caller cannot tell whether its first call took
effect: an HTTP client times out and sends the request again, a message broker
delivers a message twice, an automation restarts from a checkpoint older than
its last action, or your own code wraps `execute` in a timeout and the future
is dropped during the append.

The first defence is a decision that is idempotent by its own rules. Most
commands have one. A second `LendCopy` for the same copy is refused because
the copy is out, and a second `ReserveCopy` finds the copy reserved and
records nothing. When the repeat is refused, the caller has to read the
refusal correctly: `CopyNotOnShelf` after a timeout may mean its own first
attempt succeeded.

Where the state gives no natural answer, as with two deliberate and identical
payments, have the caller supply a request ID and record it. Put the ID in
the event, collect the IDs in `apply`, and have `handle` return no events when
it sees one it has already recorded. That empty result is sound on every
backend, because a request ID once recorded stays recorded. The cost is that
the set of IDs grows with the stream and is folded on every execution. Keeping
the IDs in the stream of the entity the request acts on limits each command
to that entity's requests. Alternatively, give each request a stream of its
own, such as `request-<id>`, declare it in the command, and write a marker
event to it with the business events; a repeat then finds the marker after
folding one event, and two concurrent repeats conflict on that stream so that
exactly one commits.
[Call EventCore from a web handler](../how-to/web-handlers.md#make-retried-requests-harmless)
has the worked example.

## What EventCore does not provide

**Pessimistic locks.** EventCore has no way to reserve a stream ahead of a
decision. Some backends serialize appends internally: the PostgreSQL backend
takes transaction-scoped advisory locks on the streams of a write, in a fixed
order, for the duration of the append. Those locks make the version check
atomic and are released at commit. You cannot hold one.

**Transactions across stores or systems.** One `execute` call is atomic
within one event store. It cannot include a second store, a row in another
database, or a message on a queue. To affect another system, record the fact
and let an [automation](../tutorial/06-automations.md) carry it there
afterwards, at least once, as
[Projections](projections.md#checkpoints-and-the-delivery-guarantee) explains.

**Transactions across commands.** Two commands are two commits. If an
operation must be all or nothing, make it one command over all the streams
involved.

**Timeouts or cancellation.** `execute` runs until it succeeds or fails. You
may wrap it in a timeout, but dropping the future during the append leaves the
outcome unknown to the caller. On SQLite a write submitted to the blocking
pool can still commit after the timeout. An [idempotent](#idempotency)
command makes the retry safe.

**An order among concurrent commands.** When two commands race to advance
the same version, the first to commit wins. EventCore does not guarantee
that this is the first caller.
