# Store events in files and merge with git

The file store keeps an application's events as files in a directory that you
commit to git, and it can bring together the histories of two clones that
both recorded events while apart. This guide covers the development version
**after 3.1.0**. If you already merge stores, read
[Upgrading an existing store](#upgrading-an-existing-store) before running
an automatic resolver. You need commands that already run on another store
and a working knowledge of `git merge`. The parts on merging
assume [Streams and consistency boundaries](../concepts/streams.md) and
[Concurrency and retries](../concepts/concurrency.md), because merging is
what happens when the version check those chapters describe could not run.

In this guide a *clone* is one git clone of the directory. Within one clone
the store has one writer at a time. Histories can diverge on two clones or
on two git branches in the same clone.

## Add the crate

Enable the `fs` feature of `eventcore` to use the file store. If you run
projections, also add `eventcore-types` for the traits you implement on a
[wrapper](#run-a-projection). Use the same Git revision for both crates
and commit `Cargo.lock` to pin it.

```toml
[dependencies]
eventcore = { git = "https://github.com/jwilger/eventcore", branch = "main", features = ["fs"] }
# Only for the projection wrapper below:
eventcore-types = { git = "https://github.com/jwilger/eventcore", branch = "main" }
```

For the next two examples, import
`use eventcore::fs::{FileEventStore, FsConfig, FsyncPolicy};`. If you depend
on `eventcore-fs` directly, use `eventcore_fs` in place of `eventcore::fs`.
That direct dependency is required on 3.1.0, which lacks the `fs` feature.
The development version also adds `FsEventStoreError::BranchDecode`, which
breaks exhaustive matches and requires a major release.

## Open a store

[`FileEventStore::open`][store] takes the root directory, creates it and its
subdirectories if necessary, and reads every transaction file into an
in-memory index. There is no migration step.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:open}}
```

The store implements `Clone`, and every handle made that way shares one
index. Opening takes an exclusive operating-system lock on the root, held
until the last handle is dropped and any queued write finishes. A second
`open` on the same root, from the same process or another, fails with
`FsEventStoreError::StoreLocked`, so a long-running service and a
command-line tool cannot use one directory at the same moment.

`open_with_config` takes an [`FsConfig`][config].

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:open_with_config}}
```

`with_fsync` chooses between `FsyncPolicy::Full`, the default, and
`FsyncPolicy::None`. Under `Full`, a successful append has flushed the
transaction file before rename and `events/` afterwards. `None` skips the
flushes for faster tests. A power failure can then lose recent writes.

`Full` requires a Unix filesystem with directory sync. Both the event and
checkpoint stores check this on open and flush the parent of each directory
they create, including missing components of the root. Where directory sync
is unavailable (including Windows), `Full` fails at startup. Use `None` only
if losing recent writes is acceptable.

