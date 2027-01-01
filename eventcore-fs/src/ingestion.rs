//! Per-replica local-ingestion order (ADR-0043(c)).
//!
//! The `EventReader` cursor on the file store must be monotonic in the order
//! *this* replica first became aware of each event — not in canonical
//! linearized order. A `git merge` can union in a transaction whose canonical
//! position is *earlier* than a cursor a projection already passed; keyed on
//! canonical position that event would be silently skipped. Tracking
//! local-ingestion order instead gives each previously unseen event a fresh,
//! larger position. A transaction restored after a branch switch is not new:
//! it may reappear behind the checkpoint. Bind each cursor to the visible
//! prefix so a changed prefix stops the reader instead of silently skipping it.
//!
//! Each event is assigned a strictly increasing local sequence number the first
//! time this replica sees it. The sequence is encoded into the high bytes of a
//! [`Uuid`] so the resulting [`StreamPosition`](eventcore_types::StreamPosition)
//! sorts by sequence. The low bytes identify the delivered prefix. The
//! machine-local mapping in `index/` is never committed; rebuilding it can
//! change the order (ADR-0055).

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::config::{FsyncPolicy, Roots, sync_directory};
use crate::error::FsEventStoreError;

/// One persisted local-ingestion assignment: an event and the local sequence
/// number this replica gave it.
#[derive(Debug, Serialize, Deserialize)]
struct LogEntry {
    event_id: Uuid,
    seq: u64,
}

/// The local-ingestion order: which local sequence number this replica assigned
/// each event. Assignments persist even when a checkout hides the event.
#[derive(Debug, Default)]
pub(crate) struct IngestionLog {
    seq_by_event: HashMap<Uuid, u64>,
}

/// Hash only visible events, in delivery order. A removed event still has a
/// sequence in the log but must not contribute until it returns. Fixed-width
/// immutable event IDs make the concatenation unambiguous.
#[derive(Debug, Default)]
pub(crate) struct DeliveryPrefix(Sha256);

impl DeliveryPrefix {
    pub(crate) fn push(&mut self, seq: u64, event_id: Uuid) -> Uuid {
        self.0.update(event_id.as_bytes());
        let digest = self.0.clone().finalize();
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&seq.to_be_bytes());
        bytes[8..].copy_from_slice(&digest[..8]);
        // Pre-upgrade positions have all-zero low bytes. Never accept one.
        bytes[8] |= 0x80;
        Uuid::from_bytes(bytes)
    }
}

impl IngestionLog {
    /// Load the persisted local-ingestion order. A missing log (fresh clone, or
    /// an index that was never built) is an empty log: every event present is
    /// treated as newly ingested.
    pub(crate) fn load(roots: &Roots) -> Result<Self, FsEventStoreError> {
        let path = roots.ingestion_log_path();
        let contents = match fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(source) => {
                return Err(FsEventStoreError::InitFailed { path, source });
            }
        };
        // Only the final unterminated record can be a short write. Preserve
        // a complete assignment that lost just its newline. Never concatenate
        // a new record onto either kind of torn tail.
        let (complete, tail) = contents.split_at(contents.rfind('\n').map_or(0, |i| i + 1));
        let contents = if tail.is_empty() {
            contents.as_str()
        } else {
            let mut file = OpenOptions::new()
                .append(true)
                .open(&path)
                .map_err(|source| FsEventStoreError::InitFailed {
                    path: path.clone(),
                    source,
                })?;
            if serde_json::from_str::<LogEntry>(tail).is_ok() {
                file.write_all(b"\n")
                    .map_err(|source| FsEventStoreError::InitFailed {
                        path: path.clone(),
                        source,
                    })?;
                contents.as_str()
            } else {
                tracing::warn!(path = %path.display(), "discarding torn ingestion log tail");
                file.set_len(complete.len() as u64).map_err(|source| {
                    FsEventStoreError::InitFailed {
                        path: path.clone(),
                        source,
                    }
                })?;
                complete
            }
        };
        let mut seq_by_event: HashMap<Uuid, u64> = HashMap::new();
        for (offset, line) in contents.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let entry: LogEntry =
                serde_json::from_str(line).map_err(|error| FsEventStoreError::Corrupted {
                    path: path.clone(),
                    detail: format!("invalid ingestion-log line: {error}"),
                })?;
            // Count actual records, never increment an untrusted sequence.
            if entry.seq != seq_by_event.len() as u64 + 1
                || seq_by_event.insert(entry.event_id, entry.seq).is_some()
            {
                return Err(FsEventStoreError::Corrupted {
                    path,
                    detail: format!("inconsistent ingestion assignment on line {}", offset + 1),
                });
            }
        }
        Ok(Self { seq_by_event })
    }

    /// The local sequence already assigned to `event_id`, if any.
    pub(crate) fn seq_of(&self, event_id: &Uuid) -> Option<u64> {
        self.seq_by_event.get(event_id).copied()
    }

    /// Allocate the next local sequence for `event_id`, recording it in memory.
    /// The caller is responsible for persisting via [`Self::persist`].
    pub(crate) fn allocate(&mut self, event_id: Uuid) -> u64 {
        let seq = self.seq_by_event.len() as u64 + 1;
        let _ = self.seq_by_event.insert(event_id, seq);
        seq
    }

    /// Append the given assignments to the persisted log. The log is
    /// append-only; entries are never rewritten.
    pub(crate) fn persist(
        &self,
        roots: &Roots,
        entries: &[(Uuid, u64)],
        fsync: FsyncPolicy,
    ) -> Result<(), FsEventStoreError> {
        let path = roots.ingestion_log_path();
        if entries.is_empty() && (fsync == FsyncPolicy::None || self.seq_by_event.is_empty()) {
            return Ok(());
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| FsEventStoreError::InitFailed {
                path: path.clone(),
                source,
            })?;
        let mut body = String::new();
        for (event_id, seq) in entries {
            let line = serde_json::to_string(&LogEntry {
                event_id: *event_id,
                seq: *seq,
            })
            .map_err(|error| FsEventStoreError::Corrupted {
                path: path.clone(),
                detail: format!("failed to serialize ingestion-log entry: {error}"),
            })?;
            body.push_str(&line);
            body.push('\n');
        }
        file.write_all(body.as_bytes())
            .map_err(|source| FsEventStoreError::InitFailed {
                path: path.clone(),
                source,
            })?;
        if fsync == FsyncPolicy::Full {
            // Also flush on reopen: a previous write may have completed but
            // failed its sync, or the load above may have repaired the tail.
            file.sync_all()
                .map_err(|source| FsEventStoreError::InitFailed { path, source })?;
            sync_directory(&roots.index).map_err(|source| FsEventStoreError::InitFailed {
                path: roots.index.clone(),
                source,
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "ingestion.test.rs"]
mod tests;
