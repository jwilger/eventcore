---
name: projection-system
summary: Poll-based projection runner with checkpoint resumption, leader election, and configurable retry.
---

## Experimental modeled projections

`checked_projection` adapts a pure `ModelProjection` and a `ProjectionSink`
to the existing `Projector` trait. Projection effects are applied or explicitly
ignored with a reason. `InMemoryProjectionSink` is the typed executable sink
used by the alpha example; custom persistence sinks remain application-owned.

# Projection System

Builds read models by consuming the global event stream. Projections are poll-based, checkpoint-resumable, and coordinated via single-leader election to prevent duplicate processing.

## Overview

The projection system implements the "Q" side of CQRS. Projectors consume events from the global stream, apply them to read models, and checkpoint their progress. A coordinator grants one leader per projector name within its lock scope. Session loss can overlap an in-flight callback with a successor; external effects must tolerate replay.

## Architecture

### Projection Flow

```
run_projection(projector, &backend, config)
  │
  ├── try_acquire(projector.name()) → leadership guard
  ├── load checkpoint → Option<StreamPosition> (skip load on explicit replay)
  │
  └── Poll loop:
      ├── read_event_results(filter, page_after_checkpoint)
      ├── For each selected row in order:
      │   ├── Decode error: on_decode_error → stop or explicitly skip and save
      │   ├── projector.apply(event, position, context)
      │   ├── On success: save checkpoint
      │   ├── On error: projector.on_error(FailureContext)
      │   │   ├── Fatal → stop, return error
      │   │   ├── Skip → log, save checkpoint, continue
      │   │   └── Retry → backoff, retry event
      │   └── Failed save: retry only the save; stop on exhaustion
      ├── If Batch mode: repeat immediately until an empty page
      └── If Continuous mode: immediately read again after a full page;
          otherwise wait poll_interval (short page) or empty_poll_backoff (empty page)
```

### Key Traits

**Projector** — Event consumer:

- `apply(event, position, context)` — Process single event
- `name()` — Unique identifier for checkpointing and coordination
- `on_error(FailureContext)` — Decide failure strategy (Fatal/Skip/Retry)
- `on_decode_error(&EventDecodeError)` — Stop by default or explicitly skip a selected row

**CheckpointStore** — Progress tracking:

- `load(name)` → `Option<StreamPosition>`
- `save(name, position)` — Persist after successful processing

**ProjectorCoordinator** — Leader election:

- `try_acquire(subscription_name)` → Guard or error
- Non-blocking (ADR-028): `is_contention` distinguishes `LeadershipBusy` from `CoordinationFailed`. Only contention is normal for a standby.
- `check_leadership` after each read, checkpoint operation or sleep; stop with `LeadershipLost` on failure. PostgreSQL checks and `save_checkpoint_on_session` use the session that owns the lock. Only `None` from this hook selects ordinary checkpoint storage, never a failed session write.
- `release(guard).await` before returning success or error; a release failure warns without replacing the result. Guard drop is the cancellation fallback and can take time to reach a remote server.

### Subscription Filtering (EventFilter)

`EventReader::read_events(filter, page)` selects which events a projection sees.
`EventFilter` narrows the global stream by stream identity and event type:

- `EventFilter::all()` — all streams, matching the current and previous names of the event type being read
- `EventFilter::prefix(StreamPrefix)` — literal "starts with" match on the stream id
- `EventFilter::pattern(StreamPattern)` — `glob` crate match on the whole stream id
  (`*`, `?`, `[...]`, `[!...]`, recursive `**`; `*` matches across `/`) — see ADR-0047
- `.with_event_type(name)` — override the default names with exactly one stored name

