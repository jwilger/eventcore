//! Examples for "Store events in files and merge with git".

use std::error::Error;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use eventcore::{
    Event, ProjectionConfig, RetryPolicy, StreamId, StreamPosition, execute, run_projection,
};
use eventcore_fs::{
    FileCheckpointStore, FileEventStore, FileLeadershipGuard, FileProjectorCoordinator,
    FsCheckpointError, FsConfig, FsCoordinationError, FsEventStoreError, FsyncPolicy,
    ResolutionOutcome,
};
use eventcore_types::{
    CheckpointStore, EventFilter, EventPage, EventReader, EventStore, EventStoreError,
    ProjectorCoordinator, StreamVersion, StreamWrites,
};

use crate::domain::{
    AcquireCopy, Availability, Catalog, CatalogProjector, DisputeLoan, JoinLibrary, LendCopy,
    LibraryError, LibraryEvent, availability, copy_stream, due_day, lending_day, member_stream,
    refusal,
};

// ANCHOR: projection_backend
/// Everything `run_projection` needs from one store root: the events, the
/// checkpoints and the leadership locks.
pub(crate) struct FileBackend {
    events: FileEventStore,
    checkpoints: FileCheckpointStore,
    leadership: FileProjectorCoordinator,
}

impl FileBackend {
    pub(crate) fn open(root: &Path) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            events: FileEventStore::open(root)?,
            checkpoints: FileCheckpointStore::open(root)?,
            leadership: FileProjectorCoordinator::open(root)?,
        })
    }

    /// The event store, for `execute` and for the merge-mode methods.
    pub(crate) fn events(&self) -> &FileEventStore {
        &self.events
    }
}

impl EventReader for FileBackend {
    type Error = EventStoreError;

    async fn read_events<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<(E, StreamPosition)>, Self::Error> {
        self.events.read_events(filter, page).await
    }

    async fn read_event_results<E: Event>(
        &self,
        filter: EventFilter,
        page: EventPage,
    ) -> Result<Vec<eventcore_types::EventRead<E>>, Self::Error> {
        self.events.read_event_results(filter, page).await
    }
}

impl CheckpointStore for FileBackend {
    type Error = FsCheckpointError;

    async fn load(&self, name: &str) -> Result<Option<StreamPosition>, Self::Error> {
        self.checkpoints.load(name).await
    }

    async fn save(&self, name: &str, position: StreamPosition) -> Result<(), Self::Error> {
        self.checkpoints.save(name, position).await
    }
}

impl ProjectorCoordinator for FileBackend {
    type Error = FsCoordinationError;
    type Guard = FileLeadershipGuard;

    fn is_contention(error: &Self::Error) -> bool {
        FileProjectorCoordinator::is_contention(error)
    }

    async fn try_acquire(&self, subscription_name: &str) -> Result<Self::Guard, Self::Error> {
        self.leadership.try_acquire(subscription_name).await
    }

    async fn check_leadership(&self, guard: &mut Self::Guard) -> Result<(), Self::Error> {
        self.leadership.check_leadership(guard).await
    }

    async fn release(&self, guard: Self::Guard) -> Result<(), Self::Error> {
        self.leadership.release(guard).await
    }
}
// ANCHOR_END: projection_backend

