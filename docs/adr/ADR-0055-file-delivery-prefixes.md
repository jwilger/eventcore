# ADR-0055: Bind file projection positions to visible ingestion history

## Status

Accepted. Clarifies ADR-0038, ADR-0039, ADR-0043, ADR-0045 and ADR-0046.

## Context

The event files determine canonical stream order. They cannot tell us which
files this working copy saw first. Losing `index/ingestion.log` can therefore
put a different event at a saved position. Even with the log intact, a
checkout can hide an event, let the projector advance, then restore the event
behind its checkpoint. Neither an epoch for the log nor the identity of the
last event alone detects both cases.

## Decision

Keep recording a unique sequence per event, starting at one. Reject gaps,
repeated assignments and duplicate transaction or event IDs before serving
reads or persisting new assignments. An absent event keeps its assignment in
the log but does not participate in the visible history.

Use the existing opaque UUID-sized `StreamPosition`. Encode the sequence in
the first eight bytes, big-endian. The remaining eight bytes are the start
of SHA-256 over the concatenated 16-byte event IDs in visible ingestion order
through this event. Set the high bit of that field to distinguish these
positions from old positions with an all-zero suffix. Extend the same running
digest at open and on append. This is not the canonical per-stream fingerprint
used for command snapshots (ADR-0054).

The checkpoint store need not have the history open. Instead both global
read methods look up the complete position in the current index before
filtering or paging. A missing or mismatched position fails the read and logs
recovery instructions. Never reset automatically: the store cannot reset the
application's read model or undo external effects.

## Consequences

A previously unseen event still sorts after all earlier deliveries. A rebuilt
index with an identical prefix and sequence can resume. A changed prefix may
force a rebuild even if only events outside the filter changed. The check
assumes immutable IDs and a stable selection. The 63-bit fingerprint detects
accidental history changes, not malicious edits, and is not a proof of identity.

The log and transaction formats are unchanged. Positions from 3.1.0 are not
verifiable. On upgrade, or after a rejected resume, replay into an empty model
with fresh progress. A matching checkpoint cannot verify effects applied
beyond it: rebuild after a history change if the model might be ahead of the
checkpoint. Suppress external effects on replay or deduplicate them with
stable identifiers independent of positions. Do not share checkpoints with
older readers or other working copies. Back up the log with local projection
state, not in git.
