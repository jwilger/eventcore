//! On-disk transaction-file format (ADR-0038).
//!
//! Each transaction is one immutable JSONL file: line 1 is a header, lines
//! 2..N are one event envelope each. The merge-mode header fields are recorded
//! from the first commit because the format is immutable.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use eventcore_types::{EventStoreError, Operation};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::{FsyncPolicy, sync_directory};
use crate::error::FsEventStoreError;
use crate::merge::Fork;

/// Current on-disk transaction-file format version.
///
/// Version 2 adds the `content_hash` integrity anchor (ADR-0046). The field is
/// optional and serde-defaulted, so version-1 files written before the anchor
/// existed still deserialize — they simply skip the read-time fsck.
pub(crate) const FORMAT_VERSION: u32 = 2;

/// Only the header uses an internally tagged enum. Serde buffers the contents
/// of such enums, so using one for events would lose the raw JSON payload.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
enum HeaderLine {
    Header(TransactionHeader),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EventRecord {
    Event,
}

/// A decision covers precisely the divergent stream writes presented to the
/// resolver. A clone may later supply more events below an existing root.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Decision {
    pub(crate) fork: Fork,
    pub(crate) branches: Vec<Vec<Uuid>>,
}

/// Header record (first line of every transaction file).
///
/// The merge-mode fields (`replica_id`, `parent_transaction_ids`,
/// `stream_bases`) are recorded from the first commit even in single-writer
/// mode, because the file format is immutable (ADR-0038). The linearization
/// engine reads `parent_transaction_ids` from day one (ADR-0039).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct TransactionHeader {
    pub(crate) format_version: u32,
    pub(crate) transaction_id: Uuid,
    pub(crate) replica_id: Uuid,
    pub(crate) parent_transaction_ids: Vec<Uuid>,
    pub(crate) created_at: String,
    pub(crate) stream_bases: BTreeMap<String, usize>,
    /// Only an explicit decision settles a fork. Older v1/v2 files lack
    /// this optional field; their parent links alone prove no decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resolves: Option<Decision>,
    /// SHA-256 integrity anchor over the event payload (ADR-0046, v2+). A
    /// read-time fsck recomputes this and rejects a file whose payload no
    /// longer matches — catching an illegal edit that `merge=union` would mask.
    /// Absent on legacy version-1 files, which skip the check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) content_hash: Option<String>,
}

/// One event envelope (lines 2..N of a transaction file).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct EventEnvelope {
    pub(crate) record: EventRecord,
    pub(crate) event_id: Uuid,
    pub(crate) stream_id: String,
    /// Writer's locally-assigned version. Advisory: the authoritative version
    /// is computed at read time by linearization (ADR-0039).
    pub(crate) stream_version: usize,
    pub(crate) event_type: String,
    pub(crate) event_data: Box<serde_json::value::RawValue>,
    pub(crate) metadata: serde_json::Value,
}

/// The outcome of loading a transaction file at read time.
pub(crate) enum LoadedTransaction {
    /// The file parsed and its payload matched the integrity anchor (or the
    /// file is a legacy version-1 file with no anchor to check).
    Valid(TransactionHeader, Vec<EventEnvelope>),
    /// The payload did not match the header's integrity anchor — an illegal
    /// edit (ADR-0046). The transaction is rejected, not parsed as trustworthy.
    Integrity {
        transaction_id: Uuid,
        detail: String,
    },
}

/// The SHA-256 integrity anchor for a transaction's event payload, as a
/// lowercase hex string. The payload is the file content after the header line
/// — i.e. exactly the bytes a `merge=union` could splice (ADR-0046).
pub(crate) fn content_hash(payload: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(payload.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Split a transaction file into its header line and event payload. The header
/// is always line 1; the payload is everything after the first newline — the
/// exact bytes the content hash anchors.
fn split_header_payload<'a>(
    contents: &'a str,
    path: &Path,
) -> Result<(&'a str, &'a str), FsEventStoreError> {
    match contents.find('\n') {
        Some(index) => Ok((&contents[..index], &contents[index + 1..])),
        None => Err(FsEventStoreError::Corrupted {
            path: path.to_path_buf(),
            detail: "missing header line".to_string(),
        }),
    }
}

fn parse_header(header_line: &str, path: &Path) -> Result<TransactionHeader, FsEventStoreError> {
    match serde_json::from_str::<HeaderLine>(header_line) {
        Ok(HeaderLine::Header(header)) => Ok(header),
        Err(error) => Err(FsEventStoreError::Corrupted {
            path: path.to_path_buf(),
            detail: format!("invalid header line: {error}"),
        }),
    }
}

fn parse_events(payload: &str, path: &Path) -> Result<Vec<EventEnvelope>, FsEventStoreError> {
    let mut events: Vec<EventEnvelope> = Vec::new();
    for line in payload.lines() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<EventEnvelope>(line) {
            Ok(event) => events.push(event),
            Err(error) => {
                return Err(FsEventStoreError::Corrupted {
                    path: path.to_path_buf(),
                    detail: format!("invalid line: {error}"),
                });
            }
        }
    }
    Ok(events)
}