/// What `git merge` does to a store: every transaction file the other clone
/// has and this one lacks appears in `events/`. Nothing is edited.
fn merge_events(from: &Path, into: &Path) -> std::io::Result<()> {
    fs::create_dir_all(into.join("events"))?;
    for entry in fs::read_dir(from.join("events"))? {
        let source = entry?.path();
        let target = into
            .join("events")
            .join(source.file_name().expect("file name"));
        if !target.exists() {
            let _ = fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

fn transaction_files(root: &Path) -> std::io::Result<usize> {
    Ok(fs::read_dir(root.join("events"))?.count())
}

async fn lend(store: &FileEventStore, barcode: &str, member: &str) -> Result<(), Box<dyn Error>> {
    let _ = execute(
        store,
        LendCopy {
            copy: copy_stream(barcode),
            member: member_stream(member),
            today: lending_day(),
        },
        RetryPolicy::new(),
    )
    .await?;
    Ok(())
}

async fn join(store: &FileEventStore, member: &str, name: &str) -> Result<(), Box<dyn Error>> {
    let _ = execute(
        store,
        JoinLibrary {
            member: member_stream(member),
            name: name.to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    Ok(())
}

async fn acquire(store: &FileEventStore, barcode: &str, title: &str) -> Result<(), Box<dyn Error>> {
    let _ = execute(
        store,
        AcquireCopy {
            copy: copy_stream(barcode),
            title: title.to_string(),
        },
        RetryPolicy::new(),
    )
    .await?;
    Ok(())
}

/// One copy and two members, recorded before the clones part ways.
async fn stock_the_library(store: &FileEventStore) -> Result<(), Box<dyn Error>> {
    acquire(store, "7", "Dune").await?;
    join(store, "12", "Ada").await?;
    join(store, "30", "Grace").await
}

#[tokio::test]
async fn each_command_becomes_one_file_under_events() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();

    // ANCHOR: open
    let store = FileEventStore::open(root)?;
    // ANCHOR_END: open

    // When: lending records two events, one in each stream
    stock_the_library(&store).await?;
    lend(&store, "7", "12").await?;

    // Then: four commands made four transaction files, and the store wrote
    // the git metadata that keeps everything else out of the repository
    assert_eq!(transaction_files(root)?, 4);
    assert!(fs::read_to_string(root.join(".gitignore"))?.contains("/.eventcore/"));
    assert_eq!(
        fs::read_to_string(root.join(".gitattributes"))?,
        "events/** merge=union\n"
    );
    Ok(())
}

#[tokio::test]
async fn a_root_admits_one_open_store() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;

    // Given: a store that stays open
    let _first = FileEventStore::open(directory.path())?;

    // When: anything else opens the same root
    let second = FileEventStore::open(directory.path());

    // Then: it is turned away until the first store is dropped
    assert!(matches!(second, Err(FsEventStoreError::StoreLocked { .. })));
    Ok(())
}

#[tokio::test]
async fn tests_can_skip_fsync() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;

    // ANCHOR: open_with_config
    let store = FileEventStore::open_with_config(
        FsConfig::new(directory.path()).with_fsync(FsyncPolicy::None),
    )?;
    // ANCHOR_END: open_with_config

    stock_the_library(&store).await?;
    assert_eq!(transaction_files(directory.path())?, 3);
    Ok(())
}

#[tokio::test]
async fn two_clones_that_lend_the_same_copy_fork_and_reconcile() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));

    // Given: the main desk stocks the library, and the bookmobile clones it
    {
        let store = FileEventStore::open(main_desk.path())?;
        stock_the_library(&store).await?;
    }
    merge_events(main_desk.path(), bookmobile.path())?;

    // And: out of contact, each lends copy 7 to a different member
    {
        let desk = FileBackend::open(main_desk.path())?;
        lend(desk.events(), "7", "12").await?;
        run_projection(
            CatalogProjector::new(&catalog, &applied),
            &desk,
            ProjectionConfig::default(),
        )
        .await?;
    }
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
    }
    assert_eq!(
        availability(&catalog, &copy_stream("7")),
        Some(Availability::Out { due: due_day() })
    );

    // When: the bookmobile's commits are merged into the main desk's clone
    merge_events(bookmobile.path(), main_desk.path())?;
    let desk = FileBackend::open(main_desk.path())?;
    let store = desk.events();

    // Then: the store reports one fork, on the copy both desks lent
    // ANCHOR: detect
    let status = store.status()?;
    assert!(!status.is_clean());

    let forks = status.forks();
    assert_eq!(forks.len(), 1);
    assert_eq!(forks[0].stream_id(), &copy_stream("7"));
    assert_eq!(forks[0].transactions().len(), 2);
    // ANCHOR_END: detect
    let generation_before = store.topology_generation()?;

    // When: the library's policy for a double loan is applied
    // ANCHOR: reconcile
    let report = store
        .reconcile::<LibraryEvent, _>(|fork| {
            let claimants: Vec<StreamId> = fork
                .branches()
                .iter()
                .flat_map(|branch| branch.events())
                .filter_map(|event| match event {
                    LibraryEvent::CopyLent { member, .. } => Some(member.clone()),
                    _ => None,
                })
                .collect();
            if claimants.len() < 2 {
                return ResolutionOutcome::Unresolvable(
                    "not a double loan; a librarian must look".to_string(),
                );
            }
            ResolutionOutcome::Resolve(vec![LibraryEvent::LoanDisputed {
                copy: fork.stream_id().clone(),
                claimants,
            }])
        })
        .await?;

    assert_eq!(report.resolved_count(), 1);
    assert!(report.unresolved_streams().is_empty());
    assert!(store.status()?.is_clean());
    // ANCHOR_END: reconcile

    // Then: the merge is recorded in the topology generation
    // ANCHOR: generation
    assert_eq!(generation_before, 0);
    assert_eq!(store.topology_generation()?, 1);
    // ANCHOR_END: generation

    // And: the catalog, resuming from its checkpoint, receives the
    // bookmobile's two events and the resolution, and nothing twice
    let applied_before = *applied.lock().expect("counter lock");
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &desk,
        ProjectionConfig::default(),
    )
    .await?;
    assert_eq!(*applied.lock().expect("counter lock") - applied_before, 3);
    assert_eq!(
        availability(&catalog, &copy_stream("7")),
        Some(Availability::Disputed)
    );

    // And: the copy can no longer be lent until someone settles the dispute
    assert!(lend(store, "7", "12").await.is_err());
    Ok(())
}

