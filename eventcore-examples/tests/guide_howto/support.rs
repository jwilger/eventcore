//! Helpers shared by the how-to examples.

use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use eventcore::{
    CommandError, CommandLogic, Event, ProjectionConfig, ProjectionError, Projector, RetryPolicy,
    StreamId, StreamPosition, execute, run_projection,
};
use eventcore_types::{CheckpointStore, EventReader, EventStore, ProjectorCoordinator};

use crate::library::{AcquireCopy, JoinLibrary, LendCopy};

pub(crate) fn stream(id: &str) -> StreamId {
    StreamId::try_new(id).expect("valid stream id")
}

/// The stream that holds one member's history.
pub(crate) fn member_stream(member_number: &str) -> StreamId {
    stream(&format!("member-{member_number}"))
}

/// The stream that holds one physical copy's history, named by its barcode.
pub(crate) fn copy_stream(barcode: &str) -> StreamId {
    stream(&format!("copy-{barcode}"))
}

pub(crate) fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).expect("a real calendar date")
}

/// Execute a command with the default retry policy.
pub(crate) async fn run<S, C>(store: &S, command: C) -> Result<(), CommandError>
where
    S: EventStore,
    C: CommandLogic,
{
    execute(store, command, RetryPolicy::new())
        .await
        .map(|_| ())
}

/// Put a copy on the shelf and return its stream.
pub(crate) async fn acquire<S: EventStore>(store: &S, barcode: &str, title: &str) -> StreamId {
    let copy = copy_stream(barcode);
    run(
        store,
        AcquireCopy {
            copy: copy.clone(),
            title: title.to_string(),
        },
    )
    .await
    .expect("the copy is new");
    copy
}

/// Enroll a member and return their stream.
pub(crate) async fn join<S: EventStore>(store: &S, member_number: &str, name: &str) -> StreamId {
    let member = member_stream(member_number);
    run(
        store,
        JoinLibrary {
            member: member.clone(),
            name: name.to_string(),
        },
    )
    .await
    .expect("the member is new");
    member
}

/// The command that lends a copy on 2 March 2026, so that it is due on
/// 23 March. The request key is derived from the two streams.
pub(crate) fn lend_copy(copy: &StreamId, member: &StreamId) -> LendCopy {
    LendCopy {
        copy: copy.clone(),
        member: member.clone(),
        today: date(2026, 3, 2),
        request: format!("{copy}-{member}"),
    }
}

/// Lend a copy to a member on 2 March 2026.
pub(crate) async fn lend<S: EventStore>(store: &S, copy: &StreamId, member: &StreamId) {
    run(store, lend_copy(copy, member))
        .await
        .expect("the loan is allowed");
}

/// A projector that records every event it receives under a caller-chosen
/// name, so several recordings can run against one store without sharing a
/// checkpoint.
struct Recorder<E> {
    name: &'static str,
    seen: Arc<Mutex<Vec<E>>>,
}

impl<E: Send + 'static> Projector for Recorder<E> {
    type Event = E;
    type Error = Infallible;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.seen.lock().expect("recorder lock").push(event);
        Ok(())
    }

    fn name(&self) -> &str {
        self.name
    }
}

/// Runs a batch projection named `name` and returns the events it received:
/// at most one page of 1,000.
pub(crate) async fn recorded<E, B>(
    backend: &B,
    name: &'static str,
) -> Result<Vec<E>, ProjectionError>
where
    E: Event,
    B: EventReader + CheckpointStore + ProjectorCoordinator,
    <B as EventReader>::Error: std::fmt::Display,
{
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorder = Recorder {
        name,
        seen: Arc::clone(&seen),
    };
    run_projection(recorder, backend, ProjectionConfig::default()).await?;
    let events = seen.lock().expect("recorder lock").clone();
    Ok(events)
}

/// Polls `probe` every few milliseconds until it returns `Some` or `limit`
/// elapses.
pub(crate) async fn wait_for<T>(
    limit: Duration,
    mut probe: impl FnMut() -> Option<T>,
) -> Option<T> {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if let Some(found) = probe() {
            return Some(found);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
