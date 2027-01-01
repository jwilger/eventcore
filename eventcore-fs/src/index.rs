//! In-memory linearized read model (ADR-0039) and the linearization engine
//! that computes canonical order and stream versions at read time.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::Arc;

use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{FsyncPolicy, Roots};
use crate::error::FsEventStoreError;
use crate::format::{
    EventEnvelope, EventRecord, LoadedTransaction, TransactionHeader, load_transaction,
};
use crate::ingestion::{DeliveryPrefix, IngestionLog};
use crate::merge_index::MergeIndex;

/// An event as held in the in-memory linearized index.
#[derive(Debug, Clone)]
pub(crate) struct IndexedEvent {
    pub(crate) event_id: Uuid,
    pub(crate) stream_id: String,
    pub(crate) event_type: String,
    pub(crate) event_data: Arc<RawValue>,
}

/// A canonical stream and the identity of each prefix (ADR-0054). Compute
/// these once as events arrive, not by rereading history on snapshot hits.
#[derive(Debug, Default)]
pub(crate) struct CanonicalStream(Vec<(IndexedEvent, [u8; 32])>);

impl CanonicalStream {
    pub(crate) fn push(&mut self, event: IndexedEvent) {
        let mut hash = Sha256::new();
        if let Some((_, previous)) = self.0.last() {
            hash.update(previous);
        }
        hash.update(event.event_id.as_bytes());
        self.0.push((event, hash.finalize().into()));
    }

    pub(crate) fn payload(&self, offset: usize) -> Option<Arc<RawValue>> {
        self.0
            .get(offset)
            .map(|(event, _)| Arc::clone(&event.event_data))
    }
}

/// The linearized read model, rebuilt from `events/` on open.
#[derive(Debug, Default)]
pub(crate) struct Index {
    pub(crate) headers: HashMap<Uuid, TransactionHeader>,
    pub(crate) merge: MergeIndex,
    /// Events in this replica's local-ingestion order, paired with the
    /// position UUID derived from each event's local sequence (ADR-0043(c)).
    /// This is the order the `EventReader` cursor advances through, so it is
    /// sorted ascending by position. Only previously unseen events sort
    /// after everything already ingested.
    by_ingestion: Vec<(Uuid, IndexedEvent)>,
    delivery_prefix: DeliveryPrefix,
    /// Per-stream events in canonical order.
    pub(crate) streams: HashMap<String, CanonicalStream>,
    /// Transactions with no children — the current head(s).
    pub(crate) tips: Vec<Uuid>,
    /// This replica's local-ingestion order (sequence-per-event), held so the
    /// append path can hand out the next position.
    pub(crate) log: IngestionLog,
    /// Never append past a possibly torn tail or serve unstable cursors.
    /// Keep the original cause for every global reader until reopen.
    pub(crate) ingestion_error: Option<Arc<FsEventStoreError>>,
    /// Transaction files rejected by the read-time fsck because their payload
    /// did not match the recorded content-hash anchor (ADR-0046). They are
    /// excluded from the linearized history and surfaced via `status()`.
    pub(crate) integrity_failures: Vec<(Uuid, String)>,
}

impl Index {
    /// Missing history can make the current event count coincide with a
    /// surviving writer's base. Never extend or settle such a history.
    pub(crate) fn history_is_complete(&self) -> bool {
        self.merge.dangling.is_empty() && self.integrity_failures.is_empty()
    }

    /// Every local transaction extends all known tips, including when the
    /// resolver chooses not to emit any events.
    pub(crate) fn record_header(&mut self, header: TransactionHeader) {
        self.tips = vec![header.transaction_id];
        self.merge.appended(&header);
        let _ = self.headers.insert(header.transaction_id, header);
    }

    pub(crate) fn stream_head(&self, stream_id: &str) -> usize {
        self.streams
            .get(stream_id)
            .map_or(0, |stream| stream.0.len())
    }

    /// The empty prefix exists even for a stream with no events.
    pub(crate) fn prefix(&self, stream_id: &str, count: usize) -> Option<[u8; 32]> {
        let Some(offset) = count.checked_sub(1) else {
            return Some([0; 32]);
        };
        Some(self.streams.get(stream_id)?.0.get(offset)?.1)
    }

    /// Validate the complete position before filtering. A sequence alone can
    /// refer to a different prefix after a checkout or local index rebuild.
    pub(crate) fn events_after(&self, after: Option<Uuid>) -> Option<&[(Uuid, IndexedEvent)]> {
        let Some(after) = after else {
            return Some(&self.by_ingestion);
        };
        let offset = self
            .by_ingestion
            .binary_search_by_key(&after, |(position, _)| *position)
            .ok()?;
        Some(&self.by_ingestion[offset + 1..])
    }