#[tokio::test]
async fn a_refresh_makes_a_merged_loan_visible_to_every_handle() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        stock_the_library(&store).await?;
    }
    merge_events(main_desk.path(), bookmobile.path())?;
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
    }

    // Given: a store that is open while the merge lands
    let open_during_merge = FileEventStore::open(main_desk.path())?;
    merge_events(bookmobile.path(), main_desk.path())?;

    // When: the application refreshes before resuming commands
    let store = open_during_merge.clone();
    // ANCHOR: refresh
    store.refresh().await?;
    assert!(store.status()?.is_clean());
    // ANCHOR_END: refresh

    // Then: the original handle rejects a second loan without writing a fork
    let before = transaction_files(main_desk.path())?;
    assert!(lend(&open_during_merge, "7", "12").await.is_err());
    assert_eq!(transaction_files(main_desk.path())?, before);
    assert!(open_during_merge.detect_forks()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_command_run_before_reconciling_preserves_the_fork() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        stock_the_library(&store).await?;
    }
    merge_events(main_desk.path(), bookmobile.path())?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        lend(&store, "7", "12").await?;
    }
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
    }
    merge_events(bookmobile.path(), main_desk.path())?;

    // Given: a merged store with an unresolved double loan
    let store = FileEventStore::open(main_desk.path())?;
    assert_eq!(store.detect_forks()?.len(), 1);

    // When: an unrelated command runs before `reconcile`
    join(&store, "45", "Edsger").await?;

    // Then: the join is visible, but nobody resolved the fork
    assert_eq!(store.status()?.forks().len(), 1);
    assert_eq!(store.topology_generation()?, 1);
    Ok(())
}

#[tokio::test]
async fn a_stream_that_two_clones_only_read_does_not_fork() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        stock_the_library(&store).await?;
    }
    merge_events(main_desk.path(), bookmobile.path())?;

    // Given: on each clone, a write that read copy 7 at version one and
    // recorded its event somewhere else
    for (root, member) in [(main_desk.path(), "45"), (bookmobile.path(), "61")] {
        let store = FileEventStore::open(root)?;
        let writes = StreamWrites::new()
            .register_stream(copy_stream("7"), StreamVersion::new(1))?
            .register_stream(member_stream(member), StreamVersion::new(0))?
            .append(LibraryEvent::MemberJoined {
                member: member_stream(member),
                name: "A new member".to_string(),
            })?;
        let _ = store.append_events(writes).await?;
    }

    // When: the clones are merged
    merge_events(bookmobile.path(), main_desk.path())?;
    let store = FileEventStore::open(main_desk.path())?;

    // Then: only the two distinct member streams were extended
    assert!(store.detect_forks()?.is_empty());
    let report = store.reconcile::<LibraryEvent, _>(dispute).await?;
    assert_eq!(report.resolved_count(), 0);
    assert!(store.status()?.is_clean());
    Ok(())
}

fn dispute(fork: &eventcore_fs::ForkContext<LibraryEvent>) -> ResolutionOutcome<LibraryEvent> {
    ResolutionOutcome::Resolve(vec![LibraryEvent::LoanDisputed {
        copy: fork.stream_id().clone(),
        claimants: Vec::new(),
    }])
}

