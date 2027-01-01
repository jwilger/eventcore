//! Merge mode (Layer 2): fork detection and the reconciliation API types
//! (ADR-0041, ADR-0042, ADR-0045).

use std::collections::HashMap;

use eventcore_types::{StreamId, StreamVersion};
use nutype::nutype;
use uuid::Uuid;

use crate::format::TransactionHeader;

/// Identifies one transaction by the UUID that names its file under `events/`.
/// Appends use UUIDv7; new fork decisions use content-derived UUIDv8.
///
/// A transaction is the set of events one append, or one fork resolution,
/// wrote. The file is `events/<id>.jsonl`. Convert with `TransactionId::new`
/// and `into_inner`.
#[nutype(derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Ord,
    PartialOrd,
    Display,
    Into,
    Serialize,
    Deserialize
))]
pub struct TransactionId(Uuid);

/// A stream that two or more transactions extended from the same version
/// without knowing of each other.
///
/// Forks arise when git merges the histories of two clones, since clones cannot
/// check versions against each other. Both sides' events remain in the stream.
/// A fork stays reported, by [`status`](crate::FileEventStore::status) and
/// [`detect_forks`](crate::FileEventStore::detect_forks), until a resolution
/// records this stream, base, competing transactions and the writes reviewed
/// on each branch. Reading a stream or joining histories in an ordinary
/// append is not a decision.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fork {
    pub(crate) stream_id: StreamId,
    pub(crate) base_version: StreamVersion,
    pub(crate) transactions: Vec<TransactionId>,
}

impl Fork {
    /// Returns the stream that forked.
    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    /// Returns the version at which every competing transaction expected the
    /// stream.
    pub fn base_version(&self) -> StreamVersion {
        self.base_version
    }

    /// Returns the competing transactions, at least two, sorted by identifier.
    pub fn transactions(&self) -> &[TransactionId] {
        &self.transactions
    }
}

/// A transaction that names a parent whose file is not under `events/`.
///
/// This happens when a merge brought in only part of the other clone's files.
/// The store still opens and treats the missing link as absent. The transaction
/// stops being reported once the missing files are present and the store is
/// [refreshed](crate::FileEventStore::refresh) or reopened. Listed by
/// [`StoreStatus::dangling`].
#[derive(Debug, Clone)]
pub struct DanglingTransaction {
    pub(crate) transaction_id: TransactionId,
    pub(crate) missing_parents: Vec<TransactionId>,
}

impl DanglingTransaction {
    /// Returns the transaction that has missing parents.
    pub fn transaction_id(&self) -> TransactionId {
        self.transaction_id
    }

    /// Returns the parents it names that are not on disk.
    pub fn missing_parents(&self) -> &[TransactionId] {
        &self.missing_parents
    }
}

/// A transaction file whose event lines do not match the SHA-256 hash in its
/// header.
///
/// The file was edited after it was written, or a merge spliced lines into it.
/// Its events are left out of every stream. Restore the file from git history.
/// The hash does not cover the header line. Listed by
/// [`StoreStatus::integrity_failures`].
#[derive(Debug, Clone)]
pub struct IntegrityFailure {
    pub(crate) transaction_id: TransactionId,
    pub(crate) detail: String,
}

impl IntegrityFailure {
    /// Returns the transaction whose file was rejected.
    pub fn transaction_id(&self) -> TransactionId {
        self.transaction_id
    }

    /// Returns a description naming the expected and the computed hash.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

/// A pair of concurrent transactions stamped with one working-copy identity.
/// This can indicate shared configuration or simply two branches of one clone.
#[derive(Debug, Clone)]
pub struct ReplicaConflict {
    pub(crate) replica_id: Uuid,
    pub(crate) first: TransactionId,
    pub(crate) second: TransactionId,
}

impl ReplicaConflict {
    /// The identity common to both writes.
    pub fn replica_id(&self) -> Uuid {
        self.replica_id
    }

    /// The first transaction in canonical order.
    pub fn first(&self) -> TransactionId {
        self.first
    }

    /// The next transaction of this replica, not descended from the first.
    pub fn second(&self) -> TransactionId {
        self.second
    }
}

/// What a store reports about its merged history, returned by
/// [`FileEventStore::status`](crate::FileEventStore::status).
///
/// The value is a snapshot taken when `status` was called. It covers the
/// last open or [`refresh`](crate::FileEventStore::refresh) and subsequent
/// local writes. Calling `status` does not rescan the directory.
#[derive(Debug, Clone)]
pub struct StoreStatus {
    pub(crate) forks: Vec<Fork>,
    pub(crate) dangling: Vec<DanglingTransaction>,
    pub(crate) replica_conflicts: Vec<ReplicaConflict>,
    pub(crate) integrity_failures: Vec<IntegrityFailure>,
}

impl StoreStatus {
    /// Returns the unsettled forks, ordered by stream and base version.
    pub fn forks(&self) -> &[Fork] {
        &self.forks
    }

    /// Returns adjacent writes in each replica's canonical history that do
    /// not form a chain. These historical warnings do not block reconciliation
    /// and are not counted by [`is_clean`](Self::is_clean).
    pub fn replica_conflicts(&self) -> &[ReplicaConflict] {
        &self.replica_conflicts
    }