/// Load a transaction file with a read-time integrity check (ADR-0046). A file
/// whose payload does not match its recorded `content_hash` anchor is reported
/// as [`LoadedTransaction::Integrity`] rather than parsed as trustworthy.
pub(crate) fn load_transaction(path: &Path) -> Result<LoadedTransaction, FsEventStoreError> {
    let contents = fs::read_to_string(path).map_err(|error| FsEventStoreError::Corrupted {
        path: path.to_path_buf(),
        detail: format!("read failed: {error}"),
    })?;
    let (header_line, payload) = split_header_payload(&contents, path)?;
    let header = parse_header(header_line, path)?;
    if let Some(expected) = &header.content_hash {
        let actual = content_hash(payload);
        if &actual != expected {
            return Ok(LoadedTransaction::Integrity {
                transaction_id: header.transaction_id,
                detail: format!(
                    "content hash mismatch: header anchor {expected} != computed {actual}"
                ),
            });
        }
    }
    let events = parse_events(payload, path)?;
    Ok(LoadedTransaction::Valid(header, events))
}

/// Parse a transaction known to be trustworthy (e.g. one already validated by a
/// prior scan). An integrity failure here is unexpected and surfaces as a
/// corruption error.
pub(crate) fn parse_transaction(
    path: &Path,
) -> Result<(TransactionHeader, Vec<EventEnvelope>), FsEventStoreError> {
    match load_transaction(path)? {
        LoadedTransaction::Valid(header, events) => Ok((header, events)),
        LoadedTransaction::Integrity {
            transaction_id,
            detail,
        } => Err(FsEventStoreError::Corrupted {
            path: path.to_path_buf(),
            detail: format!("integrity failure for {transaction_id}: {detail}"),
        }),
    }
}

pub(crate) fn serialize_transaction(
    header: &TransactionHeader,
    events: &[EventEnvelope],
) -> Result<String, EventStoreError> {
    let mut event_lines: Vec<String> = Vec::with_capacity(events.len());
    for event in events {
        event_lines.push(serialize_line(event)?);
    }
    // The payload is the event lines plus the trailing newline — exactly the
    // bytes loaded as `payload` on read, so the anchor recomputes identically.
    let mut payload = event_lines.join("\n");
    payload.push('\n');

    let mut header = header.clone();
    header.content_hash = Some(content_hash(&payload));
    let header_line = serialize_line(&HeaderLine::Header(header))?;
    Ok(format!("{header_line}\n{payload}"))
}

fn serialize_line(line: &impl Serialize) -> Result<String, EventStoreError> {
    serde_json::to_string(line)
        .map_err(|error| EventStoreError::store_failure(Operation::AppendEvents, error))
}

/// A nested RawValue can contain literal line breaks. In valid JSON these
/// are whitespace outside strings. Normalize before indexing as well as
/// writing so that reopening the transaction gives the very same payload.
pub(crate) fn single_line_payload(
    payload: Box<serde_json::value::RawValue>,
) -> serde_json::Result<Box<serde_json::value::RawValue>> {
    if !payload.get().contains(['\r', '\n']) {
        return Ok(payload);
    }
    let mut json = String::from(Box::<str>::from(payload));
    json.retain(|ch| !matches!(ch, '\r' | '\n'));
    serde_json::value::RawValue::from_string(json)
}

/// A rename publishes the entire transaction, even if the directory flush
/// subsequently fails. The live index must reflect that distinction.
#[derive(Debug)]
pub(crate) enum WriteFailure {
    BeforeRename {
        path: PathBuf,
        source: std::io::Error,
    },
    AfterRename(std::io::Error),
}

pub(crate) fn replace_file(
    tmp: &Path,
    final_path: &Path,
    directory: &Path,
    body: &[u8],
    fsync: FsyncPolicy,
) -> Result<(), WriteFailure> {
    // Only remove temporary files created by this attempt.
    let staging_error = |source| WriteFailure::BeforeRename {
        path: tmp.to_owned(),
        source,
    };
    let mut file = File::create_new(tmp).map_err(staging_error)?;
    let staged = file.write_all(body).and_then(|()| match fsync {
        FsyncPolicy::Full => file.sync_all(),
        FsyncPolicy::None => Ok(()),
    });
    drop(file);
    if let Err(error) = staged.map_err(staging_error).and_then(|()| {
        fs::rename(tmp, final_path).map_err(|source| WriteFailure::BeforeRename {
            path: final_path.to_owned(),
            source,
        })
    }) {
        let _ = fs::remove_file(tmp);
        return Err(error);
    }
    if matches!(fsync, FsyncPolicy::Full) {
        sync_directory(directory).map_err(WriteFailure::AfterRename)?;
    }
    Ok(())
}
