# Design guidelines

Every guideline here follows from how EventCore executes commands and runs
projections, and each names the mechanism behind it so that you can tell when
a case of yours is different. You need to know what a stream, a command and a
projector are, from the [Tutorial](../tutorial/01-first-command.md) or from
[How a command executes](command-execution.md).

Most of the reasoning rests on how a command executes. It reads every event of
every stream in its [consistency boundary](streams.md#the-consistency-boundary),
one stream after another, on every attempt. Its append succeeds only if none
of those streams has gained an event since it was read; otherwise the whole
command runs again. An event is stored in exactly one stream, and a command
can append only to streams it read.

## Choose streams by what decisions read together

A stream is the unit of reading and the unit of conflict. Draw its edge around
the events that one decision needs in full and that change together:
everything about one copy, everything about one member.

A stream that is too wide costs you concurrency. If the library kept one
stream for a whole branch, lending any copy would fold the history of every
copy in the branch, and two desks lending unrelated copies would conflict,
because each read a stream the other appended to. A stream that many unrelated
commands append to turns ordinary load into
[`CommandError::ConcurrencyError`].

A stream that is too narrow costs you wide commands. If every loan had its own
stream, the rule "at most three open loans" would need all of a member's loan
streams, which the command could find only by discovering them from another
stream, and each one is a separate read and a separate place for a conflict.
When a rule counts or sums over a set of things, the events it counts belong
in one stream.

To test a proposed stream, name the decisions that read it: if each of them
needs most of its events, the edge is in the right place.

Keep boundaries small. Each stream in a boundary adds a read on every attempt
and adds its write rate to the command's chance of a conflict. A boundary
that grows with your data (every member, every copy of a title) is a case for
an [automation](#choose-between-one-command-and-an-automation).

Reading a stream the command does not write is legitimate: `PlaceHold` reads
the member's stream to confirm membership and writes only to the copy's. It is
cheap when that stream is written rarely. Every write to it conflicts with
every in-flight command that read it, so a frequently written stream in many
commands' boundaries, such as a settings stream or a counter, is a
[contention problem](concurrency.md#stream-design-decides-contention). If a
decision does not have to be invalidated when the value changes, pass the
value in as a command field instead.

## Put only what the decision reads in a command's state

Each command has its own `State` type. `LendCopy` keeps where the copy is,
who is waiting for it, whether the member has joined and a count of open
loans. It does not keep titles or due dates, because its rules do not read
them.

The state is rebuilt from events on each attempt and discarded afterwards, so
nothing else can use what you put in it, and every field is one more thing
`apply` has to maintain. When two commands need the same derived fact, extract
a small type that both states embed, as the tutorial does with `CopyStatus`
and `HoldQueue`, and keep the `State` types separate.

A stream that was never written reads as empty, so `State::default()` has to
mean "nothing has happened". `CopyStatus::Unknown` is the default for that
reason: a barcode the library never acquired is refused instead of being
treated as a copy on the shelf.

`apply` is not told which stream an event came from. A command that reads two
streams of the same kind tells their events apart by the stream ID in the
event's own fields. `apply` also cannot return an error, so a fold that meets
an event it did not expect records that in the state and lets `handle` refuse.

## Keep `apply` independent of stream order

`apply` sees all of one stream's events and then all of the next one's, never
the two in the order they were written, so let events from different streams
update different parts of the state
([The order of the fold](command-execution.md#the-order-of-the-fold)).

The design that goes wrong is "the last event wins" across streams. A field
such as `last_activity`, overwritten by every event, ends up holding the last
event of the last stream read, whatever the calendar said. Carry a comparable
value in the events (a date the caller supplied) and compare it in `apply`, or
keep one field for each stream and combine them in `handle`.

Dynamic discovery is the legitimate dependence on order: a command that
discovers a member's stream from a copy's history relies on the copy being
folded first, which the executor guarantees.

## Record each fact once, in the stream whose decisions need it

An event has one home. Choose the stream whose later decisions must see the
fact. `HoldPlaced` goes in the copy's stream because the decisions that read
it (who is next in line, may this copy be lent) are decisions about the copy.

Record a fact in two streams when two kinds of later decision each need it and
each reads only one of the streams. The loan limit reads only the member's
stream and shelf status reads only the copy's, so `LendCopy` returns
`CopyLent` for one and `LoanOpened` for the other. One command returns both,
so they are written together or not at all. Nothing else ties the pair
together: if two commands could each write one half, some history will
eventually contain a half. A projector receives both events, so a read model
that counts loans must count one of them.

The alternative to a second event is a wider read: the later command reads
both streams, or discovers the second from the first. `ReturnCopy` does this.
The copy's stream already says who borrowed it, so the command takes only a
barcode and discovers the member's stream. Prefer the wider read when the
later decision is rare, and the second event when it is frequent or would pull
a busy stream into many commands.

## Choose between one command and an automation

A multi-stream command and an automation both make something happen in a
second stream. With one command there is no in-between. With an automation
there is a period, usually short, in which the first fact is recorded and the
second is not, and a failure can make it long.

Use one command whenever one command has the information: the streams are few,
and known when the command is built or discoverable from the ones that are. A
copy that is out with no loan on any member's record is a broken state, so
lending is one command. The tutorial's reservation automation could be one
command too, because the hold queue is in the stream `ReturnCopy` already
reads; it is an automation there to teach the pattern.

Use an automation when the reaction depends on something outside the
triggering command's boundary. A step that waits for a due date or calls a
payment provider cannot be part of `handle`, which cannot wait or call out. A
step that touches an unbounded set of streams, such as notifying every member
with a hold on any copy of a title, would put all of them in one boundary.
Processes of this kind are what sagas and process managers are for, and an
automation is how you build one here. Its command must be safe to repeat,
because the projector that feeds it delivers at least once.
[Automations](../tutorial/06-automations.md) builds one, and
[Run automations in production](../how-to/automations.md) covers operating
one.

## Do not build on a refusal or an empty result

`execute` checks versions when it appends events. A refusal appends nothing
and is returned as `handle` decided it, from streams that were read one after
another and not at one instant ([#72]). A command that returns no events is
checked only by the in-memory store ([#58]). Both are known defects. An `Ok`
with events proves the decision was made against current history, and the
other two outcomes prove less. Do not record the refusal of a cross-stream
rule as a fact, and do not use an empty result to mean "nothing has changed".
[How a command executes](command-execution.md#what-handle-can-rely-on)
explains both.

## Enforce uniqueness with a stream for each claimed value

EventCore has no unique index across streams. A rule such as "one membership
for each email address" is enforced by making each value a stream and putting
that stream in the command's boundary. A stream that was never written is
expected at version 0, so of two commands that claim the same value at once,
one appends and the other runs again, reads the claim and is refused.

The listing adds an email address and an `EmailClaimed` event to the
tutorial's `JoinLibrary`:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/unique_email.rs:unique_email}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_coming_from/unique_email.rs:unique_email_race}}
```

The pattern has costs. Every value ever claimed is a stream that stays
forever. Releasing a value is another event in its stream, and changing one is
a command over three streams: the member's, the old value's and the new
value's. Two spellings of a value are two streams, so normalization has to
live in one function. The value becomes part of a stream ID, which is
permanent, limited to 255 characters and may not contain `*`, `?`, `[` or
`]`, so hash a value that is personal data or that can break those limits. And
the pattern covers only exact values. A rule over an open set ("no two members
with similar names") needs one stream that every such command reads, with the
contention that brings, or a check against a read model that may be out of
date.

The same pattern makes a request safe to repeat when the state offers no
natural answer: a stream for each request ID, claimed by the command that
serves the request.

## Separate tenants by stream ID or by store

EventCore has no tenant concept. A store is one namespace of stream IDs, and
`run_projection` selects events by type name alone.

Putting the tenant in every stream ID (`acme-member-12`) isolates commands,
because a command reads only the streams it names. Build IDs in one function,
since a mistake there crosses tenants. Every projector still receives every
tenant's events and has to key its read model by tenant, and one tenant's
history cannot be removed or moved on its own. Only the PostgreSQL
[transactional runner](../how-to/postgres-transactional-projections.md) can
select events by stream ID prefix.

Giving each tenant its own store (a database, a SQLite file, a directory)
leaves isolation and removal to the storage system. You then run migrations,
projections and connection pools for each tenant, and you choose the store
value before calling `execute`: nothing in EventCore routes between stores,
and no command or projection spans two.

## Bound a long history by starting a new stream

A command reads each stream in its boundary from the first event, and
EventCore cannot close, truncate or archive a stream. A stream grows with the
activity of one thing, so one that grows quickly is often too wide, and
narrowing it is the first remedy.

When one thing accumulates history without end, put a period in the stream
ID, as in `member-12-2026`. The date is already a command field, so the
command can name the current period's stream without a lookup. A command that
closes a period reads the old stream and appends to both, atomically: a
closing event to the old one, and to the new one an opening event that carries
whatever the next period's decisions need.

Nothing in the store prevents a later append to the old stream, so your
commands have to fold the closing event and refuse. A rule that spans periods
needs both streams in its boundary or the value carried forward. The old
streams stay in the store, and a projector rebuilt from the start still
receives their events.

When a stream should stay whole, a
[command-state snapshot](snapshots.md) shortens the read. It does not reduce
contention, and it has costs that a short stream does not repay.

## Pass time, randomness and new IDs in as command fields

Anything a decision uses that is not in a stream must be a field of the
command, set by the caller before `execute`. `LendCopy` carries `today`, and
`handle` computes the due date from it. A command that creates something
carries the new thing's ID. `handle` runs once for each attempt, so a clock
read or a random ID generated inside it differs between attempts and cannot be
pinned by a test
([Why `apply` and `handle` are plain functions](command-execution.md#why-apply-and-handle-are-plain-functions)).

A caller-supplied ID also makes creation safe to repeat. If a request is
delivered twice with the same ID, the second command reads a stream that
already has its first event and can refuse or record nothing. EventCore has no
command deduplication, so this is how you get
[idempotent](concurrency.md#idempotency) creation.

## Design events for readers that do not exist yet

An event is read for as long as the system lives, by commands and projectors
you have not thought of, and a reader is given the event's fields and little
else ([Events](events.md#what-is-stored)).

Record the values that were decided. `CopyLent` stores the due date, not a
loan period from which a later reader would have to reconstruct it. Include
the ID of everything the fact relates to: `CopyLent` names the member, which
is what lets `ReturnCopy` discover the member's stream. If any reader may want
to know when something happened or who did it, that goes in a field too.

Keep personal data out. EventCore has no erasure facility, so a name or an
address in an event, a stream ID or a command-state snapshot is there for
good. Store a reference to a record you can delete, or encrypt the field with
a key you can destroy.

Validate in commands, and keep the types stored in events permissive. A type
that validates when it is deserialized, as types derived with `nutype` do, is
part of the stored format.

> **Warning:** If you tighten such a rule, stored events that break the new
> rule stop deserializing. Commands that read those streams fail with
> `EventStoreError::DeserializationFailed`, and `run_projection` leaves the
> events out without an error, a known defect ([#66]). Tests on the in-memory
> store do not show it, because that store never deserializes ([#101]). To
> tighten a rule, add a new variant with a new type, as
> [Evolve event schemas](../how-to/schema-evolution.md) describes.

## Share one event enum, and review every fold when it grows

A command has a single `Event` type, and every event in every stream it reads
is deserialized into it ([Events](events.md#how-commands-read-events)). Streams
that any command might read together therefore share one enum, which for most
applications means one enum. A second enum is safe only for streams that no
command will ever combine with the first, such as a separate bounded context
with its own stream ID prefix.

A wildcard arm in `apply` is the norm, because a command folds only the
variants its decision needs. Its cost is that a newly added variant is ignored
by every such fold without a compiler error, so adding a variant means
reviewing each `apply`.
[Designing event types](events.md#designing-event-types) gives the costs of
one enum and says when a fold that lists every variant is worth writing.

## Name things for the long term

These names are stored or used as keys, so each has to be stable from the
first deployment.

| Name | Where it is used | If you change it |
| --- | --- | --- |
| Stream ID | The key of a stream. | You are addressing a different, empty stream. |
| [`Event::event_type_name()`] | Stored with every event; `run_projection` selects events by it. | Projectors stop receiving events stored under the old name, without an error ([#73]). |
| Variant and field names | Inside every stored payload. | Old events fail to deserialize, unless a serde attribute keeps the old name. |
| [`Projector::name()`] | Key of the checkpoint and of the leadership lock. | The projector starts again from the first event. |
| [`command_state_snapshot_id`] | Key of a command's snapshot. | The command replays in full and stores a new snapshot. The hazard is keeping it when the state's shape changes; see [Command-state snapshots](snapshots.md). |

Build each kind of stream ID in one function (`member-<id>`, `copy-<id>`), so
that no two call sites format it differently. Return a fixed string from
`event_type_name`; a name derived from the module path changes when code
moves.

[`CommandError::ConcurrencyError`]: https://docs.rs/eventcore/latest/eventcore/enum.CommandError.html#variant.ConcurrencyError
[`Event::event_type_name()`]: https://docs.rs/eventcore/latest/eventcore/trait.Event.html#tymethod.event_type_name
[`Projector::name()`]: https://docs.rs/eventcore/latest/eventcore/trait.Projector.html#tymethod.name
[`command_state_snapshot_id`]: https://docs.rs/eventcore/latest/eventcore/trait.CommandLogic.html#method.command_state_snapshot_id
[#58]: https://github.com/jwilger/eventcore/issues/58
[#66]: https://github.com/jwilger/eventcore/issues/66
[#72]: https://github.com/jwilger/eventcore/issues/72
[#73]: https://github.com/jwilger/eventcore/issues/73
[#101]: https://github.com/jwilger/eventcore/issues/101
