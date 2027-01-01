# ADR-0054: Bind file-store command snapshots to ordered stream prefixes

## Status

Accepted

## Context

A snapshot caches a fold, not a set of events. A merge or branch switch can
change which events occupy the first N positions in canonical order
(ADR-0039). Reading after version N then skips the new events and may apply
old ones twice. Even a successful version check on append cannot detect it.
Checking only the event at N would miss a change earlier in the prefix that
leaves that event in place. Replica-local ingestion positions (ADR-0043)
are not the order used by commands.

## Decision

For each stream, index a running SHA-256 fingerprint alongside each event.
The first input is its immutable event UUID as 16 bytes. Each subsequent
input is the previous 32-byte fingerprint followed by the next UUID. Use
32 zero bytes for the empty prefix. Build these values while indexing events
in canonical order, both at open and on local writes including resolutions.

Wrap the portable snapshot in a local JSON record with `snapshot` and
`prefixes`, a map from stream ID to the fingerprint at the covered version.
A missing version or any difference in the map invalidates the entire fold,
including its replay checkpoints. Treat legacy and undecodable records as
cache misses too. Keep actual I/O errors distinct. Under the append lock,
apply the monotonic replacement rule only to still-valid snapshots. Record
the new prefixes from the same open index; do not accept a future version.

## Consequences

No transaction files, shared snapshot types or projection cursors change.
A hit needs one indexed lookup per covered stream rather than a scan of all
prior events. The cost is 32 bytes of fingerprint data per indexed event and
one digest per event at open or append. This assumes immutable, unique event
IDs; it is not an integrity check for hand-edited events or snapshot state.

Stop the store before changing histories. On upgrade, old snapshots cost a
full replay. Before downgrading, remove the local cache while closed: the old
reader cannot interpret the wrapper. Neither direction rewrites history.
