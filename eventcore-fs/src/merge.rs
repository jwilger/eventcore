//! Merge mode (Layer 2): fork detection and the reconciliation API types
//! (ADR-0041, ADR-0042, ADR-0045).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use eventcore_types::{StreamId, StreamVersion};
use nutype::nutype;
use uuid::Uuid;

use crate::error::FsEventStoreError;
use crate::format::TransactionHeader;

/// Identifies one transaction: the UUIDv7 that also names its file under
/// `events/`.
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
/// [`detect_forks`](crate::FileEventStore::detect_forks), until some transaction descends from
/// all of its competing transactions.
///
/// A fork is recorded for every stream a command registered, including streams
/// it only read, so a reported fork does not prove that either side added an
/// event to the stream ([#81](https://github.com/jwilger/eventcore/issues/81)).
#[derive(Debug, Clone)]
pub struct Fork {
    stream_id: StreamId,
    base_version: StreamVersion,
    transactions: Vec<TransactionId>,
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
/// opened again. Listed by [`StoreStatus::dangling`].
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

/// What a store reports about its merged history, returned by
/// [`FileEventStore::status`](crate::FileEventStore::status).
///
/// The value is a snapshot taken when `status` was called. It covers the
/// transaction files present when the store was opened and everything that
/// store has written since; files that git added to `events/` while the store
/// was open are not included ([#80](https://github.com/jwilger/eventcore/issues/80)).
#[derive(Debug, Clone)]
pub struct StoreStatus {
    pub(crate) forks: Vec<Fork>,
    pub(crate) dangling: Vec<DanglingTransaction>,
    pub(crate) integrity_failures: Vec<IntegrityFailure>,
}

impl StoreStatus {
    /// Returns the unsettled forks, ordered by stream and base version.
    pub fn forks(&self) -> &[Fork] {
        &self.forks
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
    /// A clean status does not prove that no fork ever happened: an ordinary
    /// append after a merge joins the competing transactions and clears the
    /// report without settling anything ([#45](https://github.com/jwilger/eventcore/issues/45)).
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

/// One side of a fork: the events a single competing transaction wrote to the
/// forked stream.
///
/// Events the same clone appended to the stream in later transactions are not
/// included ([#45](https://github.com/jwilger/eventcore/issues/45)); read the stream itself if the resolver needs
/// them. A branch can be empty, when its transaction only read the stream
/// ([#81](https://github.com/jwilger/eventcore/issues/81)).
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

    /// Returns the events that transaction wrote to the forked stream, in the
    /// order it wrote them.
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
    /// The stream is listed in [`ReconcileReport::unresolved_streams`]. The
    /// string is a reason for your own use; the store discards it
    /// ([#83](https://github.com/jwilger/eventcore/issues/83)), so log it before returning.
    Unresolvable(String),
}

/// What one call to [`FileEventStore::reconcile`](crate::FileEventStore::reconcile) did.
#[derive(Debug, Clone)]
pub struct ReconcileReport {
    pub(crate) resolved: usize,
    pub(crate) unresolved: Vec<StreamId>,
}

impl ReconcileReport {
    /// Returns how many forks were settled with a resolution transaction.
    pub fn resolved_count(&self) -> usize {
        self.resolved
    }

    /// Returns the stream of each fork the resolver called unresolvable, one
    /// entry per fork.
    pub fn unresolved_streams(&self) -> &[StreamId] {
        &self.unresolved
    }
}

/// Returns true if `ancestor` is reachable from `descendant` via parent links.
fn is_ancestor(
    ancestor: Uuid,
    descendant: Uuid,
    headers: &HashMap<Uuid, TransactionHeader>,
) -> bool {
    let mut stack: Vec<Uuid> = vec![descendant];
    let mut seen: HashSet<Uuid> = HashSet::new();
    while let Some(current) = stack.pop() {
        if let Some(header) = headers.get(&current) {
            for parent in &header.parent_transaction_ids {
                if *parent == ancestor {
                    return true;
                }
                if seen.insert(*parent) {
                    stack.push(*parent);
                }
            }
        }
    }
    false
}

/// A fork is resolved once some transaction descends from every one of its
/// heads — i.e. a merge node joins the divergent branches (ADR-0042).
fn fork_is_resolved(heads: &[Uuid], headers: &HashMap<Uuid, TransactionHeader>) -> bool {
    headers.keys().any(|&candidate| {
        heads
            .iter()
            .all(|&head| is_ancestor(head, candidate, headers))
    })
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

/// Fail loud if two concurrent transactions share a `replica_id` (ADR-0044).
///
/// A single linear writer's transactions form a chain — every pair is in an
/// ancestor relation. Two transactions that share a `replica_id` yet are
/// concurrent (neither is an ancestor of the other) therefore cannot have come
/// from one writer: the copy trap manifested. Rather than silently merging a
/// corrupt-but-linear-looking history, surface the colliding pair.
fn check_replica_collisions(
    headers: &HashMap<Uuid, TransactionHeader>,
) -> Result<(), FsEventStoreError> {
    let mut by_replica: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for header in headers.values() {
        by_replica
            .entry(header.replica_id)
            .or_default()
            .push(header.transaction_id);
    }
    for (replica_id, mut transactions) in by_replica {
        if transactions.len() < 2 {
            continue;
        }
        transactions.sort();
        for i in 0..transactions.len() {
            for j in (i + 1)..transactions.len() {
                let (first, second) = (transactions[i], transactions[j]);
                if !is_ancestor(first, second, headers) && !is_ancestor(second, first, headers) {
                    return Err(FsEventStoreError::ReplicaIdentityConflict {
                        first,
                        second,
                        replica_id,
                    });
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn detect_forks_in(
    headers: &HashMap<Uuid, TransactionHeader>,
) -> Result<Vec<Fork>, FsEventStoreError> {
    check_replica_collisions(headers)?;

    // Group transactions by the (stream, base) they claimed to extend.
    let mut groups: BTreeMap<(String, usize), Vec<Uuid>> = BTreeMap::new();
    for header in headers.values() {
        for (stream, base) in &header.stream_bases {
            groups
                .entry((stream.clone(), *base))
                .or_default()
                .push(header.transaction_id);
        }
    }

    let mut forks: Vec<Fork> = Vec::new();
    for ((stream, base), candidates) in groups {
        // Two or more transactions claiming the same (stream, base) each
        // extended the stream from that version independently — a fork. A
        // descendant would have recorded a higher base, so same-base siblings
        // are always concurrent.
        if candidates.len() < 2 {
            continue;
        }
        if fork_is_resolved(&candidates, headers) {
            continue;
        }
        let stream_id =
            StreamId::try_new(&stream).map_err(|error| FsEventStoreError::Corrupted {
                path: PathBuf::from(&stream),
                detail: format!("invalid stream id in transaction header: {error}"),
            })?;
        let mut transactions: Vec<TransactionId> =
            candidates.into_iter().map(TransactionId::new).collect();
        transactions.sort();
        forks.push(Fork {
            stream_id,
            base_version: StreamVersion::new(base),
            transactions,
        });
    }
    Ok(forks)
}