If the directory flush fails, the append reports `StoreFailure` even though
the file is visible. The store counts those events in stream versions.
Inspect the [source chain](observability.md#diagnose-a-store-failure) for
the I/O error and check the history before retrying. For `reconcile`, check
`status()` first: a resolution can be visible even though the flush returned
`InitFailed`.
Dropping an append future (for example,
on timeout) does not stop a queued write either. The worker keeps both locks
through publication, but an immediate read can race it. Wait for the writer
to finish or reopen the store before deciding whether to resubmit. Retrying
at the same expected version cannot commit the same write twice; running
`execute` again can, since it reads a fresh version.

`with_replica_id` sets the identifier this clone stamps on ordinary appends.
[Replica identity](#replica-identity-and-copied-directories) says when you
need it.

## What is on disk

A root in full use, with projections running, looks like this.

```text
library/
├── .gitattributes        written once if absent
├── .gitignore            written once if absent
├── events/               one file per transaction: commit this
│   ├── 0197…a1.jsonl
│   └── 0197…b7.jsonl
├── .eventcore/           replica identity and command-state snapshots
├── checkpoints/          projector positions
├── index/                local ingestion order
├── locks/                projector leadership locks
├── tmp/                  files being written
└── .lock                 the store lock
```

An ordinary append with events produces one file in `events/`, however many
streams it writes to. The transaction and each event get fresh UUIDv7 IDs.
The filename is the transaction ID followed by `.jsonl`. The file appears
by a rename, so a multi-stream write is whole or absent. A command
[without events](../concepts/command-execution.md#commands-that-emit-nothing)
checks every expected version against this clone's history but creates no
transaction file. A resolution always creates one, even for an empty
`Resolve`: the decision itself must reach other clones.

The file is JSON Lines. Its header lists all known tips of the transaction
graph as parents. `stream_bases` records the version of each stream the
transaction **writes**, just before the write. A resolution header also
names the fork it settles in `resolves`. Each following line is one event.
The store computes stream order and versions from the graph when it opens.

For a resolution, the store derives UUIDv8 transaction and event IDs from
the decision's contents and history. Even two equal events in one decision
get distinct IDs. The replica ID is synthetic and the timestamp comes from
the parent transactions, not the writing clone's clock. That lets
[matching decisions](#when-two-clones-resolve-the-same-fork) produce the
same file. Do not use those fields to identify who resolved a fork or when.

New transactions preserve JSON integers such as `u128::MAX` without first
converting them to floating point. This also applies to resolution events.
Version 3.1.0 could round integers outside the `i64` and `u64` ranges before
writing the file. Reopening cannot recover digits already lost. If you stored
such numbers, compare them with an independent source before relying on
replayed state. Do not edit the transaction files in place.

A transaction file is never modified after the rename. New headers carry a
SHA-256 hash of the event lines, and a file whose events no longer match it
is left out and listed by `integrity_failures()`. The hash does not cover the
header, and a file that does not parse makes `open` fail with
`FsEventStoreError::Corrupted`.

## What to commit

Commit `events/`, `.gitignore` and `.gitattributes`, and nothing else from
the root. The store writes the two git files when it opens a root that lacks
them, and never overwrites an existing one. The `.gitignore` excludes
everything else in the root, all of which is derived from `events/` or
describes this clone alone. The `.gitattributes` holds one line,
`events/** merge=union`, which keeps git from writing conflict markers into
a transaction file.

> **Warning:** If you maintain the `.gitignore` yourself, keep `.eventcore/`
> in it. The directory holds this clone's replica identity. Committing it
> hands the same identity to every clone, and the store can then no longer
> tell two writers apart.

Each transaction is a new file, so git can keep both branches' additions
without a text conflict. That does not mean their decisions agree.

## Merge two clones

### What a fork is

On every other backend the version check keeps two `LendCopy` commands for
`copy-7` from both committing. Two clones of a file store cannot check
against each other. Suppose the main desk and the bookmobile each have a
clone, and both read `copy-7` at version 1, on the shelf. The main desk lends
it to Ada and the bookmobile lends it to Grace. After `git merge`, `events/`
contains both transactions. The store calls this a *fork*: two or more
transactions wrote to the same stream from the same base version, here
`copy-7` at version 1.

The store does not treat a fork as an error. Both transactions stay in the
stream, and reading `copy-7` after the merge returns both `CopyLent` events,
in an order every clone computes identically. What the store cannot know is
what your domain wants to happen when a copy has been lent twice.

A read-only stream still participates in the local version check. It does
not count as a write when histories meet. If both desks read `copy-7` but
write only to different member streams, there is no fork. A clean merge
therefore does not prove that each desk's decisions would still have been
valid if it had seen the other desk's changes.

### Prepare the directory

**Pause commands and projections and let in-flight work finish before
merging.** The store lock excludes other writers using EventCore, not Git.
After `git pull` or `git merge` finishes, open the store or, if it is already
open, call `refresh` (new after 3.1.0). Here another desk has lent a copy
without conflicting with a local loan:

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:refresh}}
```

`refresh` rescans every transaction file, preserving local ingestion order
and assigning new positions to previously unseen events. It replaces the
index for every clone of the handle without giving up the directory lock.
Neither reads nor appends rescan on their own. During a refresh, new reads
that need the index fail and writes wait. If the scan fails, the index stays
unavailable for both; repair the problem and refresh again. A
successful scan can still report forks or incomplete history. Check the
status rather than assuming the merge was clean.

Leave `.eventcore/snapshots/` in place. When a command loads a local
[command-state snapshot](../concepts/snapshots.md), the store checks that
its saved versions still cover the same events in the same order. It ignores
snapshots invalidated by a merge or branch switch, and old files without
that check. If you downgrade to 3.1.0, remove the local snapshot files while
the store is closed: that version cannot read the new format and requires
manual invalidation after every history change.

### Detect forks

After opening or refreshing, ask for the store's status.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:detect}}
```

[`status`][status] returns a snapshot of the loaded history. Inspect
`dangling()` for missing parents and `integrity_failures()` for files whose
events no longer match their hash. If either list is nonempty, restore the
missing or damaged files and refresh or reopen before making decisions. The surviving
events are readable for diagnosis, but `append_events` returns `StoreFailure`
and `reconcile` returns `Corrupted` before calling the resolver until the
history is complete.

`forks()` lists unsettled forks in stream and base-version order, with the
competing transaction IDs for each. `detect_forks()` returns just that list.
`is_clean()` is true when all three lists are empty. Check
[`replica_conflicts()`](#replica-identity-and-copied-directories) separately:
it warns of possible identity sharing even on a clean store.

**Joining histories is not settling a fork.** If the desk registers a new
member after merging, that transaction descends from both loans. The fork
remains visible, even after reopening. Commands can still run, so decide
which operations to suspend until the double loan is settled.

### Settle forks with a resolver

[`reconcile::<E, _>`][reconcile] builds the contexts for **all unsettled
forks** before it calls your *fork resolver* or writes any decisions. There
is no stream selector. Choose an `E` that can decode every branch event,
even for forks you intend to leave open or acknowledge without events.

If a branch payload is valid JSON but cannot be decoded as `E`, the call
returns `FsEventStoreError::BranchDecode { stream_id, transaction_id, source }`.
The IDs name the stream and the transaction containing the event, which can
be a later write on the branch. `source` is the `serde_json::Error`. This
is not evidence of a corrupt file. Even if only the last fork fails, the
resolver has not run and the call has written nothing. Correct the event
type or its [decoder](schema-evolution.md) and retry.

After that check, the store calls your resolver once per fork in turn.
The `ForkContext` gives you the stream, its base version and one `BranchView`
per competing transaction, sorted by transaction ID. `transaction_id()`
identifies the write that started the branch. `events()` includes that
write and later events on **this stream alone** on that side, in canonical
order. If the bookmobile lent the copy and then recorded its return before
merging, you see both. Events written after the sides joined belong to
neither branch. Read the merged stream if you need those or the common past.

Here the library records a dispute rather than deciding who has the book.
This resolver assumes the only relevant changes are the two loans.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:reconcile}}
```

- `ResolutionOutcome::Resolve(events)` writes one transaction containing the
  decision and the events, without running a command. No `handle` checks
  your rules. `Resolve(Vec::new())` records the decision alone and counts
  toward `resolved_count()` without advancing any stream.
- `ResolutionOutcome::Unresolvable(reason)` leaves the fork open and writes
  nothing for it. A successful call can therefore leave work to do.

`ReconcileReport::unresolved_forks()` returns `&[UnresolvedFork]` in resolver
order. Each entry's `fork()` identifies the stream, base version and competing
transactions; `reason()` gives your explanation. The reason lives only in
this report, not in `status()` or the transaction files. Save it separately
if a librarian will need it later. `unresolved_streams()` still returns the
stream IDs in the same order. A stream can appear more than once if it
forked at different versions.

Each decision extends **all current tips**, including later local work and
any preceding resolution. You can settle several forks in one call or over
several calls. The `resolves` marker covers one stream, one base version,
the competing transaction IDs and the writes reviewed on each branch. If
both desks lent the same copy to the same member, the same two transactions
forked both streams. Settling the copy does not settle the member. A third
writer at the same base or a previously unseen continuation of either branch
requires a fresh decision. Later writes shared by both sides do not.

> **A call is not one transaction.** Once callbacks begin, the store writes
> each resolution separately. If a later resolution cannot be serialized or
> written, earlier decisions stand. Even the last file may be visible after
> a failed directory flush. Check `status()` and the affected streams before
> retrying.

### Settle forks with commands

If the decision needs business-rule checks or the whole merged stream, run
ordinary commands first. Then use the resolver to acknowledge the forks
whose outcomes you have reviewed.

The example's policy for a double loan is to record a `LoanDisputed` event
naming every member the copy went out to. `LoanDisputed`, the `DisputeLoan`
command and the `Disputed` status are additions to the tutorial's model.
`LendCopy` treats a disputed copy as not on the shelf, so nobody else
borrows it until a librarian sorts out who has it.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/domain.rs:dispute_loan}}
```

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:settle_with_commands}}
```

Here the desks double-lent two copies and also forked a member stream. The
example treats `NoDoubleLoan` on that stream as needing no further event.
Its final resolver can acknowledge every fork only because the example has
accounted for all three. In an application, return `Unresolvable` for any
fork you have not reviewed. If interrupted between the command and the
acknowledgement, check the stream before repeating the command.

### When two clones resolve the same fork

If the main desk and the bookmobile start with the same complete history
and their resolvers return a byte-identical `LoanDisputed` event, git sees
one new file, not two disputes. This works for `Resolve(Vec::new())` too.
The filenames and contents match byte for byte when both clones make the
same sequence of decisions and each produces the same serialized events
in the same order.

The same fork alone is not enough. An unrelated append on one clone changes
the tips that the decision names as parents. Different outputs, even just a
different key order in a JSON payload, can also produce distinct files.
Keep event and map ordering deterministic. Distinct decisions that write
to the same stream from the same base **fork again** when merged. Empty
acknowledgements do not write a stream.

If histories, resolver inputs or software versions differ, coordinate:
have one clone resolve and share the files. Always run an ordinary
compensating command on just one clone and share its transaction. Ordinary
appends get fresh IDs even for identical payloads. The store does not
retroactively combine decisions or remove duplicate events.

### A startup sequence that works

1. Stop work on the directory, wait for ongoing operations and merge.
2. Open or refresh the store and call `status()`. Stop on an error, missing parents or
   integrity failures. Investigate unexpected `replica_conflicts()`.
3. Review `forks()` and [coordinate decisions](#when-two-clones-resolve-the-same-fork).
   Check `unresolved_forks()` for any refusals and their reasons. Take a fresh
   status before resuming work that depends on those streams.
4. Commit and push the new files in `events/`, including any decisions
   without events, so other clones see the decisions instead of repeating them.
5. Rebuild any read model that cannot take late arrivals, as described under
   [Projections after a merge](#projections-after-a-merge).

### Ordering after a merge

A merge can insert the other side's events before events you already had, so
the version of a given event can change when a merge lands. Do not store a
stream version outside the store and expect it to identify the same event
later.

A projection receives events in the order in which this clone first saw
them. Previously unseen events imported by a merge are delivered after
everything already ingested, even if they sort earlier in their stream. Delivery order
can therefore differ from stream order and from one clone to another.

> **Warning:** A `StreamPosition` from the file store means something only
> in the clone that produced it, which is why `checkpoints/` is not
> committed. Do not send a position to another clone, and do not compare
> positions from two clones.

### Projections after a merge

After an additive merge a projector resuming from its checkpoint sees events
new to this working copy, including new resolution events. Merging an
identical resolution file already present adds no events. An empty decision
also gives the projector no event.
That is enough for a projector whose result does not depend on the order in
which concurrent events reach it, as the catalog's does not: `LoanDisputed`
overrides whatever the two loans left behind. Any other read model has to be
rebuilt after a merge, and [`topology_generation`][generation] helps you
notice one.

> **Switching branches is different.** A checkout can remove events without
> removing them from your read model. If a merge later restores them, they
> keep their old sequence numbers. The reader refuses to resume if events
> disappeared or returned behind the checkpoint, even when the checkpoint
> event itself is unchanged. Use separate working directories and models,
> or [rebuild the affected projections](#recover-a-file-projection).
> This applies even to projections that tolerate out-of-order delivery.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:generation}}
```

