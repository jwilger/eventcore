//! Experimental checks of an EventCore application against worked examples,
//! run offline in tests.
//!
//! `eventcore-check` answers one question about code you have already written:
//! given this history and this command, do the real command, projector or
//! automation produce this result? It does so for the bindings you register
//! and no others, on a fresh in-memory store, with nothing discovered
//! automatically and nothing installed in production code. With the
//! `experimental-teml` feature it also reads a written event model in the TEML
//! format, checks the model's Given/When/Then scenarios for structural gaps,
//! compares the model with the bound code, and runs every scenario.
//!
//! Application authors depend on it from `[dev-dependencies]`, or install the
//! `eventcore-check` program to check a model file without any Rust code.
//!
//! # Experimental
//!
//! Everything in this crate is experimental. It sits behind feature flags
//! whose names start with `experimental-`, it is outside EventCore's semantic
//! versioning guarantee, and any item may change or be removed without a
//! major version bump. Pin the exact version:
//!
//! ```toml
//! [dev-dependencies]
//! eventcore-check = { version = "=3.1.0", features = ["experimental-teml"] }
//! schemars = "1.2"
//! ```
//!
//! # Feature flags
//!
//! The crate has no default features, and without one of these it is empty.
//!
//! | Feature | Also enables | Adds |
//! | --- | --- | --- |
//! | `experimental-check` | | [`Application`](struct.Application.html), [`Binding`](struct.Binding.html), [`Scope`](struct.Scope.html), the example and result types in the crate root, and [`probe`](probe/index.html) |
//! | `experimental-teml` | `experimental-check` | The [`teml`](teml/index.html) module, which reads TEML documents, and the `eventcore-check` command-line program |
//!
//! # Example
//!
//! A binding ties a command type and its refusal type to the name of the slice
//! they implement, within a [`Scope`](struct.Scope.html) that says what the command is allowed to
//! read and commit. [`Application::run`](struct.Application.html#method.run) then executes one [`Example`](struct.Example.html) against
//! the real command. The command here acquires a copy of a book for a library
//! and refuses to acquire the same copy twice.
//!
//! ```
//! use eventcore_check::{Application, Binding, Example, Fact, Outcome, Scope};
//! use eventcore_types::{
//!     CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamId,
//! };
//! use schemars::JsonSchema;
//! use serde::{Deserialize, Serialize};
//! use serde_json::json;
//!
//! // The event type is an externally tagged enum with a JSON Schema.
//! #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
//! enum LibraryEvent {
//!     CopyAcquired {
//!         #[schemars(with = "String")]
//!         copy: StreamId,
//!         title: String,
//!     },
//! }
//!
//! impl Event for LibraryEvent {
//!     fn stream_id(&self) -> &StreamId {
//!         match self {
//!             LibraryEvent::CopyAcquired { copy, .. } => copy,
//!         }
//!     }
//!
//!     fn event_type_name() -> &'static str {
//!         "LibraryEvent"
//!     }
//! }
//!
//! // The command is built from the When of an example, so it is deserializable.
//! #[derive(Deserialize, JsonSchema)]
//! struct AcquireCopy {
//!     #[schemars(with = "String")]
//!     copy: StreamId,
//!     title: String,
//! }
//!
//! impl CommandStreams for AcquireCopy {
//!     fn stream_declarations(&self) -> StreamDeclarations {
//!         StreamDeclarations::single(self.copy.clone())
//!     }
//! }
//!
//! // The command's refusals are one enum, recognized by type.
//! #[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
//! enum AcquireCopyError {
//!     #[error("this copy is already in the library")]
//!     CopyAlreadyAcquired,
//! }
//!
//! impl CommandLogic for AcquireCopy {
//!     type Event = LibraryEvent;
//!     type State = bool;
//!
//!     fn apply(&self, _already_acquired: bool, _event: &LibraryEvent) -> bool {
//!         true
//!     }
//!
//!     fn handle(&self, already_acquired: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
//!         if already_acquired {
//!             return Err(CommandError::business_rule_violated(
//!                 AcquireCopyError::CopyAlreadyAcquired,
//!             ));
//!         }
//!         Ok(vec![LibraryEvent::CopyAcquired {
//!             copy: self.copy.clone(),
//!             title: self.title.clone(),
//!         }]
//!         .into())
//!     }
//! }
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), String> {
//! let mut app = Application::default();
//! app.register(
//!     "AcquireCopy",
//!     Binding::command::<AcquireCopy, AcquireCopyError>(
//!         "AcquireCopy",
//!         Scope {
//!             history: ["CopyAcquired".into()].into(),
//!             outputs: ["CopyAcquired".into()].into(),
//!             sources: ["system:CirculationDesk".into()].into(),
//!             no_op: false,
//!         },
//!     )?,
//! )?;
//! assert_eq!(app.inspect(), []);
//!
//! let dune = json!({"copy": "copy-7", "title": "Dune"});
//! let acquire = Fact::new("AcquireCopy", dune.clone());
//!
//! // Given nothing, the copy is acquired.
//! let first = app
//!     .run(
//!         "AcquireCopy",
//!         Example {
//!             given: vec![],
//!             when: Some(acquire.clone()),
//!         },
//!     )
//!     .await?;
//! assert_eq!(
//!     first.outcome,
//!     Outcome::Success(vec![Fact::new("CopyAcquired", dune.clone())])
//! );
//!
//! // Given that the copy was acquired, acquiring it again is refused.
//! let second = app
//!     .run(
//!         "AcquireCopy",
//!         Example {
//!             given: vec![Fact::new("CopyAcquired", dune)],
//!             when: Some(acquire),
//!         },
//!     )
//!     .await?;
//! assert_eq!(
//!     second.outcome,
//!     Outcome::Rejected(Fact::new("CopyAlreadyAcquired", json!({})))
//! );
//! assert_eq!(second.trace.applied, [0]);
//! # Ok(())
//! # }
//! ```
//!
//! # Map of the crate
//!
//! | Item | Role |
//! | --- | --- |
//! | [`Binding`](struct.Binding.html) | One command, view or automation made inspectable and runnable. Its constructors state what the bound Rust types must provide. |
//! | [`Scope`](struct.Scope.html) | What a binding may read, produce and be triggered by. |
//! | [`Application`](struct.Application.html) | The set of bindings under check. [`Application::inspect`](struct.Application.html#method.inspect) audits how they connect and [`Application::run`](struct.Application.html#method.run) executes one example. |
//! | [`Example`](struct.Example.html), [`Fact`](struct.Fact.html), [`Outcome`](enum.Outcome.html) | The Given and When of an example, one named record, and a result. |
//! | [`Contract`](struct.Contract.html) | What the checker extracted from a binding's types and scope. |
//! | [`Execution`](struct.Execution.html), [`probe::Trace`](probe/struct.Trace.html) | A result together with the streams read and the Given events applied. |
//! | [`Finding`](struct.Finding.html) | One thing to review, with its location. Every check reports a list of these. |
//! | [`probe`](probe/index.html) | The functions underneath [`Application::run`](struct.Application.html#method.run), for typed commands and projectors that cannot be bound. |
//! | [`teml::Workflow`](teml/struct.Workflow.html) | A TEML document: design check, comparison with an [`Application`](struct.Application.html), and scenario run. |
//!
//! # What a result establishes
//!
//! A passing example shows that for those inputs the real code produced that
//! result, once, on a fresh in-memory store, with a single attempt. It says
//! nothing about other inputs, a production backend, concurrent writers and
//! retries, command-state snapshots, or how a projection is persisted. An
//! [`Application`](struct.Application.html) holds only the bindings registered with it, so a route that
//! was not registered is not checked. [`teml`](teml/index.html) documents what the TEML checks
//! add and what they leave open.
//!
//! Bindings run the real constructors, command logic, projectors and
//! selectors. Nothing is sandboxed: if that code opens a connection or calls a
//! service, it does so during the check.
//!
//! # Tracked limits
//!
//! - A finding cannot be acknowledged, so a model with one legitimately
//!   computed value reports it on every run
//!   ([#110](https://github.com/jwilger/eventcore/issues/110)).
//! - Every variant of a bound refusal type counts as a refusal of that command
//!   and needs a scenario, so an error enum shared between commands cannot be
//!   bound without findings
//!   ([#111](https://github.com/jwilger/eventcore/issues/111)).
//! - The design check always reports a finding for a command with properties
//!   that is triggered by a screen
//!   ([#98](https://github.com/jwilger/eventcore/issues/98)).
//! - The design check never grounds an event that an automation slice lists,
//!   so a model with such a slice always reports a finding for it
//!   ([#134](https://github.com/jwilger/eventcore/issues/134)).
//! - The command-line program treats `--help` and `--version` as a file name
//!   ([#97](https://github.com/jwilger/eventcore/issues/97)).
//!
//! # Guide
//!
//! - [What experimental means](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/overview.md)
//! - [Checking scenarios with eventcore-check](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/eventcore-check.md)

#![cfg(feature = "experimental-check")]

mod application;
pub mod probe;
mod shape;

pub use application::{Application, Binding, Contract, Execution};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// The properties of one record: each property name mapped to its type name.
///
/// Type names are the TEML short forms: `s` (string), `bool`, `int`, `date`,
/// `dt` (date-time) and `g` (UUID). A `[]` suffix marks a list and a trailing
/// `?` marks a property that may be absent or null, so `s[]?` is an optional
/// list of strings. Every Rust integer type is reported as `int`.
pub type Fields = BTreeMap<String, String>;
/// A set of named records: each event, command, refusal or view name mapped to
/// its [`Fields`].
pub type Messages = BTreeMap<String, Fields>;

/// One named record: an event, a command, a refusal or a view, as it appears
/// in an example.
///
/// A fact is the checker's neutral form of a value that the application holds
/// as a Rust type. An event enum variant `CopyAcquired { copy, title }` is the
/// fact named `CopyAcquired` whose data is the JSON object of its fields. A
/// unit variant, such as a refusal without fields, has the empty object as its
/// data.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fact {
    /// The event, command, refusal or view name.
    pub name: String,
    /// The record's properties as a JSON object.
    pub data: Value,
}

