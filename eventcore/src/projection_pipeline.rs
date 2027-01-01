use std::time::Duration;

use eventcore_types::{
    BatchSize, DecodeFailureStrategy, Event, EventFilter, EventPage, EventRead, FailureContext,
    FailureStrategy, Projector, RetryCount, StreamPosition,
};

use crate::projection::{EventRetryConfig, PollConfig, PollMode, ProjectionError};

/// Effects yielded by the projection pipeline state machine.
#[derive(Debug)]
pub(crate) enum ProjectionEffect {
    /// Read events from the store.
    ReadEvents {
        filter: EventFilter,
        page: EventPage,
    },
    /// Load the last checkpoint.
    LoadCheckpoint { name: String },
    /// Save a checkpoint at the given position.
    SaveCheckpoint {
        name: String,
        position: StreamPosition,
    },
    /// Sleep for a given duration.
    Sleep { duration: Duration },
}

/// Results from dispatching a `ProjectionEffect`.
pub(crate) enum ProjectionEffectResult<E: Event> {
    /// Events read from the store.
    EventsRead(Result<Vec<EventRead<E>>, String>),
    /// Checkpoint loaded.
    CheckpointLoaded(Result<Option<StreamPosition>, String>),
    /// Checkpoint saved.
    CheckpointSaved(Result<(), String>),
    /// Sleep completed.
    Slept,
}

/// Step yielded by the projection pipeline.
#[derive(Debug)]
pub(crate) enum ProjectionStep {
    /// Pipeline needs an effect dispatched.
    Yield(ProjectionEffect),
    /// Pipeline has completed.
    Done(Result<(), ProjectionError>),
}

/// Pure state machine for projection execution.
///
/// Encapsulates the projection polling loop, event processing, retry logic,
/// and checkpoint management. Yields `ProjectionEffect` values for all I/O.
pub(crate) struct ProjectionPipeline<P: Projector> {
    projector: P,
    poll_mode: PollMode,
    poll_config: PollConfig,
    event_retry_config: EventRetryConfig,
    phase: ProjectionPhase<P>,
}

enum ProjectionPhase<P: Projector> {
    /// Load the initial checkpoint.
    LoadCheckpoint,
    /// Waiting for checkpoint load result.
    AwaitingCheckpoint,
    /// Poll for events.
    PollEvents {
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
        consecutive_failures: u32,
    },
    /// Waiting for read events result.
    AwaitingEvents {
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
        consecutive_failures: u32,
    },
    ProcessingEvents {
        events: Vec<EventRead<P::Event>>,
        event_index: usize,
        retry_count: u32,
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
    },
    AwaitingCheckpointSave(PendingSave<P>),
    AwaitingSaveRetrySleep(PendingSave<P>),
    AwaitingEventRetrySleep {
        events: Vec<EventRead<P::Event>>,
        event_index: usize,
        retry_count: u32,
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
    },
    /// Waiting for poll failure backoff sleep.
    AwaitingPollFailureSleep {
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
        consecutive_failures: u32,
    },
    /// Waiting for poll interval sleep.
    AwaitingPollSleep {
        last_checkpoint: Option<StreamPosition>,
        ctx: P::Context,
    },
    /// Terminal state.
    Done,
}

/// An applied or explicitly skipped event. Retry only its save, never its effects.
struct PendingSave<P: Projector> {
    events: Vec<EventRead<P::Event>>,
    event_index: usize,
    position: StreamPosition,
    retries: u32,
    ctx: P::Context,
}

