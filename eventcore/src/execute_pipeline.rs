use std::collections::HashMap;

use eventcore_types::{CommandError, CommandLogic, EventStoreError, StreamId, StreamVersion};

use crate::effects::{StoreEffect, StoreEffectResult};
use crate::{CommandStateSnapshotId, ExecutionResponse, RetryPolicy, StreamQueue};

/// A step yielded by the `ExecutePipeline` state machine.
pub(crate) enum PipelineStep {
    /// The pipeline needs an I/O effect dispatched before it can continue.
    Yield(StoreEffect),
    /// The pipeline consumed a `resume()` result and is ready for the next one
    /// without dispatching a new effect. Used while a stream is being drained:
    /// after each `StreamEvent` is folded, the shell pulls the next item.
    WaitForResult,
    /// The pipeline has completed with a final outcome.
    Done(PipelineOutcome),
}

impl std::fmt::Debug for PipelineStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Yield(effect) => f.debug_tuple("Yield").field(effect).finish(),
            Self::WaitForResult => f.write_str("WaitForResult"),
            Self::Done(outcome) => f.debug_tuple("Done").field(outcome).finish(),
        }
    }
}

/// The final outcome of the pipeline.
#[derive(Debug)]
pub(crate) enum PipelineOutcome {
    /// Command completed successfully.
    Success(ExecutionResponse),
    /// The last allowed append conflicted.
    Exhausted(Vec<StreamId>),
    /// Command failed with an error.
    Error(CommandError),
}

/// State machine for command execution.
///
/// This state machine encapsulates the entire execution pipeline:
/// 1. Stream resolution (BFS discovery)
/// 2. Reading each stream
/// 3. State reconstruction via `apply()`
/// 4. Business logic via `handle()`
/// 5. Building `StreamWrites`
/// 6. Appending events
/// 7. Retry on version conflict
///
/// It yields `StoreEffect` values and accepts `StoreEffectResult` values,
/// never performing I/O itself.
pub(crate) struct ExecutePipeline<C: CommandLogic> {
    pub(super) command: C,
    pub(super) span: tracing::Span,
    snapshot_id: Option<CommandStateSnapshotId>,
    policy: RetryPolicy,
    phase: Phase<C>,
    attempt: u32,
}

enum Phase<C: CommandLogic> {
    /// Initial phase: enqueue declared streams for reading.
    Init,
    /// The shell is reconstructing state from a snapshot or a full replay.
    AwaitingSnapshot,
    /// Reading streams one at a time for state reconstruction.
    ReadingStreams {
        streams: StreamQueue,
        stream_ids: Vec<StreamId>,
        expected_versions: HashMap<StreamId, StreamVersion>,
        state: C::State,
    },
    /// Folding events from the current stream as they arrive.
    ///
    /// The shell pushes one `StreamEvent` at a time; each is folded into
    /// `state` and `event_count` is incremented. The phase is re-entered after
    /// every event and only advances when the stream terminates. `event_count`
    /// becomes the stream's expected version.
    AwaitingStreamRead {
        current_stream: StreamId,
        streams: StreamQueue,
        stream_ids: Vec<StreamId>,
        expected_versions: HashMap<StreamId, StreamVersion>,
        state: C::State,
        event_count: usize,
    },
    /// All streams read; call handle() and build writes.
    Handling {
        stream_ids: Vec<StreamId>,
        expected_versions: HashMap<StreamId, StreamVersion>,
        state: C::State,
    },
    /// Waiting for append result.
    AwaitingAppend {
        stream_ids: Vec<StreamId>,
        refusal: Option<CommandError>,
    },
    /// Waiting for retry sleep to complete.
    AwaitingRetrySleep,
    /// Terminal state: the pipeline has produced its outcome.
    Done,
}

impl<C: CommandLogic> ExecutePipeline<C> {
    pub(crate) fn new(command: C, policy: RetryPolicy) -> Self {
        Self {
            span: tracing::info_span!(
                "execute",
                command_type = std::any::type_name::<C>(),
                declared_streams = tracing::field::Empty,
                attempts = tracing::field::Empty,
                outcome = tracing::field::Empty,
            ),
            snapshot_id: None,
            command,
            policy,
            phase: Phase::Init,
            attempt: 0,
        }
    }

