//! Examples for `how-to/automations.md`: the reservation automation with a
//! to-do list that outlives the process. The crash-window tests are also
//! shown in `how-to/testing-failures.md`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eventcore::sqlite::rusqlite::{self, Connection};
use eventcore::sqlite::{SqliteConfig, SqliteEventStore};
use eventcore::{
    CommandError, FailureContext, FailureStrategy, ProjectionConfig, ProjectionError, Projector,
    RetryPolicy, StreamId, StreamPosition, collect_events, execute, run_projection,
};
use eventcore_types::EventStore;

use crate::library::{LibraryEvent, PlaceHold, ReserveCopy, ReturnCopy};
use crate::support::{acquire, join, lend, run};

// ANCHOR: todo_table
/// The automation's to-do list: copies that are back on the shelf while a
/// member is waiting for them. It lives in a SQLite database of its own.
#[derive(Clone)]
pub(crate) struct ReservationTodo {
    conn: Arc<Mutex<Connection>>,
}

impl ReservationTodo {
    /// Opens the list in a file, creating its tables on first use.
    pub(crate) fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::on(Connection::open(path)?)
    }

    fn on(conn: Connection) -> rusqlite::Result<Self> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS returned_copies (copy TEXT PRIMARY KEY);
             CREATE TABLE IF NOT EXISTS waiting_holds (
                 copy TEXT NOT NULL,
                 member TEXT NOT NULL,
                 PRIMARY KEY (copy, member)
             );",
        )?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Records one event. Every statement sets or deletes a row by its key,
    /// so an event delivered twice leaves the list as it was.
    fn record(&self, event: &LibraryEvent) -> rusqlite::Result<()> {
        let conn = self.conn.lock().expect("to-do lock");
        match event {
            LibraryEvent::HoldPlaced { copy, member } => {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO waiting_holds (copy, member) VALUES (?1, ?2)",
                    [copy.as_ref(), member.as_ref()],
                )?;
            }
            LibraryEvent::CopyReturned { copy } => {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO returned_copies (copy) VALUES (?1)",
                    [copy.as_ref()],
                )?;
            }
            // Either event ends the copy's time on the shelf and the wait of
            // the member it names.
            LibraryEvent::CopyReserved { copy, member }
            | LibraryEvent::CopyLent { copy, member, .. } => {
                let _ = conn.execute(
                    "DELETE FROM returned_copies WHERE copy = ?1",
                    [copy.as_ref()],
                )?;
                let _ = conn.execute(
                    "DELETE FROM waiting_holds WHERE copy = ?1 AND member = ?2",
                    [copy.as_ref(), member.as_ref()],
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    /// The copies that need a reservation now.
    pub(crate) fn copies(&self) -> Result<Vec<StreamId>, AutomationError> {
        let conn = self.conn.lock().expect("to-do lock");
        let mut query = conn.prepare(
            "SELECT copy FROM returned_copies
             WHERE EXISTS (
                 SELECT 1 FROM waiting_holds WHERE waiting_holds.copy = returned_copies.copy
             )
             ORDER BY copy",
        )?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        let mut copies = Vec::new();
        for row in rows {
            let text = row?;
            let copy =
                StreamId::try_new(text.clone()).map_err(|_| AutomationError::BadRow(text))?;
            copies.push(copy);
        }
        Ok(copies)
    }
}
// ANCHOR_END: todo_table

impl ReservationTodo {
    /// A list that dies with the process, for showing what that costs.
    fn in_memory() -> rusqlite::Result<Self> {
        Self::on(Connection::open_in_memory()?)
    }
}

// ANCHOR: todo_projector
pub(crate) struct ReservationTodoProjector {
    todo: ReservationTodo,
}

impl Projector for ReservationTodoProjector {
    type Event = LibraryEvent;
    type Error = rusqlite::Error;
    type Context = ();

    fn apply(
        &mut self,
        event: Self::Event,
        _position: StreamPosition,
        _ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        self.todo.record(&event)
    }

    fn name(&self) -> &str {
        "copies-awaiting-reservation"
    }

    /// The only way `apply` fails is the to-do database failing, which says
    /// nothing about the event: try it again.
    fn on_error(&mut self, _failure: FailureContext<'_, Self::Error>) -> FailureStrategy {
        FailureStrategy::Retry
    }
}
// ANCHOR_END: todo_projector

// ANCHOR: automation_error
#[derive(Debug, thiserror::Error)]
pub(crate) enum AutomationError {
    #[error("the to-do projection stopped")]
    Projection(#[from] ProjectionError),
    #[error("the to-do list could not be read")]
    Todo(#[from] rusqlite::Error),
    #[error("the to-do list holds {0:?}, which is not a stream ID")]
    BadRow(String),
    #[error("could not reserve a copy")]
    Command(#[from] CommandError),
}
// ANCHOR_END: automation_error

// ANCHOR: act
/// One acting pass: issue `ReserveCopy` for every copy on the to-do list.
/// Returns how many commands it issued.
pub(crate) async fn reserve_listed_copies<S: EventStore>(
    store: &S,
    todo: &ReservationTodo,
) -> Result<usize, AutomationError> {
    let copies = todo.copies()?;
    let mut issued = 0;
    for copy in copies {
        match execute(store, ReserveCopy { copy }, RetryPolicy::new()).await {
            Ok(_) => issued += 1,
            // Every attempt lost a race for the copy's stream. The copy is
            // still listed, so the next pass tries again.
            Err(CommandError::ConcurrencyError(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(issued)
}
// ANCHOR_END: act

// ANCHOR: run
/// Runs both halves of the automation until one of them fails: the
/// projection that keeps the to-do list current, and the loop that acts on
/// the list.
pub(crate) async fn run_reservations(
    store: &SqliteEventStore,
    todo: &ReservationTodo,
    pause: Duration,
) -> AutomationError {
    let observing = async {
        let projector = ReservationTodoProjector { todo: todo.clone() };
        run_projection(projector, store, ProjectionConfig::default().continuous()).await
    };
    let acting = async {
        loop {
            if let Err(error) = reserve_listed_copies(store, todo).await {
                return error;
            }
            tokio::time::sleep(pause).await;
        }
    };

    tokio::select! {
        stopped = observing => match stopped {
            Err(error) => error.into(),
            Ok(()) => ProjectionError::Failed("a continuous run returned".to_string()).into(),
        },
        error = acting => error,
    }
}
// ANCHOR_END: run

// ANCHOR: open
/// Opens the event store and the to-do list, each in its own file under
/// `directory`.
async fn open(directory: &Path) -> (SqliteEventStore, ReservationTodo) {
    let store = SqliteEventStore::new(SqliteConfig {
        path: directory.join("events.sqlite"),
        encryption_key: None,
    })
    .expect("the event store opens");
    store.migrate().await.expect("EventCore's tables exist");
    let todo = ReservationTodo::open(&directory.join("todo.sqlite")).expect("the to-do list opens");
    (store, todo)
}
// ANCHOR_END: open

/// Brings a to-do list up to date with one batch run of its projection.
async fn observe(store: &SqliteEventStore, todo: &ReservationTodo) {
    let projector = ReservationTodoProjector { todo: todo.clone() };
    run_projection(projector, store, ProjectionConfig::default())
        .await
        .expect("the projection runs");
}

/// A copy that Ada borrowed, Grace is waiting for, and Ada has brought back.
/// Returns the copy's stream and Grace's.
async fn returned_copy_with_a_hold<S: EventStore>(store: &S) -> (StreamId, StreamId) {
    let dune = acquire(store, "7", "Dune").await;
    let ada = join(store, "12", "Ada").await;
    let grace = join(store, "30", "Grace").await;
    lend(store, &dune, &ada).await;
    run(
        store,
        PlaceHold {
            copy: dune.clone(),
            member: grace.clone(),
        },
    )
    .await
    .expect("the hold is allowed");
    run(store, ReturnCopy { copy: dune.clone() })
        .await
        .expect("the copy is out");
    (dune, grace)
}

/// The members a copy has been reserved for, oldest first.
async fn reservations<S: EventStore>(store: &S, copy: &StreamId) -> Vec<StreamId> {
    let events = store
        .read_stream::<LibraryEvent>(copy.clone())
        .await
        .expect("the stream opens");
    collect_events(events)
        .await
        .expect("every event decodes")
        .into_iter()
        .filter_map(|event| match event {
            LibraryEvent::CopyReserved { member, .. } => Some(member),
            _ => None,
        })
        .collect()
}

/// Waits up to five seconds for a copy's first reservation.
async fn eventually_reserved<S: EventStore>(store: &S, copy: &StreamId) -> Vec<StreamId> {
    for _ in 0..1000 {
        let reserved_for = reservations(store, copy).await;
        if !reserved_for.is_empty() {
            return reserved_for;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    Vec::new()
}

// ANCHOR: crash_before_acting
#[tokio::test]
async fn work_observed_before_a_crash_is_done_after_the_restart() {
    // Given: a return the projection has recorded on the to-do list
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (store, todo) = open(directory.path()).await;
    let (dune, grace) = returned_copy_with_a_hold(&store).await;
    observe(&store, &todo).await;

    // When: the process stops before it acts, and starts again
    drop((store, todo));
    let (store, todo) = open(directory.path()).await;
    let issued = reserve_listed_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then: the list still names the copy, and the copy is reserved
    assert_eq!(issued, 1);
    assert_eq!(reservations(&store, &dune).await, vec![grace]);
}
// ANCHOR_END: crash_before_acting

// ANCHOR: lost_todo
#[tokio::test]
async fn a_to_do_list_in_memory_forgets_the_work_and_nothing_brings_it_back() {
    // Given: the same return, recorded on a list that lives in memory while
    // the checkpoint lives in the store's file
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (store, _) = open(directory.path()).await;
    let (dune, _) = returned_copy_with_a_hold(&store).await;
    let todo = ReservationTodo::in_memory().expect("the to-do list opens");
    observe(&store, &todo).await;

    // When: the process stops before it acts, and starts again with a new list
    drop((store, todo));
    let (store, _) = open(directory.path()).await;
    let todo = ReservationTodo::in_memory().expect("the to-do list opens");
    observe(&store, &todo).await;
    let issued = reserve_listed_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then: the checkpoint is past the return, the new list never hears of
    // it, and the copy is never reserved
    assert_eq!(issued, 0);
    assert!(reservations(&store, &dune).await.is_empty());
}
// ANCHOR_END: lost_todo

// ANCHOR: acting_twice
#[tokio::test]
async fn acting_again_before_the_list_catches_up_records_one_reservation() {
    // Given: a pass that reserved a returned copy
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (store, todo) = open(directory.path()).await;
    let (dune, grace) = returned_copy_with_a_hold(&store).await;
    observe(&store, &todo).await;
    let first = reserve_listed_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // When: the process stops before the projection sees `CopyReserved`, and
    // the restarted process acts on the list as it was
    drop((store, todo));
    let (store, todo) = open(directory.path()).await;
    let second = reserve_listed_copies(&store, &todo)
        .await
        .expect("the pass succeeds");

    // Then: the command was issued both times and recorded one reservation
    assert_eq!((first, second), (1, 1));
    assert_eq!(reservations(&store, &dune).await, vec![grace]);

    // And: once the projection catches up, the list is empty
    observe(&store, &todo).await;
    let third = reserve_listed_copies(&store, &todo)
        .await
        .expect("the pass succeeds");
    assert_eq!(third, 0);
}
// ANCHOR_END: acting_twice

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_running_automation_reserves_a_copy_returned_later() {
    // Given: the automation running in the background
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (store, todo) = open(directory.path()).await;
    let store = Arc::new(store);
    let automation = tokio::spawn({
        let store = Arc::clone(&store);
        async move { run_reservations(&store, &todo, Duration::from_millis(5)).await }
    });

    // When: a copy with a waiting hold comes back
    let (dune, grace) = returned_copy_with_a_hold(store.as_ref()).await;

    // Then: it is reserved for the member waiting, with nobody asking
    assert_eq!(
        eventually_reserved(store.as_ref(), &dune).await,
        vec![grace]
    );

    automation.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_instance_on_the_same_store_stops_with_a_leadership_error() {
    // Given: the automation running against a store, shown to be leading by
    // the work it has done
    let directory = tempfile::tempdir().expect("a temporary directory");
    let (store, todo) = open(directory.path()).await;
    let store = Arc::new(store);
    let leader = tokio::spawn({
        let store = Arc::clone(&store);
        let todo = todo.clone();
        async move { run_reservations(&store, &todo, Duration::from_millis(5)).await }
    });
    let (dune, grace) = returned_copy_with_a_hold(store.as_ref()).await;
    assert_eq!(
        eventually_reserved(store.as_ref(), &dune).await,
        vec![grace]
    );

    // When: a second instance starts on the same store value
    let second = run_reservations(&store, &todo, Duration::from_millis(5)).await;

    // Then: its projection is turned away, which ends its acting loop too
    assert!(matches!(
        second,
        AutomationError::Projection(ProjectionError::LeadershipBusy { .. })
    ));

    leader.abort();
}
