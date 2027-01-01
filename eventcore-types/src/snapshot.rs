use std::collections::HashMap;

use nutype::nutype;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{StreamId, StreamVersion};

/// The key under which a command-state snapshot is stored.
///
/// A command returns one from
/// [`CommandLogic::command_state_snapshot_id`](crate::CommandLogic::command_state_snapshot_id)
/// to opt into snapshots. Executions that return equal IDs share one
/// snapshot, so the ID has to name everything that shapes the state: the
/// command, the streams it reads, any other field its fold consults, and a
/// version of the state's serialized shape. That method's documentation gives
/// the full rule.
///
/// `CommandStateSnapshotId::try_new` trims leading and trailing whitespace
/// and rejects a value that is then empty or longer than 255 characters. The
/// text is available through `Display`, `AsRef<str>` and `into_inner`.
///
/// # Examples
///
/// ```
/// use eventcore_types::CommandStateSnapshotId;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let id = CommandStateSnapshotId::try_new("reserve-copy/v1/copy-0042")?;
/// assert_eq!(id.as_ref(), "reserve-copy/v1/copy-0042");
///
/// // A key that is too long is rejected. A command can fall back to a full
/// // fold by returning `None` in that case.
/// assert!(CommandStateSnapshotId::try_new("x".repeat(256)).is_err());
/// # Ok(())
/// # }
/// ```
#[nutype(
    sanitize(trim),
    validate(not_empty, len_char_max = 255),
    derive(
        Debug,
        Clone,
        PartialEq,
        Eq,
        Hash,
        Into,
        AsRef,
        Deref,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct CommandStateSnapshotId(String);

/// A stored copy of one command's state, with the version of each stream the
/// state covers.
///
/// The executor builds snapshots for commands that opt in, and an
/// [`EventStore`](crate::EventStore) that supports them stores each one under
/// its [`CommandStateSnapshotId`] and returns it unchanged while the covered
/// events remain the same and in the same order. On a later
/// execution the executor restores the state and reads each stream only after
/// the recorded version. A snapshot is a cache of a fold: the events remain
/// the record. A missing snapshot, undecodable state or checkpoint, or
/// inconsistent checkpoint versions cost one full fold. Operational storage
/// errors still fail the command.
///
/// The type serializes with serde so that a backend can store it as JSON.
/// Application code has no reason to construct or inspect one. The guide
/// chapter
/// [Command-state snapshots](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/concepts/snapshots.md)
/// explains how the parts are used.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandStateSnapshot {
    /// The command state after every stream was folded, as produced by
    /// [`CommandLogic::serialize_command_state_snapshot`](crate::CommandLogic::serialize_command_state_snapshot).
    pub state: Value,
    /// For every stream that was read, the number of its events folded into
    /// `state`.
    pub stream_versions: HashMap<StreamId, StreamVersion>,
    /// The state as it stood after each stream, in the order the streams were
    /// folded.
    ///
    /// State is folded one stream after another. When an earlier stream has
    /// gained events, they cannot be applied on top of the final state,
    /// because a full fold would have applied them before the later streams.
    /// The executor instead resumes from the checkpoint of the first stream
    /// that changed and folds the streams after it again in full. A snapshot
    /// deserialized from JSON without this field gets an empty list, and the
    /// executor treats such a snapshot as absent and folds in full.
    #[serde(default)]
    pub replay_checkpoints: Vec<CommandStateReplayCheckpoint>,
}

/// The command state at the point where one stream had just been folded,
/// kept inside a [`CommandStateSnapshot`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandStateReplayCheckpoint {
    /// The stream whose events were folded last.
    pub stream_id: StreamId,
    /// The serialized command state after that stream and all streams before
    /// it.
    pub state: Value,
    /// The versions of the streams folded so far, this one included. Each
    /// version must match the same stream in the final snapshot, and no
    /// later stream may appear here.
    pub stream_versions: HashMap<StreamId, StreamVersion>,
}

impl CommandStateSnapshot {
    /// Creates a snapshot of `state` that covers `stream_versions`, with no
    /// replay checkpoints.
    pub fn new(state: Value, stream_versions: HashMap<StreamId, StreamVersion>) -> Self {
        Self {
            state,
            stream_versions,
            replay_checkpoints: Vec::new(),
        }
    }

    /// Returns the snapshot with `replay_checkpoints` in place of any it
    /// already had.
    pub fn with_replay_checkpoints(
        mut self,
        replay_checkpoints: Vec<CommandStateReplayCheckpoint>,
    ) -> Self {
        self.replay_checkpoints = replay_checkpoints;
        self
    }

    /// Returns whether this snapshot is at least as recent as `other` for
    /// every stream `other` lists.
    ///
    /// The result is `true` when each stream in `other.stream_versions` is
    /// also in this snapshot at an equal or higher version. Streams that only
    /// this snapshot lists are ignored, so a snapshot covers itself and any
    /// snapshot with no streams. A backend calls this in
    /// [`EventStore::save_command_state_snapshot`](crate::EventStore::save_command_state_snapshot)
    /// and replaces a stored snapshot only when the new one covers it, which
    /// keeps an attempt that read older history from undoing a newer
    /// snapshot.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::HashMap;
    ///
    /// use eventcore_types::{CommandStateSnapshot, StreamId, StreamVersion};
    /// use serde_json::json;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let copy = StreamId::try_new("copy-0042")?;
    /// let at = |version| {
    ///     CommandStateSnapshot::new(
    ///         json!({ "on_shelf": true }),
    ///         HashMap::from([(copy.clone(), StreamVersion::new(version))]),
    ///     )
    /// };
    ///
    /// assert!(at(120).covers(&at(100)));
    /// assert!(at(100).covers(&at(100)));
    /// assert!(!at(100).covers(&at(120)));
    ///
    /// // A snapshot of other streams covers nothing this one lists.
    /// let unrelated = CommandStateSnapshot::new(json!(null), HashMap::new());
    /// assert!(!unrelated.covers(&at(100)));
    /// # Ok(())
    /// # }
    /// ```
    pub fn covers(&self, other: &Self) -> bool {
        other.stream_versions.iter().all(|(stream_id, version)| {
            self.stream_versions
                .get(stream_id)
                .is_some_and(|current| current >= version)
        })
    }
}