#[tokio::test]
async fn two_clones_that_agree_on_a_resolution_record_one_dispute() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        stock_the_library(&store).await?;
    }
    merge_events(main_desk.path(), bookmobile.path())?;
    {
        let store = FileEventStore::open(main_desk.path())?;
        lend(&store, "7", "12").await?;
    }
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
    }

    // Given: each clone merges the other and reconciles on its own
    merge_events(bookmobile.path(), main_desk.path())?;
    merge_events(main_desk.path(), bookmobile.path())?;
    for root in [main_desk.path(), bookmobile.path()] {
        let store = FileEventStore::open(root)?;
        let report = store.reconcile::<LibraryEvent, _>(dispute).await?;
        assert_eq!(report.resolved_count(), 1);
    }

    // When: the two resolutions meet
    merge_events(bookmobile.path(), main_desk.path())?;
    let store = FileEventStore::open(main_desk.path())?;

    // Then: both loans remain, but the same decision appears only once.
    assert!(store.status()?.is_clean());
    let history =
        eventcore_types::collect_events(store.read_stream::<LibraryEvent>(copy_stream("7")).await?)
            .await?;
    assert_eq!(
        history
            .iter()
            .filter(|e| matches!(e, LibraryEvent::CopyLent { .. }))
            .count(),
        2
    );
    assert_eq!(
        history
            .iter()
            .filter(|e| matches!(e, LibraryEvent::LoanDisputed { .. }))
            .count(),
        1
    );
    assert_eq!(
        store
            .reconcile::<LibraryEvent, _>(dispute)
            .await?
            .resolved_count(),
        0
    );
    Ok(())
}

/// Two clones that share copies 7 and 8 and members 12 and 30.
async fn two_clones_with_two_copies(
    main_desk: &Path,
    bookmobile: &Path,
) -> Result<(), Box<dyn Error>> {
    {
        let store = FileEventStore::open(main_desk)?;
        stock_the_library(&store).await?;
        acquire(&store, "8", "Emma").await?;
    }
    merge_events(main_desk, bookmobile)?;
    Ok(())
}

#[tokio::test]
async fn reconciling_after_a_later_local_write_keeps_the_local_chain() -> Result<(), Box<dyn Error>>
{
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    two_clones_with_two_copies(main_desk.path(), bookmobile.path()).await?;

    // Given: a double loan of copy 7, after which the main desk went on
    // working before the clones met again
    {
        let store = FileEventStore::open(main_desk.path())?;
        lend(&store, "7", "12").await?;
        join(&store, "45", "Edsger").await?;
    }
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
    }
    merge_events(bookmobile.path(), main_desk.path())?;
    let store = FileEventStore::open(main_desk.path())?;
    assert_eq!(store.detect_forks()?.len(), 1);

    // When: the one fork is reconciled, and `reconcile` reports success
    let report = store.reconcile::<LibraryEvent, _>(dispute).await?;
    assert_eq!(report.resolved_count(), 1);

    // Then: later writes and reopens retain the decision
    assert!(store.status()?.is_clean());
    acquire(&store, "9", "Ulysses").await?;
    drop(store);
    let reopened = FileEventStore::open(main_desk.path())?;
    assert!(reopened.status()?.is_clean());
    assert_eq!(
        reopened
            .reconcile::<LibraryEvent, _>(dispute)
            .await?
            .resolved_count(),
        0
    );
    Ok(())
}

#[tokio::test]
async fn reconciling_two_forks_in_one_call_keeps_the_local_chain() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    two_clones_with_two_copies(main_desk.path(), bookmobile.path()).await?;

    // Given: both clones lend copy 7 to Ada as their last write, which forks
    // the copy's stream and the member's stream with one pair of transactions
    for root in [main_desk.path(), bookmobile.path()] {
        let store = FileEventStore::open(root)?;
        lend(&store, "7", "12").await?;
    }
    merge_events(bookmobile.path(), main_desk.path())?;
    let store = FileEventStore::open(main_desk.path())?;
    assert_eq!(store.detect_forks()?.len(), 2);

    // When: one `reconcile` call resolves both
    let report = store
        .reconcile::<LibraryEvent, _>(|fork| {
            if fork.stream_id() == &copy_stream("7") {
                dispute(fork)
            } else {
                ResolutionOutcome::Resolve(Vec::new())
            }
        })
        .await?;
    assert_eq!(report.resolved_count(), 2);

    // Then: both decisions persist, including the one with no events
    assert!(store.status()?.is_clean());
    drop(store);
    assert!(FileEventStore::open(main_desk.path())?.status()?.is_clean());
    Ok(())
}

