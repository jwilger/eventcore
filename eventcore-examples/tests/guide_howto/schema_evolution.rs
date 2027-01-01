//! Examples for `how-to/schema-evolution.md`.
//!
//! Each submodule is the same event type at a different point in the life of
//! the codebase. All of them keep the enum name `LibraryEvent`; the tests write
//! with one and read with another, which is what a deployment does.

use eventcore::sqlite::SqliteEventStore;
use eventcore::{CommandError, RetryPolicy, collect_events, execute};
use eventcore_memory::InMemoryEventStore;
use eventcore_types::{EventStore, EventStoreError, StreamVersion, StreamWrites};

use crate::support::{recorded, stream};

/// The events as first shipped.
mod v1 {
    use eventcore::{Command, CommandError, CommandLogic, Event, NewEvents, StreamId, require};
    use serde::{Deserialize, Serialize};

    // ANCHOR: v1_event
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) enum LibraryEvent {
        CopyAcquired { copy: StreamId, title: String },
    }

    impl Event for LibraryEvent {
        fn stream_id(&self) -> &StreamId {
            match self {
                LibraryEvent::CopyAcquired { copy, .. } => copy,
            }
        }

        fn event_type_name() -> &'static str {
            "LibraryEvent"
        }
    }
    // ANCHOR_END: v1_event

    #[derive(Command)]
    pub(crate) struct AcquireCopy {
        #[stream]
        pub(crate) copy: StreamId,
        pub(crate) title: String,
    }

    impl CommandLogic for AcquireCopy {
        type Event = LibraryEvent;
        type State = bool;

        fn apply(&self, _acquired: Self::State, _event: &Self::Event) -> Self::State {
            true
        }

        fn handle(&self, acquired: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
            require!(!acquired, "this copy is already in the library");
            Ok(vec![LibraryEvent::CopyAcquired {
                copy: self.copy.clone(),
                title: self.title.clone(),
            }]
            .into())
        }
    }
}

/// The next release: one field added to an existing variant, one new variant.
mod v2 {
    use eventcore::{Command, CommandError, CommandLogic, Event, NewEvents, StreamId, require};
    use serde::{Deserialize, Serialize};

    // ANCHOR: v2_event
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) enum LibraryEvent {
        CopyAcquired {
            copy: StreamId,
            title: String,
            /// Added in the second release. Events stored before then have no
            /// such key, so serde fills in `None`.
            #[serde(default)]
            shelf_mark: Option<String>,
        },
        /// Added in the second release.
        CopyWithdrawn { copy: StreamId },
    }
    // ANCHOR_END: v2_event

    impl Event for LibraryEvent {
        fn stream_id(&self) -> &StreamId {
            match self {
                LibraryEvent::CopyAcquired { copy, .. } | LibraryEvent::CopyWithdrawn { copy } => {
                    copy
                }
            }
        }

        fn event_type_name() -> &'static str {
            "LibraryEvent"
        }
    }

    #[derive(Command)]
    pub(crate) struct WithdrawCopy {
        #[stream]
        pub(crate) copy: StreamId,
    }

    #[derive(Debug, Default)]
    pub(crate) struct CopyState {
        acquired: bool,
        withdrawn: bool,
    }

    impl CommandLogic for WithdrawCopy {
        type Event = LibraryEvent;
        type State = CopyState;

        fn apply(&self, mut state: Self::State, event: &Self::Event) -> Self::State {
            match event {
                LibraryEvent::CopyAcquired { .. } => state.acquired = true,
                LibraryEvent::CopyWithdrawn { .. } => state.withdrawn = true,
            }
            state
        }

        fn handle(&self, state: Self::State) -> Result<NewEvents<Self::Event>, CommandError> {
            require!(state.acquired, "the library does not own this copy");
            require!(!state.withdrawn, "the copy was already withdrawn");
            Ok(vec![LibraryEvent::CopyWithdrawn {
                copy: self.copy.clone(),
            }]
            .into())
        }
    }
}

/// The v1 type moved to a new home, and `event_type_name` changed with it.
mod renamed {
    use eventcore::{Event, StreamId};
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) enum LibraryEvent {
        CopyAcquired { copy: StreamId, title: String },
    }

    impl Event for LibraryEvent {
        fn stream_id(&self) -> &StreamId {
            match self {
                LibraryEvent::CopyAcquired { copy, .. } => copy,
            }
        }

        fn event_type_name() -> &'static str {
            "CatalogEvent"
        }
    }
}

