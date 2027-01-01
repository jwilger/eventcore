//! Examples for `concepts/snapshots.md`.

use eventcore::{
    COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD, Command, CommandError, CommandLogic,
    CommandStateSnapshotId, NewEvents, RetryPolicy, StreamId, execute,
};
use eventcore_fs::FileEventStore;
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStore, StreamVersion};
use serde::{Deserialize, Serialize};

use crate::domain::{CopyStatus, HoldQueue, LibraryEvent};
use crate::support::{acquired, copy_stream, given, history, lent, member_stream};

// ANCHOR: reserve_copy
/// Set a copy aside for the member whose hold is next in line. Records
/// nothing unless the copy is on the shelf and somebody is waiting.
///
/// A popular copy is lent and returned for years, so its stream grows long,
/// and this command runs after every return.
#[derive(Command)]
struct ReserveCopy {
    #[stream]
    copy: StreamId,
}

#[derive(Default, Serialize, Deserialize)]
struct ReservationState {
    copy: CopyStatus,
    holds: HoldQueue,
}

impl CommandLogic for ReserveCopy {
    type Event = LibraryEvent;
    type State = ReservationState;

    fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
        state.copy = state.copy.apply(event);
        state.holds = state.holds.apply(event);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
        let (CopyStatus::OnShelf, Some(next_in_line)) = (&state.copy, state.holds.next()) else {
            return Ok(NewEvents::default());
        };

        Ok(vec![LibraryEvent::CopyReserved {
            copy: self.copy.clone(),
            member: next_in_line.clone(),
        }]
        .into())
    }

    fn command_state_snapshot_id(&self) -> Option<CommandStateSnapshotId> {
        // One snapshot per copy. "v1" names the shape of `ReservationState`
        // and the meaning of `apply`: change either incompatibly and this
        // becomes "v2".
        CommandStateSnapshotId::try_new(format!("reserve-copy/v1/{}", self.copy)).ok()
    }

    fn serialize_command_state_snapshot(
        &self,
        state: &Self::State,
    ) -> Result<serde_json::Value, CommandError> {
        serde_json::to_value(state)
            .map_err(|error| CommandError::ValidationError(error.to_string()))
    }

    fn deserialize_command_state_snapshot(
        &self,
        state: serde_json::Value,
    ) -> Result<Self::State, CommandError> {
        serde_json::from_value(state)
            .map_err(|error| CommandError::ValidationError(error.to_string()))
    }
}
// ANCHOR_END: reserve_copy

/// The version of the copy's stream that the stored snapshot covers, if a
/// snapshot has been stored. Reads the snapshot through the backend trait,
/// which application code has no reason to do.
async fn snapshot_version(store: &impl EventStore, copy: &StreamId) -> Option<StreamVersion> {
    let id = CommandStateSnapshotId::try_new(format!("reserve-copy/v1/{copy}"))
        .expect("a valid snapshot id");
    store
        .load_command_state_snapshot(id)
        .await
        .expect("the snapshot store is readable")
        .map(|snapshot| snapshot.stream_versions[copy])
}

// ANCHOR: snapshot_lifecycle
#[tokio::test]
async fn a_long_stream_is_snapshotted_and_later_runs_fold_only_the_tail() {
    // Given Dune, acquired, then lent and returned sixty times, and now with
    // Grace waiting for it: 122 events
    let store = InMemoryEventStore::new();
    let (dune, ada, grace) = (copy_stream("7"), member_stream("12"), member_stream("30"));
    let mut events = vec![acquired(&dune, "Dune")];
    for _ in 0..60 {
        events.push(lent(&dune, &ada));
        events.push(LibraryEvent::CopyReturned { copy: dune.clone() });
    }
    events.push(LibraryEvent::HoldPlaced {
        copy: dune.clone(),
        member: grace.clone(),
    });
    assert!(events.len() >= COMMAND_STATE_SNAPSHOT_REFRESH_THRESHOLD);
    given(&store, &dune, events).await;
    assert_eq!(snapshot_version(&store, &dune).await, None);

    // When the copy is reserved
    let reserve = || ReserveCopy { copy: dune.clone() };
    let _ = execute(&store, reserve(), RetryPolicy::new())
        .await
        .expect("reserving never refuses");

    // Then the state folded from all 122 events was saved as a snapshot
    assert_eq!(
        snapshot_version(&store, &dune).await,
        Some(StreamVersion::new(122))
    );
    let reserved_for_grace = LibraryEvent::CopyReserved {
        copy: dune.clone(),
        member: grace,
    };
    assert_eq!(
        history(&store, &dune).await.last(),
        Some(&reserved_for_grace)
    );

    // And when the command runs again, it restores that state, folds the one
    // event recorded since (`CopyReserved`), and finds nothing to do
    let _ = execute(&store, reserve(), RetryPolicy::new())
        .await
        .expect("reserving never refuses");
    assert_eq!(history(&store, &dune).await.len(), 123);

    // And the snapshot has moved forward to cover the event it just folded,
    // although this execution recorded nothing
    assert_eq!(
        snapshot_version(&store, &dune).await,
        Some(StreamVersion::new(123))
    );
}
// ANCHOR_END: snapshot_lifecycle

#[tokio::test]
async fn a_merge_that_moves_a_hold_into_a_cached_prefix_replays_the_copy_in_full() {
    // Given a copy with a long local history and no current holds
    let local = tempfile::tempdir().expect("local");
    let remote = tempfile::tempdir().expect("remote");
    let (copy, ada, grace) = (copy_stream("7"), member_stream("12"), member_stream("30"));
    let reserve = || ReserveCopy { copy: copy.clone() };
    let store = FileEventStore::open(local.path()).expect("open");
    given(&store, &copy, vec![acquired(&copy, "Dune")]).await;
    let mut loans = Vec::new();
    for _ in 0..50 {
        loans.push(lent(&copy, &ada));
        loans.push(LibraryEvent::CopyReturned { copy: copy.clone() });
    }
    given(&store, &copy, loans).await;
    let _ = execute(&store, reserve(), RetryPolicy::new())
        .await
        .expect("no holds");
    assert_eq!(
        snapshot_version(&store, &copy).await,
        Some(StreamVersion::new(101))
    );
    drop(store);

    // When a concurrent root transaction arrives, it precedes the loans in
    // canonical order even if its timestamp is later than the snapshot.
    let other = FileEventStore::open(remote.path()).expect("other clone");
    given(
        &other,
        &copy,
        vec![LibraryEvent::HoldPlaced {
            copy: copy.clone(),
            member: grace.clone(),
        }],
    )
    .await;
    drop(other);
    for entry in std::fs::read_dir(remote.path().join("events")).expect("transactions") {
        let entry = entry.expect("transaction");
        let _ = std::fs::copy(
            entry.path(),
            local.path().join("events").join(entry.file_name()),
        )
        .expect("merge");
    }
    let store = FileEventStore::open(local.path()).expect("merged");
    let _ = execute(&store, reserve(), RetryPolicy::new())
        .await
        .expect("reserve");

    // Then the decision includes the newly arrived hold, not a repeated return
    assert_eq!(
        history(&store, &copy).await.last(),
        Some(&LibraryEvent::CopyReserved {
            copy: copy.clone(),
            member: grace
        })
    );
    assert_eq!(
        snapshot_version(&store, &copy).await,
        Some(StreamVersion::new(102))
    );
}
