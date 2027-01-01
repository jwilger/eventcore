//! Shared semantics of the two command fault injectors.

use eventcore_types::{
    CheckpointStore, Event, EventFilter, EventPage, EventRead, EventReader, EventStoreError,
    ProjectorCoordinator, StreamId, StreamPosition, StreamVersion,
};

use crate::{ChaosEventStore, DeterministicConflictStore};

pub(crate) fn conflict((stream_id, expected): &(StreamId, StreamVersion)) -> EventStoreError {
    EventStoreError::VersionConflict {
        stream_id: stream_id.clone(),
        expected: *expected,
        actual: StreamVersion::new(usize::from(*expected).wrapping_add(1)),
    }
}

// Keep all projection paths independent of fault injection, including the
// optional hooks that would otherwise silently fall back to trait defaults.
macro_rules! forward_projections {
    ($wrapper:ident) => {
        impl<S: EventReader> EventReader for $wrapper<S> {
            type Error = S::Error;
            const PROJECTION_DEPRECATION: Option<&'static str> = S::PROJECTION_DEPRECATION;

            fn read_events<E: Event>(
                &self,
                filter: EventFilter,
                page: EventPage,
            ) -> impl Future<Output = Result<Vec<(E, StreamPosition)>, Self::Error>> + Send {
                self.inner().read_events(filter, page)
            }

            fn read_event_results<E: Event>(
                &self,
                filter: EventFilter,
                page: EventPage,
            ) -> impl Future<Output = Result<Vec<EventRead<E>>, Self::Error>> + Send {
                self.inner().read_event_results(filter, page)
            }
        }

        impl<S: CheckpointStore> CheckpointStore for $wrapper<S> {
            type Error = S::Error;

            async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
                self.inner().load(name).await
            }

            async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
                self.inner().save(name, position).await
            }
        }

        impl<S: ProjectorCoordinator> ProjectorCoordinator for $wrapper<S> {
            type Error = <S as ProjectorCoordinator>::Error;
            type Guard = S::Guard;

            fn try_acquire(
                &self,
                name: &str,
            ) -> impl Future<Output = Result<Self::Guard, Self::Error>> + Send {
                self.inner().try_acquire(name)
            }

            fn is_contention(error: &Self::Error) -> bool {
                S::is_contention(error)
            }

            fn check_leadership(
                &self,
                guard: &mut Self::Guard,
            ) -> impl Future<Output = Result<(), Self::Error>> + Send {
                self.inner().check_leadership(guard)
            }

            fn save_checkpoint_on_session(
                &self,
                guard: &mut Self::Guard,
                name: &str,
                position: StreamPosition,
            ) -> impl Future<Output = Option<Result<(), Self::Error>>> + Send {
                self.inner()
                    .save_checkpoint_on_session(guard, name, position)
            }

            fn release(
                &self,
                guard: Self::Guard,
            ) -> impl Future<Output = Result<(), Self::Error>> + Send {
                self.inner().release(guard)
            }
        }
    };
}

forward_projections!(ChaosEventStore);
forward_projections!(DeterministicConflictStore);