/// Renaming in Rust without renaming in storage.
mod v3 {
    use eventcore::StreamId;
    use serde::{Deserialize, Serialize};

    // ANCHOR: v3_event
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub(crate) enum LibraryEvent {
        /// Called `CopyAcquired` in storage, and in Rust until this release.
        #[serde(rename = "CopyAcquired")]
        CopyCatalogued {
            copy: StreamId,
            /// Stored as `title` by earlier releases and as `display_title`
            /// from this release on. Both keys are read.
            #[serde(alias = "title")]
            display_title: String,
        },
    }
    // ANCHOR_END: v3_event
}

async fn sqlite_store() -> SqliteEventStore {
    let store = SqliteEventStore::in_memory().expect("open in-memory SQLite");
    store.migrate().await.expect("create EventCore tables");
    store
}

#[tokio::test]
async fn an_event_is_stored_as_its_serde_json_form() {
    // Given: an event as the first release defines it
    let event = v1::LibraryEvent::CopyAcquired {
        copy: stream("copy-7"),
        title: "Dune".to_string(),
    };

    // When: it is serialized the way `StreamWrites::append` serializes it
    let stored = serde_json::to_string(&event).expect("event serializes");

    // Then: the variant name is the outer key and the fields are its object
    assert_eq!(
        stored,
        r#"{"CopyAcquired":{"copy":"copy-7","title":"Dune"}}"#
    );
}