impl<P: Projector> ProjectionPipeline<P>
where
    P::Event: Event + Clone,
    P::Context: Default,
    P::Error: std::fmt::Debug,
{
    pub(crate) fn new(
        projector: P,
        poll_mode: PollMode,
        poll_config: PollConfig,
        event_retry_config: EventRetryConfig,
    ) -> Self {
        Self {
            projector,
            poll_mode,
            poll_config,
            event_retry_config,
            phase: ProjectionPhase::LoadCheckpoint,
        }
    }

    fn save(&mut self, pending: PendingSave<P>) -> ProjectionStep {
        let position = pending.position;
        self.phase = ProjectionPhase::AwaitingCheckpointSave(pending);
        ProjectionStep::Yield(ProjectionEffect::SaveCheckpoint {
            name: self.projector.name().to_owned(),
            position,
        })
    }

    fn apply_failed(
        &self,
        reason: &str,
        position: StreamPosition,
        error: &P::Error,
    ) -> ProjectionStep {
        let projector = self.projector.name();
        tracing::error!(projector, %position, ?error, "{reason}");
        ProjectionStep::Done(Err(ProjectionError::Failed(format!(
            "{reason} for projector '{projector}' at {position}: {error:?}"
        ))))
    }

    /// Advance the pipeline by one step.
    ///
    /// Call this in a loop. When it returns `ProjectionStep::Yield(effect)`,
    /// dispatch the effect and call `resume(result)`. When it returns
    /// `ProjectionStep::Done(outcome)`, the pipeline is finished.
    pub(crate) fn step(&mut self) -> ProjectionStep {
        match std::mem::replace(&mut self.phase, ProjectionPhase::Done) {
            ProjectionPhase::LoadCheckpoint => {
                self.phase = ProjectionPhase::AwaitingCheckpoint;
                ProjectionStep::Yield(ProjectionEffect::LoadCheckpoint {
                    name: self.projector.name().to_string(),
                })
            }

            ProjectionPhase::PollEvents {
                last_checkpoint,
                ctx,
                consecutive_failures,
            } => {
                let filter = EventFilter::all()
                    .with_event_type(<P::Event as Event>::event_type_name().to_string());
                let page = match last_checkpoint {
                    Some(position) => EventPage::after(position, BatchSize::new(1000)),
                    None => EventPage::first(BatchSize::new(1000)),
                };

                self.phase = ProjectionPhase::AwaitingEvents {
                    last_checkpoint,
                    ctx,
                    consecutive_failures,
                };
                ProjectionStep::Yield(ProjectionEffect::ReadEvents { filter, page })
            }

            ProjectionPhase::ProcessingEvents {
                events,
                event_index,
                retry_count,
                last_checkpoint,
                mut ctx,
            } => {
                if event_index >= events.len() {
                    // All events processed — decide next action
                    let found_events = !events.is_empty();
                    if self.poll_mode == PollMode::Batch {
                        if !found_events {
                            return ProjectionStep::Done(Ok(()));
                        }
                        self.phase = ProjectionPhase::PollEvents {
                            last_checkpoint,
                            ctx,
                            consecutive_failures: 0,
                        };
                        return self.step();
                    }

                    let delay = if found_events {
                        self.poll_config.poll_interval
                    } else {
                        self.poll_config.empty_poll_backoff
                    };

                    self.phase = ProjectionPhase::AwaitingPollSleep {
                        last_checkpoint,
                        ctx,
                    };
                    return ProjectionStep::Yield(ProjectionEffect::Sleep { duration: delay });
                }

                let (event, position) = match &events[event_index] {
                    Ok((event, position)) => (event, *position),
                    Err(error) => {
                        let projector = self.projector.name().to_owned();
                        match self.projector.on_decode_error(error) {
                            DecodeFailureStrategy::Fatal => {
                                tracing::error!(projector, position = %error.position, stream_id = %error.stream_id, event_type = %error.event_type, "Cannot decode selected event");
                                return ProjectionStep::Done(Err(ProjectionError::Failed(
                                    format!("projector '{projector}': {error}"),
                                )));
                            }
                            DecodeFailureStrategy::Skip => {
                                tracing::warn!(projector, position = %error.position, stream_id = %error.stream_id, event_type = %error.event_type, "Skipping undecodable event");
                                return self.save(PendingSave {
                                    position: error.position,
                                    events,
                                    event_index,
                                    retries: 0,
                                    ctx,
                                });
                            }
                        }
                    }
                };

                if let Err(error) = self.projector.apply(event.clone(), position, &mut ctx) {
                    let failure_ctx = FailureContext {
                        error: &error,
                        position,
                        retry_count: RetryCount::new(retry_count),
                    };
                    let strategy = self.projector.on_error(failure_ctx);

                    match strategy {
                        FailureStrategy::Fatal => {
                            return self.apply_failed("projector apply failed", position, &error);
                        }
                        FailureStrategy::Skip => {
                            tracing::warn!(
                                projector = self.projector.name(),
                                position = %position,
                                error = ?error,
                                "Skipping failed event"
                            );
                        }
                        FailureStrategy::Retry => {
                            if retry_count
                                >= self.event_retry_config.max_retry_attempts.into_inner()
                            {
                                return self.apply_failed(
                                    "projector apply failed after max retries",
                                    position,
                                    &error,
                                );
                            }

                            let new_retry_count = retry_count + 1;
                            let base_delay_ms =
                                self.event_retry_config.retry_delay.as_millis() as f64;
                            let multiplier = self
                                .event_retry_config
                                .retry_backoff_multiplier
                                .into_inner();
                            let delay_ms =
                                base_delay_ms * multiplier.powi(new_retry_count as i32 - 1);
                            let delay = Duration::from_millis(delay_ms as u64);
                            let capped_delay = delay.min(self.event_retry_config.max_retry_delay);

                            self.phase = ProjectionPhase::AwaitingEventRetrySleep {
                                events,
                                event_index,
                                retry_count: new_retry_count,
                                last_checkpoint,
                                ctx,
                            };
                            return ProjectionStep::Yield(ProjectionEffect::Sleep {
                                duration: capped_delay,
                            });
                        }
                    }
                }
                self.save(PendingSave {
                    events,
                    event_index,
                    position,
                    retries: 0,
                    ctx,
                })
            }

            ProjectionPhase::AwaitingCheckpoint
            | ProjectionPhase::AwaitingEvents { .. }
            | ProjectionPhase::AwaitingCheckpointSave(_)
            | ProjectionPhase::AwaitingSaveRetrySleep(_)
            | ProjectionPhase::AwaitingEventRetrySleep { .. }
            | ProjectionPhase::AwaitingPollFailureSleep { .. }
            | ProjectionPhase::AwaitingPollSleep { .. } => {
                panic!("step() called while awaiting a result — call resume() instead")
            }

            ProjectionPhase::Done => {
                panic!("step() called on completed pipeline")
            }
        }
    }

    /// Resume the pipeline after an effect has been dispatched.
    pub(crate) fn resume(&mut self, result: ProjectionEffectResult<P::Event>) -> ProjectionStep {
        match std::mem::replace(&mut self.phase, ProjectionPhase::Done) {
            ProjectionPhase::AwaitingCheckpoint => {
                let checkpoint = match result {
                    ProjectionEffectResult::CheckpointLoaded(Ok(cp)) => cp,
                    ProjectionEffectResult::CheckpointLoaded(Err(e)) => {
                        return ProjectionStep::Done(Err(ProjectionError::Failed(format!(
                            "failed to load checkpoint for projector '{}': {}",
                            self.projector.name(),
                            e
                        ))));
                    }
                    _ => panic!("expected CheckpointLoaded result"),
                };

                self.phase = ProjectionPhase::PollEvents {
                    last_checkpoint: checkpoint,
                    ctx: P::Context::default(),
                    consecutive_failures: 0,
                };
                self.step()
            }

            ProjectionPhase::AwaitingEvents {
                last_checkpoint,
                ctx,
                mut consecutive_failures,
            } => {
                let events = match result {
                    ProjectionEffectResult::EventsRead(Ok(events)) => events,
                    ProjectionEffectResult::EventsRead(Err(e)) => {
                        let max_failures: std::num::NonZeroU32 =
                            self.poll_config.max_consecutive_poll_failures.into();

                        tracing::warn!(
                            projector = self.projector.name(),
                            error = %e,
                            consecutive_failures = consecutive_failures + 1,
                            max_failures = max_failures.get(),
                            "Poll failure reading events"
                        );

                        if consecutive_failures >= max_failures.get() {
                            return ProjectionStep::Done(Err(ProjectionError::Failed(format!(
                                "failed to read events after max retries: {}",
                                e
                            ))));
                        }

                        consecutive_failures += 1;
                        self.phase = ProjectionPhase::AwaitingPollFailureSleep {
                            last_checkpoint,
                            ctx,
                            consecutive_failures,
                        };
                        return ProjectionStep::Yield(ProjectionEffect::Sleep {
                            duration: self.poll_config.poll_failure_backoff,
                        });
                    }
                    _ => panic!("expected EventsRead result"),
                };

                self.phase = ProjectionPhase::ProcessingEvents {
                    events,
                    event_index: 0,
                    retry_count: 0,
                    last_checkpoint,
                    ctx,
                };
                self.step()
            }

            ProjectionPhase::AwaitingCheckpointSave(mut pending) => {
                let ProjectionEffectResult::CheckpointSaved(saved) = result else {
                    panic!("expected CheckpointSaved result");
                };
                if let Err(error) = saved {
                    let projector = self.projector.name();
                    let position = pending.position;
                    let max: std::num::NonZeroU32 =
                        self.poll_config.max_consecutive_poll_failures.into();
                    if pending.retries >= max.get() {
                        tracing::error!(projector, %position, %error, "Checkpoint save retries exhausted");
                        return ProjectionStep::Done(Err(ProjectionError::Failed(format!(
                            "failed to save checkpoint for projector '{projector}' at {position}: {error}"
                        ))));
                    }
                    pending.retries += 1;
                    tracing::warn!(projector, %position, %error, retry = pending.retries, "Retrying checkpoint save");
                    self.phase = ProjectionPhase::AwaitingSaveRetrySleep(pending);
                    return ProjectionStep::Yield(ProjectionEffect::Sleep {
                        duration: self.poll_config.poll_failure_backoff,
                    });
                }
                self.phase = ProjectionPhase::ProcessingEvents {
                    events: pending.events,
                    event_index: pending.event_index + 1,
                    retry_count: 0,
                    last_checkpoint: Some(pending.position),
                    ctx: pending.ctx,
                };
                self.step()
            }

            ProjectionPhase::AwaitingSaveRetrySleep(pending) => self.save(pending),

            ProjectionPhase::AwaitingEventRetrySleep {
                events,
                event_index,
                retry_count,
                last_checkpoint,
                ctx,
            } => {
                // Sleep done — retry the event
                self.phase = ProjectionPhase::ProcessingEvents {
                    events,
                    event_index,
                    retry_count,
                    last_checkpoint,
                    ctx,
                };
                self.step()
            }

            ProjectionPhase::AwaitingPollFailureSleep {
                last_checkpoint,
                ctx,
                consecutive_failures,
            } => {
                // Sleep done — retry poll
                self.phase = ProjectionPhase::PollEvents {
                    last_checkpoint,
                    ctx,
                    consecutive_failures,
                };
                self.step()
            }

            ProjectionPhase::AwaitingPollSleep {
                last_checkpoint,
                ctx,
            } => {
                // Sleep done — poll again
                self.phase = ProjectionPhase::PollEvents {
                    last_checkpoint,
                    ctx,
                    consecutive_failures: 0,
                };
                self.step()
            }

            _ => panic!("resume() called in wrong phase"),
        }
    }
}
