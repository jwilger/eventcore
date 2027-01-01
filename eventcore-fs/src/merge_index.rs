//! Merge facts derived from the complete file set at open. Local appends
//! descend from every known tip, so they can settle but never create forks.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use eventcore_types::{StreamId, StreamVersion};
use uuid::Uuid;

use crate::error::FsEventStoreError;
use crate::format::TransactionHeader;
use crate::merge::{DanglingTransaction, Fork, ReplicaConflict, TransactionId, detect_dangling_in};

#[derive(Debug, Default)]
pub(crate) struct MergeIndex {
    pub(crate) forks: Vec<Fork>,
    pub(crate) replica_conflicts: Vec<ReplicaConflict>,
    pub(crate) dangling: Vec<DanglingTransaction>,
    order: Vec<Uuid>,
}

impl MergeIndex {
    /// Headers here have already been restricted to streams with events.
    pub(crate) fn build(
        headers: &HashMap<Uuid, TransactionHeader>,
        order: Vec<Uuid>,
    ) -> Result<Self, FsEventStoreError> {
        let mut groups = HashMap::<(&str, usize), Vec<TransactionId>>::new();
        let mut decisions = HashMap::new();
        let mut previous = HashMap::new();
        let mut ranks = HashMap::new();
        let mut replica_conflicts = Vec::new();
        for (rank, &id) in order.iter().enumerate() {
            let header = &headers[&id];
            let _ = ranks.insert(id, rank);
            if let Some(first) = previous.insert(header.replica_id, id)
                && !descends_from(header, first, headers, &ranks)
            {
                replica_conflicts.push(ReplicaConflict {
                    replica_id: header.replica_id,
                    first: TransactionId::new(first),
                    second: TransactionId::new(id),
                });
            }
            for (stream, &base) in &header.stream_bases {
                groups
                    .entry((stream, base))
                    .or_default()
                    .push(TransactionId::new(id));
            }
            if let Some(decision) = &header.resolves {
                let fork = &decision.fork;
                let key = (
                    fork.stream_id().as_ref(),
                    fork.base_version().into_inner(),
                    fork.transactions(),
                );
                let _ = decisions
                    .entry(key)
                    .or_insert_with(HashSet::new)
                    .insert(decision.branches.as_slice());
            }
        }

        let mut index = Self {
            forks: Vec::new(),
            replica_conflicts,
            dangling: detect_dangling_in(headers),
            order,
        };
        for ((stream, base), mut transactions) in groups {
            if transactions.len() < 2 {
                continue;
            }
            transactions.sort_unstable();
            let stream_id =
                StreamId::try_new(stream).map_err(|error| FsEventStoreError::Corrupted {
                    path: PathBuf::from(stream),
                    detail: format!("invalid stream id in transaction header: {error}"),
                })?;
            let fork = Fork {
                stream_id,
                base_version: StreamVersion::new(base),
                transactions,
            };
            if let Some(reviewed) = decisions.get(&(stream, base, fork.transactions()))
                && reviewed.contains(index.branch_writes(&fork, headers).as_slice())
            {
                continue;
            }
            index.forks.push(fork);
        }
        index.forks.sort_by(|a, b| {
            (a.stream_id.as_ref(), a.base_version).cmp(&(b.stream_id.as_ref(), b.base_version))
        });
        Ok(index)
    }

    pub(crate) fn appended(&mut self, header: &TransactionHeader) {
        self.order.push(header.transaction_id);
        if let Some(resolved) = &header.resolves {
            self.forks.retain(|fork| fork != &resolved.fork);
        }
    }

    /// Propagate branch membership forward, including through transactions
    /// that didn't touch this stream. After two sides meet, the suffix is
    /// shared and must not be attributed to either competing writer.
    pub(crate) fn branch_writes(
        &self,
        fork: &Fork,
        headers: &HashMap<Uuid, TransactionHeader>,
    ) -> Vec<Vec<Uuid>> {
        let mut writes = vec![Vec::new(); fork.transactions().len()];
        let mut membership = HashMap::new();
        for (branch, root) in fork.transactions().iter().enumerate() {
            let _ = membership.insert(root.into_inner(), Some(branch));
        }
        for &id in &self.order {
            let header = &headers[&id];
            let mut sides = header
                .parent_transaction_ids
                .iter()
                .filter_map(|p| membership.get(p).copied());
            if let Some(first) = sides.next() {
                let side = if sides.all(|other| other == first) {
                    first
                } else {
                    None
                };
                let _ = membership.insert(id, side);
            }
            if let Some(&Some(branch)) = membership.get(&id)
                && header.stream_bases.contains_key(fork.stream_id().as_ref())
            {
                writes[branch].push(id);
            }
        }
        writes
    }
}

/// Adjacent writes suffice by transitivity. Parents preceding the target in
/// canonical order cannot reach it. A single writer takes the direct edge.
fn descends_from(
    header: &TransactionHeader,
    target: Uuid,
    headers: &HashMap<Uuid, TransactionHeader>,
    ranks: &HashMap<Uuid, usize>,
) -> bool {
    let mut pending = vec![header];
    let mut seen = HashSet::new();
    while let Some(current) = pending.pop() {
        for parent in &current.parent_transaction_ids {
            let Some(rank) = ranks.get(parent) else {
                continue;
            };
            match rank.cmp(&ranks[&target]) {
                std::cmp::Ordering::Equal => return true,
                std::cmp::Ordering::Greater if seen.insert(*parent) => {
                    pending.push(&headers[parent])
                }
                _ => {}
            }
        }
    }
    false
}
