# Store events in files and merge with git

The file store keeps an application's events as files in a directory that you
commit to git, and it can bring together the histories of two clones that
both recorded events while apart. This guide covers both, and the defects in
3.1.0 that decide how you may merge. You need commands that already run on
another store and a working knowledge of `git merge`. The parts on merging
assume [Streams and consistency boundaries](../concepts/streams.md) and
[Concurrency and retries](../concepts/concurrency.md), because merging is
what happens when the version check those chapters describe could not run.

In this guide a *clone* is one git clone of the directory. Within one clone
the store is an ordinary single-writer event store; merging starts when two
clones have both been written to.

## Add the crate

`eventcore` does not re-export the file store. Depend on it directly, and on
`eventcore-types` if you run projections, for the traits you implement on a
[wrapper](#run-a-projection).

```toml
[dependencies]
eventcore = "3.1"
eventcore-fs = "3.1"
eventcore-types = "3.1"
```

## Open a store

[`FileEventStore::open`][store] takes the root directory, creates it and its
subdirectories if necessary, and reads every transaction file into an
in-memory index. There is no migration step.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:open}}
```

The store implements `Clone`, and every handle made that way shares one
index. Opening takes an exclusive operating-system lock on the root, held
until the last handle is dropped. A second `open` on the same root, from the
same process or another, fails at once with
`FsEventStoreError::StoreLocked`, so a long-running service and a
command-line tool cannot use one directory at the same moment.

`open_with_config` takes an [`FsConfig`][config].

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:open_with_config}}
```