    /// Returns the transactions with missing parents, sorted by identifier.
    /// Not empty means the merge is incomplete.
    pub fn dangling(&self) -> &[DanglingTransaction] {
        &self.dangling
    }

    /// Returns the transaction files rejected because their events do not match
    /// their hash.
    pub fn integrity_failures(&self) -> &[IntegrityFailure] {
        &self.integrity_failures
    }

    /// Returns `true` when there are no forks, no dangling transactions and no
    /// integrity failures.
    ///
    /// Historical [`replica_conflicts`](Self::replica_conflicts) are advisory:
    /// changing branches in one working copy can produce them legitimately.
    pub fn is_clean(&self) -> bool {
        self.forks.is_empty() && self.dangling.is_empty() && self.integrity_failures.is_empty()
    }
}

/// One fork as the fork resolver sees it, passed to the function given to
/// [`FileEventStore::reconcile`](crate::FileEventStore::reconcile).
///
/// `E` is the event type the resolver asked for; every branch event has been
/// deserialized into it.
#[derive(Debug, Clone)]
pub struct ForkContext<E> {
    pub(crate) stream_id: StreamId,
    pub(crate) base_version: StreamVersion,
    pub(crate) branches: Vec<BranchView<E>>,
}

impl<E> ForkContext<E> {
    /// Returns the stream that forked.
    pub fn stream_id(&self) -> &StreamId {
        &self.stream_id
    }

    /// Returns the version at which every competing transaction expected the
    /// stream.
    pub fn base_version(&self) -> StreamVersion {
        self.base_version
    }

    /// Returns one branch per competing transaction, sorted by transaction
    /// identifier.
    pub fn branches(&self) -> &[BranchView<E>] {
        &self.branches
    }
}

/// One side of a fork, starting at the competing write and including later
/// writes to this stream on that branch. A shared suffix after the histories
/// join is not part of either branch.
#[derive(Debug, Clone)]
pub struct BranchView<E> {
    pub(crate) transaction_id: TransactionId,
    pub(crate) events: Vec<E>,
}

impl<E> BranchView<E> {
    /// Returns the competing transaction this branch came from.
    pub fn transaction_id(&self) -> TransactionId {
        self.transaction_id
    }

    /// Returns the branch's events on the forked stream in canonical order.
    pub fn events(&self) -> &[E] {
        &self.events
    }
}

/// A fork resolver's answer for one fork.
#[derive(Debug, Clone)]
pub enum ResolutionOutcome<E> {
    /// Settle the fork by recording these events in a new transaction that
    /// descends from every competing transaction.
    ///
    /// The events are written as given, to whichever streams they name, with
    /// no command and so no business-rule check. An empty list settles the
    /// fork with nothing to add.
    Resolve(Vec<E>),
    /// Leave the fork in place for a person or a later pass.
    ///
    /// The reason is returned in [`ReconcileReport::unresolved_forks`], not
    /// written to disk or logged.
    Unresolvable(String),
}

/// A fork declined by the resolver and its explanation for this call only.
#[derive(Debug, Clone)]
pub struct UnresolvedFork {
    pub(crate) fork: Fork,
    pub(crate) reason: String,
}

impl UnresolvedFork {
    /// The stream, base version and competing transactions presented for review.
    pub fn fork(&self) -> &Fork {
        &self.fork
    }

    /// The resolver's explanation, including an empty string if supplied.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// What one call to [`FileEventStore::reconcile`](crate::FileEventStore::reconcile) did.
#[derive(Debug, Clone)]
pub struct ReconcileReport {
    pub(crate) resolved: usize,
    pub(crate) unresolved: Vec<UnresolvedFork>,
    pub(crate) streams: Vec<StreamId>,
}

impl ReconcileReport {
    /// Returns how many forks were settled with a resolution transaction.
    pub fn resolved_count(&self) -> usize {
        self.resolved
    }

    /// Declined forks in resolver order. Reasons are not persisted in the store.
    pub fn unresolved_forks(&self) -> &[UnresolvedFork] {
        &self.unresolved
    }

    /// The stream of each declined fork, in the same order as
    /// [`Self::unresolved_forks`]. A stream can occur more than once.
    pub fn unresolved_streams(&self) -> &[StreamId] {
        &self.streams
    }
}

/// Find transactions that reference parents not present on disk (ADR-0046).
/// Linearization already tolerates missing parents (they are treated as absent
/// edges); this reports them so a partial/aborted merge is observable.
pub(crate) fn detect_dangling_in(
    headers: &HashMap<Uuid, TransactionHeader>,
) -> Vec<DanglingTransaction> {
    let mut dangling: Vec<DanglingTransaction> = Vec::new();
    for header in headers.values() {
        let missing: Vec<TransactionId> = header
            .parent_transaction_ids
            .iter()
            .filter(|parent| !headers.contains_key(*parent))
            .map(|parent| TransactionId::new(*parent))
            .collect();
        if !missing.is_empty() {
            dangling.push(DanglingTransaction {
                transaction_id: TransactionId::new(header.transaction_id),
                missing_parents: missing,
            });
        }
    }
    dangling.sort_by_key(DanglingTransaction::transaction_id);
    dangling
}