impl Fact {
    /// Creates a fact from a name and a JSON object of properties.
    ///
    /// Nothing is validated here. A binding checks the name and properties
    /// against its types when the fact is used.
    pub fn new(name: impl Into<String>, data: Value) -> Self {
        Self {
            name: name.into(),
            data,
        }
    }

    fn tagged(value: Value) -> Result<Self, String> {
        match value {
            Value::Object(map) if map.len() == 1 => {
                let (key, body) = map.into_iter().next().expect("one entry");
                Ok(Self::new(key, body))
            }
            _ => Err("expected one named instance".into()),
        }
    }
}

/// The result of one example: what was produced, or the refusal.
///
/// A store failure, a decoding failure or any other error that is not a
/// refusal is never an `Outcome`. [`Application::run`] returns those as `Err`.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The run succeeded. For a command these are the events it committed, in
    /// order, and an empty list means it succeeded and committed nothing. For a
    /// view it is the single view record, and for an automation the commands it
    /// selected, in order.
    Success(Vec<Fact>),
    /// The command refused. The fact is named after the variant of the bound
    /// refusal type and carries that variant's fields, if it has any.
    Rejected(Fact),
}

/// The input of one example: the history, and the command if there is one.
///
/// The Given may contain events the code under check must not read, such as
/// another member's history, to show that they are left alone. A run reports
/// which Given events reached `apply` in [`probe::Trace::applied`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Example {
    /// The events already recorded, oldest first. Each is appended to the stream
    /// its `Event::stream_id` names.
    pub given: Vec<Fact>,
    /// The command to execute. Its name is the command name given to
    /// [`Binding::command`], which may differ from the slice name the binding
    /// is registered under. `None` for a view or an automation, which have no
    /// command.
    pub when: Option<Fact>,
}