/// What `git checkout` of a branch without them does to transaction files.
fn remove_events_except(root: &Path, keep: &[std::ffi::OsString]) -> std::io::Result<()> {
    for entry in fs::read_dir(root.join("events"))? {
        let entry = entry?;
        if !keep.contains(&entry.file_name()) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn writing_on_two_git_branches_in_one_clone_does_not_block_merge_mode()
-> Result<(), Box<dyn Error>> {
    let clone = tempfile::tempdir()?;
    let feature_branch = tempfile::tempdir()?;
    {
        let store = FileEventStore::open(clone.path())?;
        stock_the_library(&store).await?;
    }
    let on_main: Vec<_> = fs::read_dir(clone.path().join("events"))?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;

    // Given: one clone records a command on a feature branch
    {
        let store = FileEventStore::open(clone.path())?;
        join(&store, "45", "Edsger").await?;
    }
    merge_events(clone.path(), feature_branch.path())?;

    // And: switches back to main, where that file does not exist, and
    // records another command there
    remove_events_except(clone.path(), &on_main)?;
    {
        let store = FileEventStore::open(clone.path())?;
        acquire(&store, "8", "Emma").await?;
    }

    // When: the feature branch is merged into main
    merge_events(feature_branch.path(), clone.path())?;
    let store = FileEventStore::open(clone.path())?;

    // Then: there are no competing writes and both changes are usable
    assert!(store.status()?.is_clean());
    assert!(store.detect_forks()?.is_empty());
    assert_eq!(
        store
            .reconcile::<LibraryEvent, _>(dispute)
            .await?
            .resolved_count(),
        0
    );
    lend(&store, "8", "45").await?;
    assert!(store.status()?.is_clean());
    Ok(())
}

#[tokio::test]
async fn forks_can_be_settled_with_ordinary_commands() -> Result<(), Box<dyn Error>> {
    let main_desk = tempfile::tempdir()?;
    let bookmobile = tempfile::tempdir()?;
    two_clones_with_two_copies(main_desk.path(), bookmobile.path()).await?;

    // Given: two double loans, and a main desk that kept working afterwards
    {
        let store = FileEventStore::open(main_desk.path())?;
        lend(&store, "7", "12").await?;
        lend(&store, "8", "12").await?;
        join(&store, "45", "Edsger").await?;
    }
    {
        let store = FileEventStore::open(bookmobile.path())?;
        lend(&store, "7", "30").await?;
        lend(&store, "8", "12").await?;
    }
    merge_events(bookmobile.path(), main_desk.path())?;
    let desk = FileBackend::open(main_desk.path())?;
    let store = desk.events();

    // And: three forked streams, because both clones also wrote to Ada's
    assert_eq!(store.detect_forks()?.len(), 3);

    // When: the forked streams are listed first, and a command then records
    // the library's policy for each
    // ANCHOR: settle_with_commands
    let status = store.status()?;
    if !status.dangling().is_empty() || !status.integrity_failures().is_empty() {
        return Err("the merge is incomplete or a file was edited".into());
    }
    let forked: Vec<StreamId> = status
        .forks()
        .iter()
        .map(|fork| fork.stream_id().clone())
        .collect();

    for copy in forked {
        match execute(store, DisputeLoan { copy }, RetryPolicy::new()).await {
            Ok(_) => {}
            // A forked stream without a double loan needs no event.
            Err(error) if refusal(&error) == Some(&LibraryError::NoDoubleLoan) => {}
            Err(error) => return Err(error.into()),
        }
    }
    // The commands recorded our decisions. Acknowledge each reviewed fork
    // without emitting the compensation events twice.
    let report = store
        .reconcile::<LibraryEvent, _>(|_| ResolutionOutcome::Resolve(Vec::new()))
        .await?;
    // ANCHOR_END: settle_with_commands

    // Then: each fork has an explicit decision
    assert_eq!(report.resolved_count(), 3);
    assert!(store.status()?.is_clean());
    assert_eq!(store.topology_generation()?, 1);

    // And: both copies are disputed in the catalog, and cannot be lent
    let catalog = Catalog::default();
    let applied = Arc::new(Mutex::new(0));
    run_projection(
        CatalogProjector::new(&catalog, &applied),
        &desk,
        ProjectionConfig::default(),
    )
    .await?;
    for barcode in ["7", "8"] {
        assert_eq!(
            availability(&catalog, &copy_stream(barcode)),
            Some(Availability::Disputed)
        );
    }
    assert!(lend(store, "7", "45").await.is_err());
    Ok(())
}