    /// Ordinary appends extend the visible prefix. Repeating a deterministic
    /// decision after checkout can instead restore previously hidden events,
    /// even before the current cursor. Rebuild once for that whole batch.
    pub(crate) fn ingest_appended(&mut self, events: Vec<IndexedEvent>) -> Vec<(Uuid, u64)> {
        let mut assignments = Vec::with_capacity(events.len());
        let mut restored = false;
        for indexed in events {
            self.streams
                .entry(indexed.stream_id.clone())
                .or_default()
                .push(indexed.clone());
            let id = indexed.event_id;
            let position = if self.log.seq_of(&id).is_some() {
                restored = true;
                Uuid::nil() // replaced below while still holding the write lock
            } else {
                let seq = self.log.allocate(id);
                assignments.push((id, seq));
                self.delivery_prefix.push(seq, id)
            };
            self.by_ingestion.push((position, indexed));
        }
        if restored {
            let sequence =
                |event: &IndexedEvent| self.log.seq_of(&event.event_id).expect("assigned event");
            self.by_ingestion
                .sort_unstable_by_key(|(_, event)| sequence(event));
            self.delivery_prefix = DeliveryPrefix::default();
            for (position, event) in &mut self.by_ingestion {
                *position = self.delivery_prefix.push(sequence(event), event.event_id);
            }
        }
        assignments
    }
}

/// Kahn's algorithm, one depth at a time. A child becomes ready in the
/// layer after its deepest known parent. Missing links are reported separately
/// by `status`; a cycle among known transactions has no canonical order.
fn linearize(headers: &HashMap<Uuid, TransactionHeader>) -> Option<Vec<Uuid>> {
    let mut children: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    let mut remaining = HashMap::new();
    let mut ready = Vec::new();
    for (&id, header) in headers {
        let mut count = 0usize;
        for parent in &header.parent_transaction_ids {
            if headers.contains_key(parent) {
                children.entry(*parent).or_default().push(id);
                count += 1;
            }
        }
        if count == 0 {
            ready.push(id);
        } else {
            let _ = remaining.insert(id, count);
        }
    }

    let mut order = Vec::with_capacity(headers.len());
    let mut next = Vec::new();
    while !ready.is_empty() {
        ready.sort_unstable_by_key(|id| {
            let header = &headers[id];
            (&header.created_at, header.replica_id, *id)
        });
        for id in ready.drain(..) {
            order.push(id);
            for child in children.get(&id).into_iter().flatten() {
                let count = remaining.get_mut(child).expect("child has a known parent");
                *count -= 1;
                if *count == 0 {
                    next.push(*child);
                }
            }
        }
        std::mem::swap(&mut ready, &mut next);
    }
    (order.len() == headers.len()).then_some(order)
}

/// The tip transactions are those no other transaction lists as a parent.
pub(crate) fn compute_tips(headers: &HashMap<Uuid, TransactionHeader>) -> Vec<Uuid> {
    let mut referenced: HashSet<Uuid> = HashSet::new();
    for header in headers.values() {
        for parent in &header.parent_transaction_ids {
            let _ = referenced.insert(*parent);
        }
    }
    let mut tips: Vec<Uuid> = headers
        .keys()
        .copied()
        .filter(|id| !referenced.contains(id))
        .collect();
    tips.sort();
    tips
}