The topology generation counts transactions with more than one parent,
not forks or decisions. Here the resolution joins two tips, so it adds one.
If an ordinary append had joined them first, it would have added one and
the resolution would have added nothing. Importing files can reorder streams
without adding any multi-parent transaction. Store the generation next to
the read model to help catch unnoticed changes, but do not wait for it to
rise before handling a merge.

A [replay](#recover-a-file-projection) with `from_beginning()` or a fresh
projector name still follows this clone's ingestion order. If the model
requires canonical stream order, rebuild it from stream reads instead.

## Run a projection

`FileEventStore` implements the event reader. Checkpoints and leadership are
separate types, `FileCheckpointStore` and `FileProjectorCoordinator`, each
opened on the same root. `run_projection` takes one value that implements
all three traits, so wrap them.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:projection_backend}}
```

Pass `&FileBackend` to `run_projection`, and `backend.events()` to `execute`
and to the merge methods. If you already have a wrapper, forward
`read_event_results` as well as `read_events`. Otherwise an incompatible
payload fails the whole poll and your projector's `on_decode_error` cannot
decide what to do at that position.

Forward `try_acquire`, `is_contention`, `check_leadership` and `release` to
`FileProjectorCoordinator`. Without `is_contention`, a busy lock looks like
`CoordinationFailed` rather than `LeadershipBusy`. Because the file coordinator
is separate from the checkpoint store, the wrapper can use the default
[`save_checkpoint_on_session`](custom-backend.md#implement-projectorcoordinator).
It returns `None`, so the runner calls the wrapper's `CheckpointStore::save`.

`FileCheckpointStore::open` flushes each checkpoint before replacing the old
file and flushes `checkpoints/` afterwards. A directory flush error means the
new value is visible but might not survive a crash. Retry the same position.
To skip flushes in tests, call `FileCheckpointStore::open_with_config` with
`FsConfig::new(root).with_fsync(FsyncPolicy::None)`. Configuring just the
event store does not change the checkpoint policy. Leadership
is an operating-system lock on a file in `locks/`, so it excludes other
processes on the same machine and is released if the holder dies.

### Recover a file projection

`index/ingestion.log` records when this working copy first saw each event.
Keep it: the transaction files alone cannot recover that order. If the log
is lost, opening the store assigns new sequence numbers in canonical order.

`FileCheckpointStore::load` reads a position, not the history. On the next
page read the store checks the sequence number and a fingerprint of all
visible event IDs through that position, **before filtering**. A mismatch
returns `StoreFailure` (`Operation::ReadEvents`) and logs that the checkpoint
does not match. Retrying against the same history will not help. `status()`
can be clean in either case.

A match verifies only the history **through the checkpoint**. If `apply`
updated the model but its checkpoint save failed, restoring a branch can
insert an event between the checkpoint and that update. A last-applied
position in the model could then hide the restored event. After a history
change, resume only if the prefix matches and the model is known to agree
with the checkpoint. If it might be ahead, rebuild even if the read succeeds.

**Upgrading from 3.1.0:** old positions contain only a sequence number and
are rejected even on a linear history. Rebuild once. Do not share checkpoints
between versions; older readers cannot check the new positions.

1. Stop the projector and close the store before restoring files. Confirm
   that `events/` contains the intended history, then reopen and check `status()`.
2. Start with an **empty** read model isolated from other writers. Discard
   any last-applied position with the old model. Suppress external effects
   during replay or deduplicate them by a stable business identifier.
   Positions can change on rebuild or upgrade.
3. Use a fresh projector name or [rebuild in place](projections-in-production.md#rebuild-in-place)
   with `from_beginning()`. This bypasses the old cursor, not the need for a
   healthy ingestion log. The first applied or skipped position saved under
   leadership replaces the old cursor. If no save happens, even on an empty
   successful run, the old cursor is still there. Keep the flag set until a
   successful rebuild saves a new position.
4. Verify the rebuilt model before switching readers to it. For a model that
   needs canonical order, use stream reads instead of the global reader.

With `Full`, the store flushes `index/ingestion.log` and `index/` before
serving new positions. If it cannot persist this order after a commit, the
append still succeeds. Stream reads and writes continue, but global reads
return `StoreFailure` with `Operation::ReadEvents` rather than let a
projector save an unstable position. Check the I/O error logged at commit,
repair storage and refresh or reopen. Either keeps complete assignments, repairs an
unterminated final record and assigns positions to missing events. A
malformed complete record, repeated event ID or sequence that does not
count up from one fails `open` with `Corrupted`. Restore a
matching log or set the damaged log aside while closed and follow the
recovery procedure above.

If `Corrupted` names `events/` and a duplicate transaction or event ID, the
problem is in the history, not the index. Compare the files with git or a
backup and restore the intended transactions before reopening. Do not
renumber IDs or delete the index to try to resolve conflicting histories.

## Replica identity and copied directories

An ordinary append carries the writing clone's replica identity, a UUID.
A resolution uses a synthetic identity, not the clone's.
`StoreStatus::replica_conflicts()` reports adjacent transactions in a
replica's canonical history where the second does not descend from the
first. Each `ReplicaConflict` gives you `replica_id()` and the transaction
IDs `first()` and `second()` to look up in git.

This is a warning, not proof of a copied identity. One clone can write on
`main` and a feature branch under the same ID. Merging those branches can
produce a warning even for writes to unrelated streams. It does not block
`status`, `detect_forks` or `reconcile`, or count against `is_clean()`.
A real stream fork is still reported. Settling it does not erase the
historical warning.

If the branches do not explain the pair, check whether someone copied
`.eventcore/` or configured the same `with_replica_id` on two writers.
Give independent writers distinct identities for future writes. Do not
edit or delete transaction files to remove a warning.

With `.eventcore/` ignored and untracked, a `git clone` gets its own
identity on first open by default. Copying a directory with `cp -r` does copy it. To
catch that, the store binds the identifier to a fingerprint and generates a
new identifier when the fingerprint no longer matches. The fingerprint is
made of the machine's ID (`/etc/machine-id` or `/var/lib/dbus/machine-id`,
else the `HOSTNAME` environment variable, else a constant), the absolute
path of the root, and on Unix the inode of a `.git` directory directly
inside the root. A directory copied to a different path is therefore
detected. On macOS and Windows, and in containers without a machine-id file,
the path is in practice all that distinguishes two directories, so a
restored disk image or a volume mounted at the same path keeps the identity.
In such environments set the identifier yourself with
`FsConfig::with_replica_id`, and give each writer a different one.

## Upgrading an existing store

Files written before the `resolves` marker, including those from 3.1.0,
remain readable. On open, the store ignores old `stream_bases` entries for
streams the transaction only read. It does not rewrite files or infer a
settlement from parent links: an ordinary command could have joined those
same histories. A fork that used to look settled may therefore reappear.

Update exhaustive matches on `FsEventStoreError` for `BranchDecode`. If you
previously treated an event type mismatch as `Corrupted`, handle it by
[fixing the resolver's event type](#settle-forks-with-a-resolver) instead.
Check any tooling that assumes every transaction or event ID is UUIDv7.
Coordinate the upgrade before letting multiple clones resolve independently:
new deterministic IDs do not deduplicate earlier settlements.

1. Before running any automatic resolver, open the complete history and
   inspect `status()`. Fix missing or damaged files first. If you used to
   catch `ReplicaIdentityConflict`, check `replica_conflicts()` instead,
   even when `is_clean()` is true.
2. For each fork, compare the stream, base and competing transaction IDs
   with the earlier decision. Read the full merged stream: a compensating
   event such as `LoanDisputed` may be in the shared history and absent
   from both branch views.
3. If the earlier settlement covers this exact fork, return
   `ResolutionOutcome::Resolve(Vec::new())` from `reconcile` to confirm it
   without emitting the compensation again. Resolve genuinely new disputes
   normally and leave uncertain cases `Unresolvable`. Never delete events
   or edit old headers to mark a decision.
4. Recheck `status()` and share the new transaction files with the other
   clones. Once they refresh or reopen with the marker, they see the same decision.

## Limits

Opening and refreshing both read every file in `events/` into memory.
Scan time and memory grow with the total number of events, and
the repository grows by a file per transaction. For reads and appends the
store suits histories in the thousands or tens of thousands of commands.

`read_stream` and `read_stream_after` do not make a second copy of that
history. Each read stops at the end of the stream as it stood when the read
opened, excluding later appends. Readers opened before a refresh keep the
previous index in memory until dropped. The store decodes one event at a
time as you poll, outside the index lock.

The store indexes forks, missing parents and replica warnings on each scan and
updates the index on local writes. Repeated `status()` and `detect_forks()`
calls and a `reconcile` with no forks no longer compare every pair of a
replica's transactions. For each actual fork, `reconcile` still walks the
history and reads the branch files. It holds all the decoded fork contexts
in memory before the first callback.

`open` processes the transaction history one depth at a time. A long chain
no longer requires a larger thread stack. `store.status()?.dangling()`
lists missing parents. A cycle has no valid order, so `open` returns
`FsEventStoreError::Corrupted` instead of serving a partial history.
Restore the affected transaction files from a known-good copy.

A directory has one writer at a time, and every append takes a single lock,
so the store offers no write concurrency.

[store]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html
[config]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FsConfig.html
[status]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.status
[reconcile]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.reconcile
[generation]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.topology_generation
