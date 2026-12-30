#![cfg(feature = "experimental-check")]

use std::sync::atomic::{AtomicBool, Ordering};

use eventcore_check::probe::{command, project};
use eventcore_types::{
    CommandError, CommandLogic, CommandStreams, Event, NewEvents, Projector, StreamDeclarations,
    StreamId, StreamPosition, StreamResolver,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Entry(StreamId, #[serde(deserialize_with = "decode")] u8);

fn decode<'de, D: serde::Deserializer<'de>>(input: D) -> Result<u8, D::Error> {
    match u8::deserialize(input)? {
        0 => Err(serde::de::Error::custom("unreadable entry")),
        255 => Ok(4),
        value => Ok(value),
    }
}

impl Event for Entry {
    fn stream_id(&self) -> &StreamId {
        &self.0
    }
    fn event_type_name() -> &'static str {
        "entry"
    }
}

fn id(name: &str) -> StreamId {
    StreamId::try_new(name.to_owned()).expect("valid fixture stream")
}

fn history() -> Vec<Entry> {
    vec![
        Entry(id("related"), 1),
        Entry(id("main"), 2),
        Entry(id("other"), 3),
        Entry(id("main"), 4),
    ]
}

#[derive(Debug, thiserror::Error)]
#[error("closed")]
struct Closed;

#[derive(Default)]
struct Run {
    declared: AtomicBool,
    events: Vec<Entry>,
}

impl CommandStreams for Run {
    fn stream_declarations(&self) -> StreamDeclarations {
        assert!(!self.declared.swap(true, Ordering::Relaxed));
        StreamDeclarations::single(id("main"))
            .with_participant(id("empty"))
            .expect("distinct streams")
    }
}

impl StreamResolver<Vec<u8>> for Run {
    fn discover_related_streams(&self, state: &Vec<u8>) -> Vec<StreamId> {
        if state.contains(&2) {
            vec![id("related")]
        } else {
            vec![]
        }
    }
}

impl CommandLogic for Run {
    type Event = Entry;
    type State = Vec<u8>;

    fn stream_resolver(&self) -> Option<&(dyn StreamResolver<Self::State> + Sync)> {
        Some(self)
    }

    fn apply(&self, mut state: Self::State, event: &Entry) -> Self::State {
        state.push(event.1);
        state
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Entry>, CommandError> {
        if state.is_empty() {
            return Err(CommandError::business_rule_violated(Closed));
        }
        assert_eq!(state, [2, 4, 1]);
        Ok(self.events.clone().into())
    }
}

#[tokio::test]
async fn command_records_declarations_reads_and_apply_order_but_returns_commits_in_log_order() {
    // Given interleaved writes across declared and discovered streams
    let events = vec![
        Entry(id("related"), 5),
        Entry(id("main"), 6),
        Entry(id("related"), 7),
    ];
    let run = Run {
        events: events.clone(),
        ..Run::default()
    };
    // When executed against interleaved history
    let observed = command(run, history()).await.unwrap();
    // Then the fold groups by stream but the delta preserves append order
    assert_eq!(observed.trace.declared, [id("main"), id("empty")]);
    assert_eq!(
        observed.trace.reads,
        [id("main"), id("empty"), id("related")]
    );
    assert_eq!(observed.trace.applied, [1, 3, 0]);
    assert_eq!(observed.result.unwrap(), events);
}

#[tokio::test]
async fn no_op_does_not_return_history() {
    // Given a successful command emitting nothing
    let run = Run::default();
    // When history is nonempty
    let observed = command(run, history()).await.unwrap();
    // Then the delta is empty
    assert!(observed.result.unwrap().is_empty());
}

#[tokio::test]
async fn business_rejection_keeps_its_type_and_empty_stream_reads() {
    // Given a command requiring history
    let run = Run::default();
    // When neither declared stream has events
    let observed = command(run, vec![]).await.unwrap();
    // Then the rejection is an observed domain outcome
    assert_eq!(observed.trace.reads, [id("main"), id("empty")]);
    assert!(observed.trace.applied.is_empty());
    assert!(
        matches!(observed.result, Err(CommandError::BusinessRuleViolation(e)) if e.is::<Closed>())
    );
}

#[tokio::test]
async fn undeclared_write_is_a_run_failure() {
    // Given a write outside the command's read set
    let run = Run {
        events: vec![Entry(id("other"), 8)],
        ..Run::default()
    };
    // When the store rejects it
    let failure = command(run, history()).await.unwrap_err();
    // Then the failure does not disclose the undeclared stream identifier
    assert_eq!(failure, "command execution failed");
}

#[tokio::test]
async fn unreadable_history_fails_before_command_execution() {
    // Given a record that the typed stream can clone but the log cannot decode
    let given = vec![Entry(id("main"), 0)];
    // When probing a command that would reject an empty history
    let failure = command(Run::default(), given).await.unwrap_err();
    // Then neither a typed fold nor a rejection hides the missing record
    assert_eq!(failure, "expected 1 events, reader returned 0");
}

#[tokio::test]
async fn unreadable_committed_event_is_not_a_no_op() {
    // Given an event that serializes but cannot be read back
    let run = Run {
        events: vec![Entry(id("main"), 0)],
        ..Run::default()
    };
    // When the global reader omits the committed record
    let failure = command(run, history()).await.unwrap_err();
    // Then the probe reports the incomplete read
    assert!(
        failure.contains("expected 5 events, reader returned 4"),
        "{failure}"
    );
}

#[tokio::test]
async fn changed_but_decodable_history_fails_before_fold_or_projection() {
    // Given a final event that decodes to 4 instead of 255
    let mut given = history();
    given[3].1 = 255;
    // When either probe reads the history
    let command_error = command(Run::default(), given.clone()).await.unwrap_err();
    let projection_error = project(Replay { fail_at: Some(1) }, given)
        .await
        .unwrap_err();
    // Then even an earlier projector failure cannot mask the changed event
    assert_eq!(command_error, "event 3 changed during persistence");
    assert_eq!(projection_error, command_error);
}

#[tokio::test]
async fn changed_but_decodable_commit_fails_in_global_order() {
    // Given a lossy write after a valid write to another stream
    let run = Run {
        events: vec![Entry(id("related"), 5), Entry(id("main"), 255)],
        ..Run::default()
    };
    // When both commits decode successfully
    let failure = command(run, history()).await.unwrap_err();
    // Then the probe identifies the changed record without exposing its payload
    assert_eq!(failure, "event 5 changed during persistence");
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Transient(StreamId, #[serde(skip)] bool);

impl Event for Transient {
    fn stream_id(&self) -> &StreamId {
        &self.0
    }

    fn event_type_name() -> &'static str {
        "transient"
    }
}

struct CheckDefault;

impl CommandStreams for CheckDefault {
    fn stream_declarations(&self) -> StreamDeclarations {
        StreamDeclarations::single(id("main"))
    }
}

impl CommandLogic for CheckDefault {
    type Event = Transient;
    type State = Option<bool>;

    fn apply(&self, _: Self::State, event: &Transient) -> Self::State {
        Some(event.1)
    }

    fn handle(&self, state: Self::State) -> Result<NewEvents<Transient>, CommandError> {
        assert_eq!(state, Some(false));
        Ok(vec![Transient(id("main"), true)].into())
    }
}

#[tokio::test]
async fn skipped_fields_use_decoded_defaults_in_both_fold_and_delta() {
    // Given a field that is invisible to logical JSON comparison
    let given = vec![Transient(id("main"), true)];
    // When the command checks the decoded default and emits another transient value
    let observed = command(CheckDefault, given).await.unwrap();
    // Then the delta also contains the decoded default, not the typed write
    assert!(matches!(
        observed.result.unwrap().as_slice(),
        [Transient(_, false)]
    ));
}

struct Replay {
    fail_at: Option<u8>,
}

impl Projector for Replay {
    type Event = Entry;
    type Context = Vec<(Entry, StreamPosition)>;
    type Error = &'static str;

    fn name(&self) -> &str {
        "replay"
    }
    fn apply(
        &mut self,
        event: Entry,
        position: StreamPosition,
        ctx: &mut Self::Context,
    ) -> Result<(), Self::Error> {
        if self.fail_at == Some(event.1) {
            return Err("broken projection");
        }
        ctx.push((event, position));
        Ok(())
    }
}

#[tokio::test]
async fn projection_receives_global_order_and_reader_positions() {
    // Given events spanning three streams
    let given = history();
    // When replayed into a new context
    let observed = project(Replay { fail_at: None }, given.clone())
        .await
        .unwrap();
    // Then each event has its own position in global order
    assert!(observed.trace.declared.is_empty());
    assert!(observed.trace.reads.is_empty());
    assert_eq!(observed.trace.applied, [0, 1, 2, 3]);
    let (events, positions): (Vec<_>, Vec<_>) = observed.result.into_iter().unzip();
    assert_eq!(events, given);
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[tokio::test]
async fn projector_failure_is_not_skipped() {
    // Given a projector failing midway
    let replay = Replay { fail_at: Some(2) };
    // When replayed
    let failure = project(replay, history()).await.unwrap_err();
    // Then the index is retained but the projector name and error text are not
    assert_eq!(failure, "projector failed at event 1");
}