Stream identity is selected by **either** a prefix **or** a glob pattern (mutually
exclusive). `StreamPrefix` rejects glob metacharacters and `StreamPattern` requires
valid glob syntax, so the literal-vs-pattern boundary is enforced at construction
(parse-don't-validate, ADR-017 / ADR-0047).

All three predicates are pushed down to the backend and applied **before** the
pagination `LIMIT`, so non-matching events never consume batch slots and matches are
never skipped across page boundaries. Backends push down as follows: PostgreSQL uses
`starts_with`/`~` (glob translated to an anchored, injection-safe POSIX regex), SQLite uses
`instr(stream_id, ?) = 1`/a connection-local Rust glob function, and the in-memory and file stores filter in-process via
`StreamPattern::matches`. See `store-backends.md` for backend detail.

### Configuration

**ProjectionConfig** (public builder):

- `continuous()` — Switch to continuous polling mode (default: batch)
- `from_beginning()` — Replay into an empty model under normal leadership, bypassing the saved position but not deleting it. Each guarded save replaces the prior position. Repeat on every restart with a fresh model and durable checkpoints.
- `poll_interval(Duration)` — Delay after a nonempty page of fewer than 1,000 events (100 ms)
- `empty_poll_backoff(Duration)` — Wait after an empty page instead of the poll interval (1 second)
- `poll_failure_backoff(Duration)` — Delay before retrying a read or save
- `max_consecutive_poll_failures(MaxConsecutiveFailures)` — Retry limit per page read or checkpoint save
- `event_retry_max_attempts(MaxRetryAttempts)` — Per-event retry limit
- `event_retry_delay(Duration)` — Initial backoff delay
- `event_retry_backoff_multiplier(BackoffMultiplier)` — Exponential growth factor (≥ 1.0)
- `event_retry_max_delay(Duration)` — Backoff cap

Internal types (`PollConfig`, `EventRetryConfig`, `PollMode`) are not exposed;
`ProjectionConfig` translates builder settings into these internal types.

### Failure Strategy

| Strategy | Behavior                                                     |
| -------- | ------------------------------------------------------------ |
| `Fatal`  | Stop projection, return error                                |
| `Skip`   | Log poisoned event, checkpoint past it, continue             |
| `Retry`  | Exponential backoff, retry up to max attempts, then escalate |

## Files

| File                                | Description                                                          |
| ----------------------------------- | -------------------------------------------------------------------- |
| `eventcore/src/projection.rs`       | ProjectionConfig, run_projection(), internal runner                  |
| `eventcore-types/src/projection.rs` | Projector, EventReader, CheckpointStore, ProjectorCoordinator traits |

## Public API (ADR-0037)

`run_projection()` is the single entry point for all projection modes:

```rust
use std::time::Duration;
use eventcore::{ProjectionConfig, run_projection};
// MaxRetryAttempts is not re-exported from the eventcore facade; import it
// from eventcore-types (add eventcore-types as a dependency).
use eventcore_types::MaxRetryAttempts;

// Batch mode with defaults
run_projection(my_projector, &backend, ProjectionConfig::default()).await?;

// Continuous mode with custom config
let config = ProjectionConfig::default()
    .continuous()
    .poll_interval(Duration::from_millis(200))
    .event_retry_max_attempts(MaxRetryAttempts::new(5));

run_projection(my_projector, &backend, config).await?;
```

`ProjectionConfig` exposes all poll and retry knobs via builder methods.
Handles leadership acquisition automatically. Both batch and continuous
modes are supported.

**Internal implementation**: `run_as_leader` dispatches `ProjectionPipeline`
effects with the acquired guard. `PollConfig`, `PollMode` and
`EventRetryConfig` are internal types.

## Related Systems

- [event-sourcing](event-sourcing.md) — Event stream being consumed
- [store-backends](store-backends.md) — Backend implementations of EventReader, CheckpointStore, ProjectorCoordinator
- [testing-infrastructure](testing-infrastructure.md) — EventCollector projector for testing
- ADR-019: Projector trait
- ADR-021: Poll-based projector design
- ADR-024: Projector configuration
- ADR-028: Non-blocking advisory lock acquisition
- ADR-029: Projection runner API simplification
- ADR-030: Layered API surface for application vs. backend developers
- ADR-0036: Continuous polling via ProjectionRunner (superseded by ADR-0037)
- ADR-0037: ProjectionConfig via free function
- ADR-017: Reserved characters for StreamId and StreamPrefix
- ADR-0047: Glob pattern matching for subscriptions