fn build_index(
    transactions: Vec<(TransactionHeader, Vec<EventEnvelope>)>,
    mut log: IngestionLog,
    roots: &Roots,
) -> Result<(Index, Vec<(Uuid, u64)>), FsEventStoreError> {
    let mut headers: HashMap<Uuid, TransactionHeader> = HashMap::new();
    let mut events_by_txn: HashMap<Uuid, Vec<EventEnvelope>> = HashMap::new();
    for (mut header, events) in transactions {
        // Older writers recorded every registered stream. Only writes
        // participate in fork detection; never rewrite the original file.
        let written: HashSet<_> = events
            .iter()
            .map(|event| event.stream_id.as_str())
            .collect();
        header
            .stream_bases
            .retain(|stream, _| written.contains(stream.as_str()));
        let id = header.transaction_id;
        if headers.insert(id, header).is_some() {
            return Err(FsEventStoreError::Corrupted {
                path: roots.events.clone(),
                detail: format!("duplicate transaction ID {id}"),
            });
        }
        let _ = events_by_txn.insert(id, events);
    }

    let order = linearize(&headers).ok_or_else(|| FsEventStoreError::Corrupted {
        path: roots.events.clone(),
        detail: "cycle in transaction parent links".to_owned(),
    })?;
    let tips = compute_tips(&headers);

    // Walk events in canonical order to build the per-stream canonical view and
    // to assign a local-ingestion sequence to every event not already in the
    // log. Events already known keep their persisted sequence even if the
    // visible prefix has changed. Events new to this replica — newly
    // appended or arrived via a `git merge` — get fresh, larger sequences so a
    // cursor advances forward to cover them (ADR-0043(c)).
    let mut streams: HashMap<String, CanonicalStream> = HashMap::new();
    let mut positioned = Vec::new();
    let mut new_entries: Vec<(Uuid, u64)> = Vec::new();
    for &transaction_id in &order {
        let events = events_by_txn.remove(&transaction_id).unwrap_or_default();
        for envelope in events {
            let indexed = IndexedEvent {
                event_id: envelope.event_id,
                stream_id: envelope.stream_id,
                event_type: envelope.event_type,
                event_data: Arc::from(envelope.event_data),
            };
            streams
                .entry(indexed.stream_id.clone())
                .or_default()
                .push(indexed.clone());
            let seq = match log.seq_of(&indexed.event_id) {
                Some(seq) => seq,
                None => {
                    let seq = log.allocate(indexed.event_id);
                    new_entries.push((indexed.event_id, seq));
                    seq
                }
            };
            positioned.push((seq, indexed));
        }
    }
    // Local-ingestion order is the assigned sequence; sort so the cursor walks
    // events in the order this replica became aware of them.
    positioned.sort_unstable_by_key(|(seq, _)| *seq);
    let mut delivery_prefix = DeliveryPrefix::default();
    let mut by_ingestion = Vec::with_capacity(positioned.len());
    let mut previous = None;
    for (seq, indexed) in positioned {
        // The log is one-to-one, so equal sequences imply repeated event IDs.
        if previous == Some(seq) {
            return Err(FsEventStoreError::Corrupted {
                path: roots.events.clone(),
                detail: format!("duplicate event ID {}", indexed.event_id),
            });
        }
        previous = Some(seq);
        by_ingestion.push((delivery_prefix.push(seq, indexed.event_id), indexed));
    }

    Ok((
        Index {
            merge: MergeIndex::build(&headers, order)?,
            headers,
            by_ingestion,
            delivery_prefix,
            streams,
            tips,
            log,
            ingestion_error: None,
            integrity_failures: Vec::new(),
        },
        new_entries,
    ))
}

/// Build event envelopes and their index entries for a transaction, assigning
/// each event a contiguous per-stream version above the stream's current head.
/// Shared by the normal append path and the merge path so the version
/// arithmetic is computed — and tested — in exactly one place.
pub(crate) fn build_envelopes(
    index: &Index,
    items: Vec<(String, &'static str, Box<RawValue>)>,
    event_id_at: impl Fn(usize) -> Uuid,
) -> (Vec<EventEnvelope>, Vec<IndexedEvent>) {
    let mut added: HashMap<String, usize> = HashMap::new();
    let mut envelopes: Vec<EventEnvelope> = Vec::with_capacity(items.len());
    let mut new_events: Vec<IndexedEvent> = Vec::with_capacity(items.len());
    for (key, event_type, event_data) in items {
        let head = index.stream_head(&key);
        let offset = added.entry(key.clone()).or_insert(0);
        *offset += 1;
        let stream_version = head + *offset;
        let event_id = event_id_at(envelopes.len());
        envelopes.push(EventEnvelope {
            record: EventRecord::Event,
            event_id,
            stream_id: key.clone(),
            stream_version,
            event_type: event_type.to_string(),
            event_data: event_data.clone(),
            metadata: serde_json::Value::Object(serde_json::Map::new()),
        });
        new_events.push(IndexedEvent {
            event_id,
            stream_id: key,
            event_type: event_type.to_string(),
            event_data: Arc::from(event_data),
        });
    }
    (envelopes, new_events)
}

pub(crate) fn scan_index(roots: &Roots, fsync: FsyncPolicy) -> Result<Index, FsEventStoreError> {
    let read_dir = fs::read_dir(&roots.events).map_err(|source| FsEventStoreError::InitFailed {
        path: roots.events.clone(),
        source,
    })?;
    let mut transactions: Vec<(TransactionHeader, Vec<EventEnvelope>)> = Vec::new();
    let mut integrity_failures: Vec<(Uuid, String)> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|source| FsEventStoreError::InitFailed {
            path: roots.events.clone(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        // Read-time fsck (ADR-0046): a file whose payload no longer matches its
        // content-hash anchor is rejected and surfaced via status(), never
        // parsed into the trusted history.
        match load_transaction(&path)? {
            LoadedTransaction::Valid(header, events) => transactions.push((header, events)),
            LoadedTransaction::Integrity {
                transaction_id,
                detail,
            } => integrity_failures.push((transaction_id, detail)),
        }
    }
    let log = IngestionLog::load(roots)?;
    let (mut index, new_entries) = build_index(transactions, log, roots)?;
    index.log.persist(roots, &new_entries, fsync)?;
    index.integrity_failures = integrity_failures;
    Ok(index)
}

#[cfg(test)]
#[path = "index.test.rs"]
mod tests;