#[tokio::test]
async fn events_stored_before_an_additive_change_still_read() {
    // Given: a copy acquired by the first release
    let store = sqlite_store().await;
    let copy = stream("copy-7");
    let _ = execute(
        &store,
        v1::AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("first release acquires the copy");

    // When: the second release runs a command that folds that stream
    // ANCHOR: additive_read
    let withdrawn = execute(
        &store,
        v2::WithdrawCopy { copy: copy.clone() },
        RetryPolicy::new(),
    )
    .await;
    // ANCHOR_END: additive_read

    // Then: the old event deserializes into the new type and the command commits
    assert!(withdrawn.is_ok(), "expected success, got {withdrawn:?}");

    // And: a projector built on the new type sees the old event with the
    // default in the added field, followed by the new variant
    let seen: Vec<v2::LibraryEvent> = recorded(&store, "second-release")
        .await
        .expect("projection runs");
    assert_eq!(
        seen,
        vec![
            v2::LibraryEvent::CopyAcquired {
                copy: copy.clone(),
                title: "Dune".to_string(),
                shelf_mark: None,
            },
            v2::LibraryEvent::CopyWithdrawn { copy },
        ]
    );
}

#[tokio::test]
async fn an_unknown_variant_fails_commands_and_is_skipped_by_projectors() {
    // Given: a stream holding a variant the first release has never heard of,
    // as happens after removing a variant or rolling back a deployment
    let store = sqlite_store().await;
    let copy = stream("copy-7");
    let _ = execute(
        &store,
        v1::AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("copy acquired");
    let _ = execute(
        &store,
        v2::WithdrawCopy { copy: copy.clone() },
        RetryPolicy::new(),
    )
    .await
    .expect("copy withdrawn");

    // When: a command whose event type lacks that variant reads the stream
    // ANCHOR: unknown_variant_command
    let result = execute(
        &store,
        v1::AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await;

    assert!(matches!(
        result,
        Err(CommandError::EventStoreError(
            EventStoreError::DeserializationFailed { .. }
        ))
    ));
    // ANCHOR_END: unknown_variant_command

    // And when: a projector whose event type lacks that variant runs
    let seen: Vec<v1::LibraryEvent> = recorded(&store, "first-release")
        .await
        .expect("the projection reports success");

    // Then: it receives the events it can decode and no sign of the other
    assert_eq!(
        seen,
        vec![v1::LibraryEvent::CopyAcquired {
            copy,
            title: "Dune".to_string(),
        }]
    );
}

#[tokio::test]
async fn changing_event_type_name_hides_stored_events_from_projectors() {
    // Given: an event stored under the type name "LibraryEvent"
    let store = sqlite_store().await;
    let copy = stream("copy-7");
    let _ = execute(
        &store,
        v1::AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("copy acquired");

    // When: the same shape is read back under the type name "CatalogEvent"
    let by_stream = collect_events(
        store
            .read_stream::<renamed::LibraryEvent>(copy.clone())
            .await
            .expect("stream opens"),
    )
    .await
    .expect("events decode");
    let by_projection: Vec<renamed::LibraryEvent> = recorded(&store, "renamed-type")
        .await
        .expect("projection runs");

    // Then: stream reads, which commands use, ignore the type name
    assert_eq!(
        by_stream,
        vec![renamed::LibraryEvent::CopyAcquired {
            copy,
            title: "Dune".to_string(),
        }]
    );

    // And: projection reads filter on it, so the projector receives nothing
    assert!(by_projection.is_empty());
}

#[tokio::test]
async fn serde_attributes_rename_in_rust_without_renaming_in_storage() {
    // Given: JSON stored by the first release
    let stored = r#"{"CopyAcquired":{"copy":"copy-7","title":"Dune"}}"#;

    // When: it is read into a type whose variant and field were renamed in Rust
    let event: v3::LibraryEvent = serde_json::from_str(stored).expect("old JSON still reads");

    // Then: the old key is accepted through the alias
    assert_eq!(
        event,
        v3::LibraryEvent::CopyCatalogued {
            copy: stream("copy-7"),
            display_title: "Dune".to_string(),
        }
    );

    // And: new events keep the stored variant name and use the new field name
    assert_eq!(
        serde_json::to_string(&event).expect("event serializes"),
        r#"{"CopyAcquired":{"copy":"copy-7","display_title":"Dune"}}"#
    );
}

#[tokio::test]
async fn the_in_memory_store_does_not_replay_across_rust_types() {
    // Given: an event written to the in-memory store through the v1 type
    let store = InMemoryEventStore::new();
    let copy = stream("copy-7");
    let _ = execute(
        &store,
        v1::AcquireCopy {
            copy: copy.clone(),
            title: "Dune".to_string(),
        },
        RetryPolicy::new(),
    )
    .await
    .expect("copy acquired");

    // When: a command with the compatible v2 type reads that stream
    let result = execute(&store, v2::WithdrawCopy { copy }, RetryPolicy::new()).await;

    // Then: the read fails, because this store hands back the value it was
    // given and a v1 value is not a v2 value, whatever its JSON looks like
    assert!(matches!(
        result,
        Err(CommandError::EventStoreError(
            EventStoreError::DeserializationFailed { .. }
        ))
    ));
}

#[tokio::test]
async fn a_full_page_of_undecodable_events_stalls_a_projector() {
    // Given: one thousand stored events of a variant the first release lacks,
    // followed by one event it can decode
    let store = InMemoryEventStore::new();
    let withdrawn = stream("copy-7");
    let mut writes = StreamWrites::new()
        .register_stream(withdrawn.clone(), StreamVersion::new(0))
        .expect("stream registers");
    for _ in 0..1000 {
        writes = writes
            .append(v2::LibraryEvent::CopyWithdrawn {
                copy: withdrawn.clone(),
            })
            .expect("event appends");
    }
    let _ = store.append_events(writes).await.expect("batch commits");
    let acquired = stream("copy-8");
    let writes = StreamWrites::new()
        .register_stream(acquired.clone(), StreamVersion::new(0))
        .and_then(|writes| {
            writes.append(v2::LibraryEvent::CopyAcquired {
                copy: acquired,
                title: "Dune".to_string(),
                shelf_mark: None,
            })
        })
        .expect("event appends");
    let _ = store.append_events(writes).await.expect("event commits");

    // When: a projector built on the first release's type polls twice
    let first_poll: Vec<v1::LibraryEvent> = recorded(&store, "first-release")
        .await
        .expect("the projection reports success");
    let second_poll: Vec<v1::LibraryEvent> = recorded(&store, "first-release")
        .await
        .expect("the projection reports success");

    // Then: it never reaches the event it could have decoded. Each poll reads
    // the same page of one thousand, every event in it is dropped, and with
    // nothing applied the checkpoint has no reason to move.
    assert!(first_poll.is_empty());
    assert!(second_poll.is_empty());
}

// ANCHOR: fixture_test
#[test]
fn copy_acquired_as_the_first_release_stored_it_still_reads() {
    // Given: JSON copied from what the first release wrote
    let stored = r#"{"CopyAcquired":{"copy":"copy-7","title":"Dune"}}"#;

    // When: the current event type reads it
    let event: v2::LibraryEvent = serde_json::from_str(stored).expect("old JSON still reads");

    // Then: the fields it had are intact and the field it lacked is defaulted
    assert_eq!(
        event,
        v2::LibraryEvent::CopyAcquired {
            copy: stream("copy-7"),
            title: "Dune".to_string(),
            shelf_mark: None,
        }
    );
}
// ANCHOR_END: fixture_test