/// Which of the three kinds of slice a binding or a TEML slice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A command that commits events. Created by [`Binding::command`] and
    /// [`Binding::command_from`].
    Change,
    /// A read model queried for one record. Created by [`Binding::view`].
    View,
    /// A projector followed by a selection of commands to issue. Created by
    /// [`Binding::automation`].
    Automation,
}

/// What a binding is permitted to read, produce and be triggered by.
///
/// Write the scope from the implementation, independently of the examples. A
/// run fails when the code steps outside it, and
/// [`teml::Workflow::compare`](teml/struct.Workflow.html#method.compare)
/// reports where it differs from the model. The
/// scope limits what may happen. It does not show that every branch of the
/// code uses what the scope allows.
///
/// Every name in `history` and `outputs` must be a variant of the bound type,
/// or the `Binding` constructor returns an error.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// Names of the events allowed to reach `apply`, including events it
    /// receives and ignores. A Given may hold other events, and the run fails
    /// only if one of them reaches `apply`.
    pub history: BTreeSet<String>,
    /// Names of the events a command may commit, or of the commands an
    /// automation may select.
    pub outputs: BTreeSet<String>,
    /// Who may trigger the binding, each written as `system:Name`,
    /// `screen:Name` or `automation:Name`. Unused by a view.
    pub sources: BTreeSet<String>,
    /// Whether succeeding without committing or selecting anything is
    /// permitted. When `false`, an empty successful result fails the run.
    pub no_op: bool,
}

/// One thing a check asks a person to review.
///
/// A finding reports what the check saw in a model or a set of bindings. Many
/// are questions: the checker cannot tell a mistake from a value the
/// implementation legitimately computes. The message texts are not a stable
/// interface, so tests should compare the number of findings or their
/// locations and not match on wording.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    /// Where the finding applies: a binding name, or a location in a TEML
    /// document such as `<root>:slices.LendCopy.specs[0] scenario name`.
    pub at: String,
    /// What was found, in words.
    pub message: String,
}

impl Finding {
    fn new(at: &str, message: impl Into<String>) -> Self {
        Self {
            at: at.into(),
            message: message.into(),
        }
    }
}

#[cfg(feature = "experimental-teml")]
mod input;
#[cfg(feature = "experimental-teml")]
pub mod teml;

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::Fact;

    #[test]
    fn a_tagged_fact_requires_exactly_one_name() {
        for value in [json!({}), json!({"Started": {}, "Stopped": {}})] {
            assert_eq!(
                Fact::tagged(value).unwrap_err(),
                "expected one named instance"
            );
        }
        assert_eq!(
            Fact::tagged(json!({"Started": {"priority": 3}})).unwrap(),
            Fact::new("Started", json!({"priority": 3}))
        );
    }
}
