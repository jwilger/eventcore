# ADR-014: Queue-Based Stream Discovery Execution

## Status

accepted

## Supersedes

- ADR-009: Stream Resolver Design for Dynamic Discovery

## Context

ADR-009 introduced the StreamResolver trait so commands could request additional streams at runtime. That decision modeled discovery as a multi-pass protocol: the executor read all statically declared streams, invoked the resolver, and—if new streams were returned—restarted the read phase. While correct, the explicit re-execution phase complicated the executor’s control flow and encouraged redundant reads of streams that had already been loaded (especially painful for long histories).

As we implemented FR-1.3 (Dynamic Stream Discovery) in the executor, two additional forces surfaced:

1. **Unnecessary Re-Reads**: Restarting the read phase caused the executor to re-read static streams even when only previously unseen streams were discovered.
2. **State Drift**: Tracking partial state between passes added branching complexity to `execute()`, making it harder to reason about optimistic concurrency boundaries.
3. **Queue Semantics Already Present**: ADR-008’s retry policy already walks a set of streams and expected versions. Modeling discovery as a queue/visited set aligns with that mental model.
4. **Deterministic Ordering**: A FIFO queue provides a deterministic traversal order for diagnostics and testing.

To address these forces we are adopting a single-pass queue protocol that still honors ADR-009’s goals but avoids the re-execution overhead.

## Decision

1. **StreamResolver<State> Trait (Unchanged API Surface)**

   Commands continue to opt into dynamic discovery by implementing:

   ```rust
   pub trait StreamResolver<State> {
       fn discover_related_streams(&self, state: &State) -> Vec<StreamId>;
   }
   ```

   - The trait remains optional; most commands rely solely on static `#[stream]` declarations.
   - Resolvers SHOULD avoid duplicates, but the executor deduplicates defensively.

2. **CommandLogic::stream_resolver() Hook**

   `CommandLogic` now exposes an overridable `fn stream_resolver(&self) -> Option<&dyn StreamResolver<Self::State>>` so commands can return `Some(self)` (or a helper) without relying on downcasting. Commands that do nothing return `None`.

3. **Queue-Based Executor Flow**

   `execute()` maintains a `StreamQueue` per attempt. A `VecDeque<StreamId>` holds pending IDs in FIFO order. A `HashSet<StreamId>` tracks every scheduled ID, including those already read. Declarations and discoveries use the same insertion rule: ignore duplicates and reject the first distinct ID over `RetryPolicy::max_streams` (default 1,024).

   Pseudocode:

   ```rust
   let mut streams = StreamQueue::new(&command.stream_declarations(), policy.max_streams)?;
   while let Some(id) = streams.pending.pop_front() {
       let reader = store.read_stream(id.clone()).await?;
       let count = fold_events_into_state(&mut state, reader).await?;
       expected_versions.insert(id, StreamVersion::new(count));
       streams.discover(&command, &state)?;
   }
   ```

   Every stream—static or discovered—is read exactly once per attempt. Newly discovered streams join the queue immediately, so “multi-pass” discovery naturally occurs as additional IDs arrive.

4. **Atomicity and Optimistic Concurrency**

   The executor captures the current version of every visited stream and includes those versions in the write barrier. Discovered streams therefore participate fully in ADR-001 (atomicity) and ADR-007 (optimistic concurrency) guarantees without extra bookkeeping.

5. **Error Handling and Retries**
   - Discovery remains deterministic and pure: `discover_related_streams` inspects state, returns IDs, and never mutates infrastructure.
   - Discovery errors are permanent (no retry) per ADR-004; version conflicts trigger the retry policy from ADR-008, which reruns the entire queue against fresh state.

## Rationale

- **Type-First**: StreamResolver stays generic over `State`, so commands operate on rich domain types rather than infrastructure primitives.
- **Readability**: A single queue loop is easier to reason about than explicitly rewinding to “Phase 2” multiple times.
- **Performance**: Avoiding redundant reads dramatically reduces I/O for large streams while still providing complete history for newly discovered streams.
- **Determinism**: FIFO ordering with a scheduled set gives predictable read order (see `eventcore/tests/dynamic_stream_discovery_test.rs`).
- **Retry Safety**: Because retries reconstruct the queue from scratch, discovery uses the latest state and avoids stale stream sets.

## Consequences

### Positive

- Each stream is read at most once per execution attempt, minimizing storage load.
- State reconstruction is monotonic: every iteration folds more events into the same `state` value.
- Discovery logic lives entirely inside domain commands; infrastructure remains agnostic of business-specific IDs.
- Integration tests can assert per-stream read counts and optimistic-concurrency behavior without mocks.
- Documentation can describe a single-pass workflow instead of multi-phase re-execution.

### Negative

- The queue and scheduled set retain IDs until the attempt ends.
- A command that needs more than the configured budget fails with `CommandError::ValidationError` naming the limit and first excess ID. This also applies to snapshot reconstruction. A stale cache alone cannot fail the command: if the cache exceeds the limit, replay from events before deciding.
- Resolvers must still return promptly. The queue cannot limit work inside a resolver.

## Supersession Notes

- ADR-009 still documents the motivations for introducing StreamResolver and the guarantees it must uphold.
- ADR-014 replaces the executor orchestration portion of ADR-009 with the bounded queue design outlined above.
- Future changes to discovery should build on this ADR unless they fundamentally alter the queue semantics, in which case a subsequent ADR must supersede ADR-014 explicitly.