`with_fsync` chooses between `FsyncPolicy::Full`, the default, and
`FsyncPolicy::None`. Under `Full`, an append returns only after the
transaction file has been flushed to disk. The flush of the `events/`
directory that follows is attempted and its failure is ignored, a known
defect ([#122](https://github.com/jwilger/eventcore/issues/122)). `None` skips the flush, which
makes test suites much faster and leaves recent commands exposed to a power
failure.

`with_replica_id` sets the identifier this clone stamps on its transactions.
[Replica identity](#replica-identity-and-copied-directories) says when you
need it.

## What is on disk

A root in full use, with projections running, looks like this.

```text
library/
├── .gitattributes        written once if absent
├── .gitignore            written once if absent
├── events/               one file per committed command: commit this
│   ├── 0197…a1.jsonl
│   └── 0197…b7.jsonl
├── .eventcore/           replica identity and command-state snapshots
├── checkpoints/          projector positions
├── index/                local ingestion order
├── locks/                projector leadership locks
├── tmp/                  files being written
└── .lock                 the store lock
```

Each append that carries events produces exactly one file in `events/`,
named after a fresh UUIDv7, however many streams it writes to, and the file
appears by a rename, so a multi-stream write is whole or absent. An append
[without events](../concepts/command-execution.md#commands-that-emit-nothing)
checks every expected version against this clone's history but creates no
transaction file.

The file is JSON Lines. Its first line is a header that names the clone that
wrote it by its replica identity, the transactions that were the newest
that clone knew at the time (its *parents*), and the version at which the
command expected each stream in its consistency boundary. Each following
line is one event. The store computes every stream's order and versions from
the graph of parents when it opens.

A transaction file is never modified after the rename. The header carries a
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

Each command is a new file and no file ever changes, so git merges two
branches that both added events without conflict.

## Merge two clones

### What a fork is

On every other backend the version check keeps two `LendCopy` commands for
`copy-7` from both committing. Two clones of a file store cannot check
against each other. Suppose the main desk and the bookmobile each have a
clone, and both read `copy-7` at version 1, on the shelf. The main desk lends
it to Ada and the bookmobile lends it to Grace. After `git merge`, `events/`
contains both transactions, and each records that it expected `copy-7` at
version 1. The store calls this a *fork*: two or more transactions that
expected the same stream at the same version and that no later transaction
descends from together.

The store does not treat a fork as an error. Both transactions stay in the
stream, and reading `copy-7` after the merge returns both `CopyLent` events,
in an order every clone computes identically. What the store cannot know is
what your domain wants to happen when a copy has been lent twice.

A fork is recorded for every stream in a command's consistency boundary,
including streams it only read, so a stream can be reported as forked
although neither side added an event to it. This over-reporting is a known
defect, and it can appear inside a single clone
([#81](https://github.com/jwilger/eventcore/issues/81)). Whatever settles
your forks has to expect forks that need nothing.

### Three rules before you merge

Each of these guards against a defect in 3.1.0.

**Record events on one git branch per clone.** The replica identity belongs
to the directory and does not change with the branch. If one clone records a
command on a feature branch, switches to `main`, records another there and
merges the branches, the store finds two unordered transactions with one
replica identity and takes them for a
[duplicated identity](#replica-identity-and-copied-directories), a known
defect ([#103](https://github.com/jwilger/eventcore/issues/103)). From then
on `status`, `detect_forks` and `reconcile` fail, and nothing repairs the
store. Commands keep running, but divergence can no longer be detected. Use
a separate clone, or a `git worktree`, for each branch that records events.

**Merge while no store is open on the directory.** The store reads `events/`
once, when it opens. Files that a `git pull` or `git merge` adds afterwards
are invisible to it: it reports no forks and goes on accepting commands
against the history it loaded
([#80](https://github.com/jwilger/eventcore/issues/80)). In a long-running
process, drop the store and open it again when the working tree changes.

**Delete `.eventcore/snapshots/` after every merge.** A
[command-state snapshot](../concepts/snapshots.md) taken before a merge
stays in use after it, even when the merge put other events earlier in the
stream, so a command that uses snapshots can decide on state that matches no
prefix of its stream
([#61](https://github.com/jwilger/eventcore/issues/61)). Snapshots are local
to a clone and are rebuilt as commands run.

### Detect forks

Open the store after the merge and ask for its status.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:detect}}
```

On the value [`status`][status] returns, `forks()` lists the forked streams,
each with the version both sides started from and the competing
transactions. `dangling()` lists transactions whose parents are missing from
`events/`, which happens when a merge brought in only part of the other
side's files. `integrity_failures()` lists files whose events no longer match
their hash. `is_clean()` is true when all three are empty.

> **Warning:** Record the forked streams before you run any command. An
> ordinary append names every current tip of the graph as its parents, so
> the first command after a merge joins all the competing transactions, and
> `status()` reports the store as clean from then on although nothing was
> settled, a known defect
> ([#45](https://github.com/jwilger/eventcore/issues/45)). The contradictory
> events are still in their streams.

### Settle forks with commands

The way to settle forks that works in 3.1.0 is to list the forked streams
and then run ordinary commands that record your policy. A merged stream
already contains both sides' events, so a command reads everything it needs.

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

A real application needs such a policy for every kind of stream that can
fork. Because these are ordinary commands, your business rules apply to
them, and the files they write are committed and pushed like any others.

### The fork resolver, and when it is safe

[`reconcile`][reconcile] is the API the store provides for settling forks.
It calls a function of yours, the *fork resolver* (no relation to
`StreamResolver`), once for each fork, with the stream, the version the two
sides started from, and the events each competing transaction wrote to that
stream. The fork resolver returns the events that settle the fork or a
statement that it cannot. For every fork it resolves, the store writes one
more transaction file whose parents are the competing transactions and whose
content is the resolution events.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:reconcile}}
```

> **Warning:** In 3.1.0 `reconcile` can leave the store permanently unable
> to report forks, a known defect
> ([#102](https://github.com/jwilger/eventcore/issues/102)). A resolution is
> stamped with this clone's replica identity and descends only from the
> fork's own transactions. Anything else this clone has written that those
> transactions do not descend from is then an unordered transaction with the
> same identifier, and the store reports `ReplicaIdentityConflict` from then
> on, as in the two-branch case above, although `reconcile` returned `Ok`.
> This happens when `reconcile` resolves more than one fork, in one call or
> in several, and when this clone recorded any command after its side of the
> fork. Call `reconcile` only when the store reports exactly one fork and
> this clone's most recent command is one of that fork's transactions.
> Otherwise settle with commands.

The example above meets that condition. If you do use a fork resolver, these
also apply:

- The fork resolver is given, for each side, only the events of the one
  competing transaction, not those the same clone appended to the stream
  afterwards
  ([#45](https://github.com/jwilger/eventcore/issues/45)).
- An event that does not deserialize into the type parameter stops
  `reconcile` with `FsEventStoreError::Corrupted`, with earlier forks of the
  same call already resolved
  ([#84](https://github.com/jwilger/eventcore/issues/84)).
- Resolution events are written without running a command, so no `handle`
  checks them against your business rules.
- `ResolutionOutcome::Resolve` with an empty list marks a fork as settled
  with nothing to add.
- `Unresolvable` leaves the fork in place and lists the stream in the
  report's `unresolved_streams()`. The reason you pass is discarded, so log
  it yourself ([#83](https://github.com/jwilger/eventcore/issues/83)).

Whichever way you settle, have one clone do it. If two clones each settle
the same fork before they synchronize, their resolutions are concurrent and
form a fork of their own on the next merge
([#82](https://github.com/jwilger/eventcore/issues/82)).

### A startup sequence that works

1. Close every store on the directory, then merge.
2. Delete `.eventcore/snapshots/`.
3. Open the store and call `status()`. Stop if it returns an error, or if
   `dangling()` or `integrity_failures()` is not empty: replica identities
   collided, the merge is incomplete, or a file was edited.
4. Collect the forked streams from `forks()`.
5. Settle them with commands.
6. Rebuild any read model that cannot take late arrivals, as described under
   [Projections after a merge](#projections-after-a-merge).
7. Accept commands, then commit the new files in `events/` and push.

### Ordering after a merge

A merge can insert the other side's events before events you already had, so
the version of a given event can change when a merge lands. Do not store a
stream version outside the store and expect it to identify the same event
later.

A projection receives events in the order in which this clone first saw
them. Events that arrive through a merge are delivered after everything the
clone already had, even if they sort earlier in their stream. A projector
therefore never misses a merged event, but once a merge has happened
delivery order is no longer stream order, and two clones deliver the same
events in different orders.

> **Warning:** A `StreamPosition` from the file store means something only
> in the clone that produced it, which is why `checkpoints/` is not
> committed. Do not send a position to another clone, and do not compare
> positions from two clones.

### Projections after a merge

A projector that resumes after a merge receives the other side's events and
your settling events, each once, after everything it had already applied.
That is enough for a projector whose result does not depend on the order in
which concurrent events reach it, as the catalog's does not: `LoanDisputed`
overrides whatever the two loans left behind. Any other read model has to be
rebuilt after a merge, and [`topology_generation`][generation] helps you
notice one.

```rust,ignore
{{#include ../../../../eventcore-examples/tests/guide_backends/file_store.rs:generation}}
```

The topology generation is the number of transactions that have more than
one parent. It rises when `reconcile` resolves a fork and when the first
ordinary append after a `git merge` joins the two sides. It does not rise at
the merge itself, although the merge has already reordered streams. So
rebuild such a read model as part of every merge, and use the generation to
catch a merge that went unnoticed: store the value next to the read model,
and rebuild when the value you find at startup differs. To rebuild, project under a new projector name, so that the
projection starts without a checkpoint; `run_projection` has no supported
way to reset one ([#74](https://github.com/jwilger/eventcore/issues/74);
[Rebuild a read model](projections-in-production.md#rebuild-a-read-model)
has the procedure).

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

A checkpoint is a small file in `checkpoints/`, replaced on each save and
not flushed to disk, so a power failure can set a projector back. Leadership
is an operating-system lock on a file in `locks/`, so it excludes other
processes on the same machine and is released if the holder dies.

Checkpoints are positions in the order `index/` records. If you delete
`index/`, delete `checkpoints/` as well and let projectors rebuild; a
checkpoint that outlives its index points at the wrong events
([#137](https://github.com/jwilger/eventcore/issues/137)). A crash can leave the last line of `index/ingestion.log`
cut short, after which `open` fails with `Corrupted` until the log is deleted
([#138](https://github.com/jwilger/eventcore/issues/138)). If an append
stores its transaction file and then cannot write that order, it returns
`StoreFailure` although the events are stored, a known defect
([#132](https://github.com/jwilger/eventcore/issues/132)).

## Replica identity and copied directories

Every clone that writes has a replica identity, a UUID kept in
`.eventcore/` and stamped into the header of each transaction it writes. The
store expects all transactions with one identifier to form a single chain.
Two that are unordered are taken as proof that an identity was duplicated,
and `detect_forks`, `status` and `reconcile` then fail with
`FsEventStoreError::ReplicaIdentityConflict`, naming the two transactions.
No tool repairs a store in that state.

A `git clone` does not copy `.eventcore/`, so every clone gets an identity
of its own on first open. Copying a directory with `cp -r` does copy it. To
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

## Limits

The index is built by reading every file in `events/` at open and lives in
memory, so startup time and memory grow with the total number of events, and
the repository grows by a file per command. `read_stream` also decodes a
whole stream before it returns the first event, a known defect
([#107](https://github.com/jwilger/eventcore/issues/107)). For reads and
appends the store suits histories in the thousands or tens of thousands of
commands.

The merge methods have a much lower ceiling in 3.1.0. `status`,
`detect_forks` and `reconcile` compare every pair of transactions that carry
one replica identity, and the time that takes grows far faster than the
history. In one measurement a clone that had written 500 transactions waited
1.5 seconds for `status()`, 15 seconds at 1,000 and 81 seconds at 2,000, a
known defect ([#140](https://github.com/jwilger/eventcore/issues/140)). Until it is fixed, plan for no
more than a few thousand commands from each clone in a store you merge.

`open` processes the transaction history one depth at a time. A long chain
no longer requires a larger thread stack. When `status` succeeds,
`store.status()?.dangling()` lists missing parents. A replica identity conflict
can prevent that check. A cycle has no valid order, so `open` returns
`FsEventStoreError::Corrupted` instead of serving a partial history.
Restore the affected transaction files from a known-good copy.

A directory has one writer at a time, and every append takes a single lock,
so the store offers no write concurrency.

[store]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html
[config]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FsConfig.html
[status]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.status
[reconcile]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.reconcile
[generation]: https://docs.rs/eventcore-fs/latest/eventcore_fs/struct.FileEventStore.html#method.topology_generation
