# ADR-0053: Explicit file-store fork decisions

## Status

Accepted

## Context

A transaction names the history its writer saw, not the business decisions
it made. Treating any common descendant as a resolution hid disputes after
an unrelated append. Using only the competing transactions as a resolution's
parents instead lost the writer's own subsequent history. A branch switch
can also leave two unrelated transactions stamped with one replica ID,
without any identity having been copied.

## Decision

- Check every registered stream at append, but record `stream_bases` for
  written streams only. On open, discard read-only registrations from the
  in-memory view of older headers by checking the event envelopes.
- Missing parents or rejected files leave the surviving history readable
  for diagnosis (ADR-0046), but block appends and reconciliation until
  restoration and refresh or reopen. Otherwise the head count could reuse a surviving
  writer's historical base and invalidate the cached report.
- A fork groups transactions that wrote the same stream from the same base.
  Present one branch per competing transaction, in transaction ID order.
  Walk the graph in canonical order, carrying branch membership through
  unrelated writes. Include later writes to the stream reachable from just
  that branch. Once histories join, shared events belong to neither side.
- A resolution, like any local transaction, names **all current tips** as
  parents. A separate optional `resolves` header field names the `fork`
  (stream, base and sorted competing IDs) and `branches` (the ordered
  transaction IDs contributing to each branch view). Only an exact match
  settles the fork. A previously unseen branch extension changes that match;
  unrelated work or shared subsequent writes do not. Even an empty resolution
  writes this marker, without changing any stream version.
- A resolver returns events directly, without command validation. An
  application needing command checks can run commands first, inspect the
  result, and then acknowledge the reviewed fork with an empty resolution.
  A multi-stream transaction stays atomic, but the application decides each
  stream's dispute separately. Preflight every fork before invoking any
  resolver. Return declined forks and reasons to the caller only (ADR-0042).
- On the same complete history, recording the same serialized decisions in
  the same order produces identical files. Unlike ordinary appends, these
  transactions use a synthetic replica identity and timestamp. Different
  histories or serialized results can still duplicate compensation or fork.
- Check adjacent transactions for each replica in canonical order. If each
  descends from the previous one, transitivity establishes a chain. Report
  breaks as `StoreStatus::replica_conflicts()`; a warning is not proof of a
  copied identity, does not block reconciliation and does not affect
  `is_clean()`. Check provisioning when branch history cannot explain it.

## Decision identity (amendment)

For each decision, hash the compact JSON tuple of format version, ordered
parent IDs, the lexicographically greatest parent `created_at` string, the
`resolves` marker, sorted written-stream bases and ordered events (stream,
routing name, raw single-line JSON) with SHA-256. Derive each UUIDv8 from
the first 16 bytes of SHA-256 over `eventcore-fs/decision/v1/`, the role
(`transaction`, `replica` or `event`), the binary digest and a big-endian
u64 ordinal (zero except for the zero-based event index), setting the UUID
version and variant bits. Reuse the selected parent timestamp verbatim.
Neither the timestamp nor the replica identifies the operator. Ordinary
appends retain UUIDv7 and the local replica ID.

This applies even to empty decisions. The encoding, including JSON key order,
is part of the contract. Coordinate resolver and writer upgrades and share
commands once; this does not deduplicate earlier files or ordinary appends.

## Consequences

Opening builds a merge index. A linear writer takes one parent step per
adjacent pair. A complex graph can require longer ancestry walks and
checking past decisions requires reconstructing the corresponding branch
views. The marker grows with the reviewed writes, not their payloads.
Ordinary appends extend the index without comparing transaction pairs;
status and detection copy cached findings. Reconciliation still walks the
graph for each open fork. Topology generation counts multi-parent nodes,
not decisions: a resolution can have just one parent after an earlier join.

The field is optional in format v2. No old files are rewritten. Older writers
can't record decisions and older readers can't interpret them; upgrade all
participants before reconciling. Inspect previously compensated forks and
confirm them without re-emitting events. Stores formerly blocked by
`ReplicaIdentityConflict` need only reopen and inspect the warnings, not
remove transactions. See the [upgrade procedure](../guide/src/how-to/file-store.md#upgrading-an-existing-store).

## Supersession

This amends the transaction format in ADR-0038, fork evidence in ADR-0041,
the unit, inputs and recording of decisions in ADR-0042, and the blocking
collision policy in ADR-0044. The atomic file boundary, canonical ordering,
local replica fingerprint and off-trait merge API remain in place.