    /// Advance the pipeline by one step.
    ///
    /// Call this in a loop. When it returns `PipelineStep::Yield(effect)`,
    /// dispatch the effect and call `resume_snapshot` for a reconstructed
    /// snapshot or `resume` for other effects. Pass the terminal outcome to
    /// `finish` to record the result before leaving the execution span.
    pub(crate) fn step(&mut self) -> PipelineStep {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Init => {
                if self.attempt == 0 {
                    self.snapshot_id = self.command.command_state_snapshot_id();
                }
                let declared_streams = self.command.stream_declarations();
                if self.attempt == 0 {
                    let _ = self
                        .span
                        .record("declared_streams", tracing::field::debug(&declared_streams));
                }
                let streams = match StreamQueue::new(&declared_streams, self.policy.max_streams) {
                    Ok(streams) => streams,
                    Err(error) => return PipelineStep::Done(PipelineOutcome::Error(error)),
                };

                if let Some(snapshot_id) = &self.snapshot_id {
                    self.phase = Phase::AwaitingSnapshot;
                    return PipelineStep::Yield(StoreEffect::ReconstructSnapshot {
                        streams,
                        snapshot_id: snapshot_id.clone(),
                    });
                }
                self.phase = Phase::ReadingStreams {
                    streams,
                    stream_ids: Vec::new(),
                    expected_versions: HashMap::new(),
                    state: C::State::default(),
                };
                self.step()
            }

            Phase::ReadingStreams {
                mut streams,
                stream_ids,
                expected_versions,
                state,
            } => {
                if let Some(stream_id) = streams.pending.pop_front() {
                    self.phase = Phase::AwaitingStreamRead {
                        current_stream: stream_id.clone(),
                        streams,
                        stream_ids,
                        expected_versions,
                        state,
                        event_count: 0,
                    };
                    return PipelineStep::Yield(StoreEffect::ReadStream { stream_id });
                }

                // All streams read — proceed to handling
                self.phase = Phase::Handling {
                    stream_ids,
                    expected_versions,
                    state,
                };
                self.step()
            }

            Phase::AwaitingSnapshot | Phase::AwaitingStreamRead { .. } => {
                panic!("step() called while awaiting a result — call resume() instead")
            }

            Phase::Handling {
                stream_ids,
                expected_versions,
                state,
            } => match crate::prepare_decision(self.command.handle(state), expected_versions) {
                Ok((writes, refusal)) => {
                    self.phase = Phase::AwaitingAppend {
                        stream_ids,
                        refusal,
                    };
                    PipelineStep::Yield(StoreEffect::AppendEvents { writes })
                }
                Err(error) => PipelineStep::Done(PipelineOutcome::Error(error)),
            },

            Phase::AwaitingAppend { .. } => {
                panic!("step() called while awaiting a result — call resume() instead")
            }

            Phase::AwaitingRetrySleep => {
                panic!("step() called while awaiting a result — call resume() instead")
            }

            Phase::Done => {
                panic!("step() called on a completed pipeline")
            }
        }
    }

    /// Snapshot replay and ordinary reads converge before the decision. Keep
    /// the read order separately: the expected-version map has no ordering.
    pub(super) fn resume_snapshot(
        &mut self,
        result: Result<crate::Reconstruction<C::State>, CommandError>,
    ) -> PipelineStep {
        assert!(matches!(self.phase, Phase::AwaitingSnapshot));
        match result {
            Ok(replay) => {
                self.phase = Phase::Handling {
                    stream_ids: replay.stream_ids,
                    expected_versions: replay.expected_versions,
                    state: replay.state,
                };
                self.step()
            }
            Err(error) => PipelineStep::Done(PipelineOutcome::Error(error)),
        }
    }

    pub(super) fn finish(
        &self,
        result: PipelineOutcome,
    ) -> Result<ExecutionResponse, CommandError> {
        let _ = self.span.record("attempts", u64::from(self.attempt) + 1);
        match result {
            PipelineOutcome::Success(response) => {
                let _ = self.span.record("outcome", "success");
                tracing::info!("command execution succeeded");
                Ok(response)
            }
            PipelineOutcome::Exhausted(streams) => {
                let _ = self.span.record("outcome", "exhausted");
                let max_retries = self.policy.max_retries.into_inner();
                tracing::error!(
                    max_retries,
                    ?streams,
                    "command failed after exhausting retries"
                );
                Err(CommandError::ConcurrencyError(max_retries))
            }
            PipelineOutcome::Error(error) => {
                let outcome = match &error {
                    CommandError::BusinessRuleViolation(_) => "refused",
                    CommandError::ValidationError(_) => "validation_error",
                    CommandError::EventStoreError(_) => "store_error",
                    CommandError::ConcurrencyError(_) => "concurrency_error",
                };
                let _ = self.span.record("outcome", outcome);
                Err(error)
            }
        }
    }

    /// Resume the pipeline after an effect has been dispatched.
    pub(crate) fn resume(&mut self, result: StoreEffectResult<C::Event>) -> PipelineStep {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::AwaitingStreamRead {
                current_stream,
                mut streams,
                mut stream_ids,
                mut expected_versions,
                mut state,
                mut event_count,
            } => {
                match result {
                    // Fold a single streamed event into state and wait for the
                    // next item. The whole stream is never buffered in the shell
                    // or the pipeline — only the in-progress `state` is kept.
                    StoreEffectResult::StreamEvent(event) => {
                        state = self.command.apply(state, &event);
                        event_count += 1;
                        self.phase = Phase::AwaitingStreamRead {
                            current_stream,
                            streams,
                            stream_ids,
                            expected_versions,
                            state,
                            event_count,
                        };
                        PipelineStep::WaitForResult
                    }

                    // Stream fully consumed: the number of folded events is the
                    // stream's expected version (the old `reader.len()`).
                    StoreEffectResult::StreamEnded => {
                        let expected_version = StreamVersion::new(event_count);
                        let _ = expected_versions.insert(current_stream.clone(), expected_version);
                        stream_ids.push(current_stream);

                        if let Err(error) = streams.discover(&self.command, &state) {
                            return PipelineStep::Done(PipelineOutcome::Error(error));
                        }

                        self.phase = Phase::ReadingStreams {
                            streams,
                            stream_ids,
                            expected_versions,
                            state,
                        };
                        self.step()
                    }

                    StoreEffectResult::StreamReadError(e) => {
                        PipelineStep::Done(PipelineOutcome::Error(CommandError::EventStoreError(e)))
                    }

                    _ => panic!("expected a stream read result"),
                }
            }

            Phase::AwaitingAppend {
                stream_ids,
                refusal,
            } => {
                let append_result = match result {
                    StoreEffectResult::EventsAppended(r) => r,
                    _ => panic!("expected EventsAppended result"),
                };

                match append_result {
                    Ok(_) => {
                        if let Some(error) = refusal {
                            return PipelineStep::Done(PipelineOutcome::Error(error));
                        }
                        PipelineStep::Done(PipelineOutcome::Success(
                            ExecutionResponse::after_retries(self.attempt),
                        ))
                    }
                    Err(EventStoreError::VersionConflict { .. }) => {
                        if self.attempt < self.policy.max_retries.into() {
                            let delay_ms = self.policy.retry_delay(self.attempt);
                            let attempt_number = self.attempt + 1;
                            let attempt_number_domain = eventcore_types::AttemptNumber::new(
                                std::num::NonZeroU32::new(attempt_number)
                                    .expect("attempt_number is always > 0"),
                            );

                            tracing::warn!(
                                attempt = attempt_number,
                                delay_ms = delay_ms.into_inner(),
                                streams = ?stream_ids.as_slice(),
                                "retrying command after concurrency conflict"
                            );

                            if let Some(hook) = &self.policy.metrics_hook {
                                let ctx = crate::RetryContext {
                                    streams: stream_ids,
                                    attempt: attempt_number_domain,
                                    delay_ms,
                                };
                                hook.on_retry_attempt(&ctx);
                            }

                            let duration = std::time::Duration::from_millis(delay_ms.into());
                            self.attempt += 1;
                            self.phase = Phase::AwaitingRetrySleep;
                            PipelineStep::Yield(StoreEffect::Sleep { duration })
                        } else {
                            PipelineStep::Done(PipelineOutcome::Exhausted(stream_ids))
                        }
                    }
                    Err(other) => PipelineStep::Done(PipelineOutcome::Error(
                        CommandError::EventStoreError(other),
                    )),
                }
            }

            Phase::AwaitingRetrySleep => {
                match result {
                    StoreEffectResult::Slept => {}
                    _ => panic!("expected Slept result"),
                }
                // Restart from Init for the next attempt
                self.phase = Phase::Init;
                self.step()
            }

            _ => panic!("resume() called in wrong phase"),
        }
    }
}

#[cfg(test)]
#[path = "execute_pipeline.test.rs"]
mod tests;
