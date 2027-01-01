//! Checks of a written event model in the TEML format, alone and against
//! bound code.
//!
//! TEML is a YAML format for event models, published at
//! [teml.org](https://teml.org/). A model's slices carry Given/When/Then
//! scenarios, and a [`Workflow`] is one such document, loaded and held
//! unchanged. It supports three separate checks, each giving a different kind
//! of evidence:
//!
//! | Check | Method | Needs | Asks whether |
//! | --- | --- | --- | --- |
//! | Design check | [`Workflow::check`], [`Workflow::check_exact_givens`], [`Workflow::design_report`] | The document | The examples hang together: each Given event is produced by some example, and each asserted value has a visible source. |
//! | Contract comparison | [`Workflow::compare`] | The document and an [`Application`](crate::Application) | The document's commands, events, refusals and triggers match what the bound code declares. |
//! | Scenario run | [`Workflow::run`], or [`Workflow::scenarios`] with your own adapter | The document and bound code | The real command or projector, given this history, produces this result. |
//!
//! None of the three runs another. A test that wants all three collects all
//! three results.
//!
//! This module, like the rest of the crate, is experimental and needs the
//! `experimental-teml` feature.
//!
//! # What is read
//!
//! The reader accepts TEML version beta-001: the document must declare
//! `apiVersion: teml.org/v-beta-001`. It reads `systems`, `screens`,
//! `automations`, `views`, `types`, `slices` and `include`, and ignores the
//! rest of the root file, including `metadata`. Within slices it also reads
//! the experimental EventCore extensions described below.
//! It is not a TEML validator, so run the official one as well.
//!
//! A slice with a `view` key is a view slice. Any other slice must list
//! `events`, and is an automation slice if its one trigger is an automation
//! and a change slice otherwise. Each event name may be produced by one slice
//! only. The kind fixes the shape of a scenario:
//!
//! | Kind | `when` | `then` |
//! | --- | --- | --- |
//! | Change | Required: one instance of the slice's command | The events committed, in order, or a single `- error: Name` for a refusal. `[]` means the command succeeded and committed nothing. |
//! | View | Not allowed | Exactly one instance of the view |
//! | Automation | Not allowed | The commands the automation selects, in order. `[]` means no work. |
//!
//! # Limits
//!
//! A document that breaks one of these limits is rejected by
//! [`Workflow::load`] and [`Workflow::parse`].
//!
//! | Limit | Value |
//! | --- | --- |
//! | Size of one file | 1 MiB |
//! | Total size of root and included files | 4 MiB |
//! | Number of files, including the root | 64 |
//! | YAML nesting depth | 32 |
//! | YAML nodes per file | 50,000 |
//! | YAML documents per file | 1 |
//! | Length of a name (slice, event, property, scenario) | 256 bytes, no control characters |
//!
//! YAML anchors, aliases, merge keys, custom tags and duplicate keys are
//! rejected.
//!
//! The design check reports at most 500 ordinary findings and lists at most
//! 500 sources. Two additional findings can appear together: one if findings
//! were omitted and one if the comparison budget ran out before analysis
//! finished.
//!
//! # Example
//!
//! The model below describes one slice of a lending library, bound to a
//! command as the [crate documentation](crate) shows. The test checks the
//! design, compares the model with the code, and runs both scenarios.
//!
//! ```
//! use eventcore_check::teml::Workflow;
//! # use eventcore_types::{
//! #     CommandError, CommandLogic, CommandStreams, Event, NewEvents, StreamDeclarations, StreamId,
//! # };
//! # use schemars::JsonSchema;
//! # use serde::{Deserialize, Serialize};
//! #
//! # #[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
//! # enum LibraryEvent {
//! #     CopyAcquired {
//! #         #[schemars(with = "String")]
//! #         copy: StreamId,
//! #         title: String,
//! #     },
//! # }
//! #
//! # impl Event for LibraryEvent {
//! #     fn stream_id(&self) -> &StreamId {
//! #         match self {
//! #             LibraryEvent::CopyAcquired { copy, .. } => copy,
//! #         }
//! #     }
//! #
//! #     fn event_type_name() -> &'static str {
//! #         "LibraryEvent"
//! #     }
//! # }
//! #
//! # #[derive(Deserialize, JsonSchema)]
//! # struct AcquireCopy {
//! #     #[schemars(with = "String")]
//! #     copy: StreamId,
//! #     title: String,
//! # }
//! #
//! # impl CommandStreams for AcquireCopy {
//! #     fn stream_declarations(&self) -> StreamDeclarations {
//! #         StreamDeclarations::single(self.copy.clone())
//! #     }
//! # }
//! #
//! # #[derive(Debug, thiserror::Error, Serialize, JsonSchema)]
//! # enum AcquireCopyError {
//! #     #[error("this copy is already in the library")]
//! #     CopyAlreadyAcquired,
//! # }
//! #
//! # impl CommandLogic for AcquireCopy {
//! #     type Event = LibraryEvent;
//! #     type State = bool;
//! #
//! #     fn apply(&self, _already_acquired: bool, _event: &LibraryEvent) -> bool {
//! #         true
//! #     }
//! #
//! #     fn handle(&self, already_acquired: bool) -> Result<NewEvents<LibraryEvent>, CommandError> {
//! #         if already_acquired {
//! #             return Err(CommandError::business_rule_violated(
//! #                 AcquireCopyError::CopyAlreadyAcquired,
//! #             ));
//! #         }
//! #         Ok(vec![LibraryEvent::CopyAcquired {
//! #             copy: self.copy.clone(),
//! #             title: self.title.clone(),
//! #         }]
//! #         .into())
//! #     }
//! # }
//! #
//! # fn library() -> Result<eventcore_check::Application, String> {
//! #     let mut app = eventcore_check::Application::default();
//! #     app.register(
//! #         "AcquireCopy",
//! #         eventcore_check::Binding::command::<AcquireCopy, AcquireCopyError>(
//! #             "AcquireCopy",
//! #             eventcore_check::Scope {
//! #                 history: ["CopyAcquired".into()].into(),
//! #                 outputs: ["CopyAcquired".into()].into(),
//! #                 sources: ["system:CirculationDesk".into()].into(),
//! #                 no_op: false,
//! #             },
//! #         )?,
//! #     )?;
//! #     Ok(app)
//! # }
//!
//! const MODEL: &str = "\
//! apiVersion: teml.org/v-beta-001
//! systems:
//!   - CirculationDesk
//! slices:
//!   - AcquireCopy:
//!       trigger: {system: CirculationDesk}
//!       command: {AcquireCopy: {copy: s, title: s}}
//!       events:
//!         - CopyAcquired: {copy: s, title: s}
//!       specs:
//!         - name: a new copy goes on the shelf
//!           given: []
//!           when: {AcquireCopy: {copy: copy-7, title: Dune}}
//!           then:
//!             - CopyAcquired: {copy: copy-7, title: Dune}
//!         - name: a copy cannot be acquired twice
//!           given:
//!             - CopyAcquired: {copy: copy-7, title: Dune}
//!           when: {AcquireCopy: {copy: copy-7, title: Dune}}
//!           then:
//!             - error: CopyAlreadyAcquired
//! ";
//!
//! // The revision the model's owners reviewed, as the command-line program
//! // printed it. Keep it where a change to the code cannot also change it.
//! const REVIEWED: &str = "9738fcfd6cacdaa0efe011703dec9a3e9e709c8faaeda48a0dd05c5046ed6ab5";
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), String> {
//! let app = library()?;
//! let workflow = Workflow::parse(MODEL)?;
//!
//! // Every asserted value has a source in the When, so there is nothing to ask.
//! assert_eq!(workflow.check(), []);
//! // The command, its event and its refusal match the document.
//! assert_eq!(workflow.compare(&app), []);
//! // Both scenarios pass against the real command.
//! let report = workflow.run(&app, REVIEWED).await?;
//! assert_eq!(report.findings, []);
//! assert_eq!((report.passed, report.total), (2, 2));
//! assert!(report.coverage.iter().all(|row| row.passed));
//! # Ok(())
//! # }
//! ```
//!
//! # What the checks establish
//!
//! The design check reasons about names, types and example values in the
//! document. Clean findings mean the examples are shaped consistently. They do
//! not show that a value comes from where the check found a match, that the
//! events of a Given can occur together or in that order, or that the rules
//! are the right rules.
//!
//! The contract comparison shows that the bound types and scopes agree with
//! the document. It trusts the scope you wrote and the schemas your derives
//! generated, and it sees only the bindings you registered.
//!
//! A scenario run shows that for those inputs the real code produced those
//! results, once, on a fresh in-memory store, with one attempt. An automation
//! scenario checks which commands were selected and does not run their
//! handlers. A view scenario replays a projector in memory and does not
//! exercise the read model's storage.
//!
//! # EventCore extensions
//!
//! - On each screen trigger, `x-eventcore-origins: {title: entered}` names
//!   the command fields that are `entered`, `observed` or `displayed`.
//!   Unspecified fields remain open questions on that screen.
//! - On a change slice, `x-eventcore-derived: {LoanOpened: {due: [today]}}`
//!   identifies When inputs for a computed event property. Each example
//!   asserting it must supply those inputs. This checks presence, not the formula.
//! - On an automation slice, `x-eventcore-handler` contains a unique `name`,
//!   change `specs` and optionally `x-eventcore-derived`. The handler inherits
//!   the command, trigger, events and view updates and has its own binding,
//!   examples and coverage. Grounding an event requires a grounded selection
//!   of the command and a grounded decision, not selection alone.
//!
//! The design check does not verify declarations against code. Compare and run
//! the model separately. For shared error types, use [`crate::Binding::with_rejections`]
//! to select the refusals each command must cover.
//!
//! [Checking scenarios with eventcore-check](https://github.com/jwilger/eventcore/blob/main/docs/guide/src/experimental/eventcore-check.md)
//! walks through a larger model and explains how to read the findings.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use crate::input::Source;
mod availability;
mod conformance;
mod design;
use crate::{Example, Fact, Fields, Kind, Messages, Outcome};
pub use conformance::{Coverage, Report};
pub use design::DesignReport;

type Names = BTreeSet<String>;
const PRIMITIVES: &[&str] = &["s", "bool", "int", "date", "dt", "g"];

/// One Given/When/Then scenario of a slice, for running through code you
/// supply.
///
/// [`Workflow::scenarios`] returns these for a command that cannot be bound
/// directly. Pass [`input`](Scenario::input) to your own adapter, which runs
/// the command and reports an [`Outcome`], and compare that with
/// [`check_outcome`](Scenario::check_outcome). The expected result is not
/// exposed, so an adapter cannot build its answer from it.
pub struct Scenario {
    at: String,
    example: Example,
    expected: Outcome,
}

impl Scenario {
    /// Returns where the scenario is in the document, for labelling a
    /// failure: the file, the slice, the zero-based index among the slice's
    /// scenarios, and the scenario's name.
    pub fn location(&self) -> &str {
        &self.at
    }

    /// Returns the scenario's Given and When exactly as written.
    ///
    /// Properties the document omits are absent here too. Nothing is filled
    /// in from the declared types.
    pub fn input(&self) -> &Example {
        &self.example
    }
}

impl std::fmt::Debug for Scenario {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scenario")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Slice {
    at: String,
    kind: Kind,
    /// Command issued by a trigger, or view queried by a reader.
    subject: String,
    command: Option<Fields>,
    events: Messages,
    triggers: Names,
    readers: Names,
    updates: BTreeMap<String, Option<Names>>,
    scenarios: Vec<Scenario>,
    origins: BTreeMap<String, BTreeMap<String, String>>,
    derived: BTreeMap<String, BTreeMap<String, Names>>,
    handler: Option<String>,
}

/// A TEML document loaded for checking, fixed to the exact bytes it was read
/// from.
///
/// Create one with [`Workflow::load`] from a file or [`Workflow::parse`] from
/// a string. A workflow is immutable, and its [`revision`](Workflow::revision)
/// identifies its content. The [module documentation](self) describes the
/// checks it supports and the limits on what it reads.
#[derive(Debug)]
pub struct Workflow {
    revision: String,
    slices: BTreeMap<String, Slice>,
    views: Messages,
    origins: Names,
    enums: BTreeMap<String, Names>,
    records: BTreeMap<String, (String, Fields)>,
    producers: BTreeMap<String, String>,
}

fn list<'a>(obj: &'a Value, key: &str) -> Result<&'a [Value], String> {
    match obj.get(key) {
        None => Ok(&[]),
        Some(Value::Array(values)) => Ok(values),
        _ => Err(format!("{key}: expected list")),
    }
}

fn identifier(name: &str) -> Result<&str, String> {
    if name.trim().is_empty() || name.len() > 256 || name.contains(char::is_control) {
        return Err("expected nonempty name (max 256 bytes, no control characters)".into());
    }
    Ok(name)
}

fn text(value: &Value) -> Result<&str, String> {
    identifier(value.as_str().ok_or("expected text")?)
}

fn named(value: &Value) -> Result<(&str, &Value), String> {
    let mut pairs = value
        .as_object()
        .ok_or("expected one named entry")?
        .iter()
        .filter(|(key, _)| !key.starts_with("x-"));
    let (name, data) = pairs.next().ok_or("empty entry")?;
    if pairs.next().is_some() {
        return Err("expected one named entry".into());
    }
    Ok((identifier(name)?, data))
}

fn fields(value: &Value) -> Result<Fields, String> {
    value
        .as_object()
        .ok_or("expected property map")?
        .iter()
        .map(|(key, value)| {
            let key = identifier(key)?;
            let ty = if value.is_object() {
                "<nested>"
            } else {
                text(value)?
            };
            Ok((key.to_owned(), ty.to_owned()))
        })
        .collect()
}

fn messages(obj: &Value, key: &str) -> Result<Messages, String> {
    let mut result = Messages::new();
    for entry in list(obj, key)? {
        let (name, data) = named(entry)?;
        if result.insert(name.into(), fields(data)?).is_some() {
            return Err(format!("duplicate {key}: {name}"));
        }
    }
    Ok(result)
}

fn references(value: Option<&Value>, reader: bool) -> Result<Names, String> {
    let mut result = Names::new();
    let Some(value) = value else {
        return Ok(result);
    };
    let values = match value {
        Value::Array(items) if reader || items.len() >= 2 => items.as_slice(),
        Value::Object(_) if !reader => std::slice::from_ref(value),
        _ => return Err("expected readBy list, trigger mapping or multiple triggers".into()),
    };
    for item in values {
        let mut refs = ["system", "screen", "automation"]
            .iter()
            .filter_map(|kind| item.get(kind).map(|v| (*kind, v)));
        let (kind, name) = refs.next().ok_or("missing trigger or reader kind")?;
        if (reader || kind != "screen") && item.get("x-eventcore-origins").is_some() {
            return Err("x-eventcore-origins requires a screen trigger".into());
        }
        if reader && kind == "system" {
            return Err("a system cannot read a view".into());
        }
        if kind != "screen" && item.get("wireframe").is_some() {
            return Err("wireframes require a screen".into());
        }
        let unique = result.insert(format!("{kind}:{}", text(name)?));
        if refs.next().is_some() || (!reader && !unique) {
            return Err("ambiguous trigger or reader".into());
        }
    }
    Ok(result)
}

fn fact(value: &Value) -> Result<Fact, String> {
    let (name, data) = named(value)?;
    if !data.is_object() {
        return Err(format!("{name}: expected an instance property map"));
    }
    Ok(Fact::new(name, data.clone()))
}

fn scenario(
    value: &Value,
    at: String,
    kind: Kind,
    subject: &str,
    events: &Messages,
) -> Result<Scenario, String> {
    let given = list(value, "given")?
        .iter()
        .map(fact)
        .collect::<Result<_, _>>()?;
    let when = value.get("when").map(fact).transpose()?;
    if when.as_ref().map(|f| f.name.as_str()) != (kind == Kind::Change).then_some(subject) {
        return Err(format!("unexpected or missing When for {subject}"));
    }
    let then = value["then"].as_array().ok_or("missing Then list")?;
    let expected = if kind == Kind::Change && then.len() == 1 && then[0].get("error").is_some() {
        let (_, error) = named(&then[0])?;
        Outcome::Rejected(Fact::new(text(error)?, serde_json::json!({})))
    } else {
        let facts = then.iter().map(fact).collect::<Result<Vec<_>, _>>()?;
        if (kind == Kind::View && facts.len() != 1)
            || facts.iter().any(|f| {
                if kind == Kind::Change {
                    !events.contains_key(&f.name)
                } else {
                    f.name != subject
                }
            })
        {
            return Err(format!("unexpected Then for {subject}"));
        }
        Outcome::Success(facts)
    };
    Ok(Scenario {
        at,
        example: Example { given, when },
        expected,
    })
}

fn parse_slice(name: &str, at: &str, body: &Value) -> Result<Slice, String> {
    let triggers = references(body.get("trigger"), false)?;
    let readers = references(body.get("readBy"), true)?;
    let events = messages(body, "events")?;
    let (kind, subject, command) = if let Some(view) = body.get("view") {
        if ["events", "command", "trigger", "views", "agg"]
            .iter()
            .any(|k| body.get(k).is_some())
        {
            return Err("mixed change and view slice".into());
        }
        (Kind::View, text(view)?, None)
    } else {
        if events.is_empty() || body.get("readBy").is_some() {
            return Err("expected change events or view".into());
        }
        let kind = if triggers.iter().any(|t| t.starts_with("automation:")) {
            if triggers.len() != 1 {
                return Err("automation must be the only trigger".into());
            }
            Kind::Automation
        } else {
            Kind::Change
        };
        let (subject, props) = match body.get("command") {
            None => (name, None),
            Some(v @ Value::String(_)) => (text(v)?, None),
            Some(v) => {
                let (s, p) = named(v)?;
                (s, Some(fields(p)?))
            }
        };
        (kind, subject, props)
    };
    let mut updates = BTreeMap::new();
    for update in list(body, "views")? {
        let (view, props) = if update.is_string() {
            (text(update)?, None)
        } else {
            let (view, props) = named(update)?;
            let props = props.as_array().ok_or("expected view properties")?;
            if props.is_empty() {
                return Err(format!("empty update for {view}"));
            }
            let names = props
                .iter()
                .map(|p| text(p).map(String::from))
                .collect::<Result<Names, _>>()?;
            (view, Some(names))
        };
        if updates.insert(view.to_string(), props).is_some() {
            return Err(format!("duplicate update: {view}"));
        }
    }
    let mut slice = Slice {
        at: at.into(),
        kind,
        subject: subject.into(),
        command,
        events,
        triggers,
        readers,
        updates,
        scenarios: Vec::new(),
        origins: BTreeMap::new(),
        derived: BTreeMap::new(),
        handler: None,
    };
    slice.scenarios = slice.read_specs(body)?;
    if let Some(trigger) = body.get("trigger") {
        for item in trigger
            .as_array()
            .map_or(std::slice::from_ref(trigger), Vec::as_slice)
        {
            if let Some(origins) = item.get("x-eventcore-origins") {
                let screen = text(&item["screen"])?;
                let origins = fields(origins)?;
                for (field, origin) in &origins {
                    slice.require_input(field)?;
                    if !matches!(origin.as_str(), "entered" | "observed" | "displayed") {
                        return Err(format!("unknown screen origin for {field}"));
                    }
                }
                let _ = slice.origins.insert(format!("screen:{screen}"), origins);
            }
        }
    }
    slice.read_derivations(body)?;
    Ok(slice)
}

impl Slice {
    fn require_input(&self, field: &str) -> Result<(), String> {
        if self
            .command
            .as_ref()
            .is_some_and(|fields| fields.contains_key(field))
        {
            Ok(())
        } else {
            Err(format!("unknown command property: {field}"))
        }
    }

    fn read_derivations(&mut self, body: &Value) -> Result<(), String> {
        let Some(value) = body.get("x-eventcore-derived") else {
            return Ok(());
        };
        if self.kind != Kind::Change {
            return Err("x-eventcore-derived requires a command decision".into());
        }
        for (event, fields) in value.as_object().ok_or("expected derived event map")? {
            let schema = self.events.get(event).ok_or("unknown derived event")?;
            let mut derived = BTreeMap::new();
            for (key, inputs) in fields.as_object().ok_or("expected derived property map")? {
                if !schema.contains_key(key) {
                    return Err(format!("unknown derived property: {event}.{key}"));
                }
                let mut names = Names::new();
                for input in inputs
                    .as_array()
                    .ok_or("expected list of input properties")?
                {
                    let name = text(input)?;
                    self.require_input(name)?;
                    if !names.insert(name.to_owned()) {
                        return Err(format!("duplicate derivation input: {name}"));
                    }
                }
                if names.is_empty() {
                    return Err("a derivation needs at least one command input".into());
                }
                let _ = derived.insert(key.clone(), names);
            }
            let _ = self.derived.insert(event.clone(), derived);
        }
        Ok(())
    }

    fn read_specs(&self, body: &Value) -> Result<Vec<Scenario>, String> {
        let mut scenarios = Vec::new();
        for (index, spec) in list(body, "specs")?.iter().enumerate() {
            let label = text(&spec["name"]).map_err(|e| format!("specs[{index}]: {e}"))?;
            scenarios.push(
                scenario(
                    spec,
                    format!("{}.specs[{index}] {label}", self.at),
                    self.kind,
                    &self.subject,
                    &self.events,
                )
                .map_err(|e| format!("specs[{index}]: {e}"))?,
            );
        }
        Ok(scenarios)
    }

    // Give the selected command its own ordinary decision slice. Only the
    // handler owns committed events and updates; selection never emits them.
    fn split_handler(&mut self, body: &Value) -> Result<(String, Self), String> {
        if self.kind != Kind::Automation {
            return Err("x-eventcore-handler requires an automation slice".into());
        }
        let name = text(&body["name"])?;
        if body
            .as_object()
            .ok_or("expected handler map")?
            .keys()
            .any(|k| !matches!(k.as_str(), "name" | "specs" | "x-eventcore-derived"))
        {
            return Err(
                "unknown handler key; declare the command, events and views on the automation"
                    .into(),
            );
        }
        let mut handler = Self {
            at: format!("{}.x-eventcore-handler", self.at),
            kind: Kind::Change,
            subject: self.subject.clone(),
            command: self.command.clone(),
            events: std::mem::take(&mut self.events),
            triggers: self.triggers.clone(),
            readers: Names::new(),
            updates: std::mem::take(&mut self.updates),
            scenarios: Vec::new(),
            origins: BTreeMap::new(),
            derived: BTreeMap::new(),
            handler: None,
        };
        handler.scenarios = handler.read_specs(body)?;
        handler.read_derivations(body)?;
        self.handler = Some(name.to_owned());
        Ok((name.to_owned(), handler))
    }
}

impl Workflow {
    /// Parses a model from one self-contained string, without touching the
    /// filesystem.
    ///
    /// # Errors
    ///
    /// Returns a message if the text is not valid YAML within the
    /// [limits](self#limits), has a non-empty `include` list, does not declare
    /// `apiVersion: teml.org/v-beta-001`, has no slices, or contains a slice,
    /// scenario, type or name the reader rejects. Structural problems that
    /// leave the document readable are reported by [`Workflow::check`]
    /// instead.
    pub fn parse(yaml: &str) -> Result<Self, String> {
        Self::build(Source::parse(yaml)?)
    }
    /// Reads a model from a root file and the files its `include` list names.
    ///
    /// An include path is relative to the root file's directory, uses `/`,
    /// and stays beneath that directory: `..`, `:` and `\` are rejected, as
    /// are symbolic links at any level and a file named twice. An included
    /// file cannot include further files and cannot contain `metadata` or
    /// `apiVersion`.
    ///
    /// The files are read once, one after another. Load from a directory that
    /// nothing else is changing at the time.
    ///
    /// # Errors
    ///
    /// Returns a message for every reason [`Workflow::parse`] does, and if a
    /// file cannot be opened, is not a regular UTF-8 file, exceeds a size
    /// limit, or breaks one of the include rules above.
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::build(Source::load(path)?)
    }
    /// Returns the fingerprint of the document's content: a SHA-256 digest in
    /// lowercase hexadecimal.
    ///
    /// The digest covers the exact bytes of the root file and of every
    /// included file together with its include path, so any change, a comment
    /// included, gives a different revision. Moving the root file does not.
    ///
    /// The revision identifies content. It does not record that anyone
    /// reviewed it. [`Workflow::run`] and [`Workflow::scenarios`] compare it
    /// with a value the caller supplies, which is only a safeguard if that
    /// value comes from the review and not from this method.
    pub fn revision(&self) -> &str {
        &self.revision
    }
    /// Returns the number of scenarios in all slices, including handler examples.
    pub fn scenario_count(&self) -> usize {
        self.slices.values().map(|s| s.scenarios.len()).sum()
    }

    fn require_revision(&self, approved_revision: &str) -> Result<(), String> {
        if approved_revision != self.revision() {
            return Err("workflow revision does not match approved fingerprint".into());
        }
        Ok(())
    }

    /// Returns the scenarios of one slice, in document order, to run through
    /// an adapter of your own. For a handler decision use the `name` from
    /// `x-eventcore-handler`, not the name of the selecting slice.
    ///
    /// Use this for a command that cannot be bound with
    /// [`Binding`](crate::Binding). No binding is consulted and no code runs.
    /// The scenarios contribute nothing to a [`Report`], and no contract is
    /// compared.
    ///
    /// # Errors
    ///
    /// Returns a message if `approved_revision` differs from
    /// [`Workflow::revision`], if no slice has that name, or if the slice has
    /// no scenarios. A misspelled slice name therefore cannot produce an
    /// empty loop that passes.
    pub fn scenarios(&self, slice: &str, approved_revision: &str) -> Result<&[Scenario], String> {
        self.require_revision(approved_revision)?;
        let cases = &self.slices.get(slice).ok_or("unknown slice")?.scenarios;
        if cases.is_empty() {
            return Err("slice has no behavioral scenarios".into());
        }
        Ok(cases)
    }

    fn add_type(&mut self, file: &str, name: &str, body: &Value) -> Result<(), String> {
        let at = format!("{file}:types.{name}");
        if PRIMITIVES.contains(&name)
            || matches!(name, "dec" | "any" | "<nested>")
            || name.ends_with('?')
            || name.ends_with("[]")
        {
            return Err(format!("{at}: reserved type name {name}"));
        }
        if self.enums.contains_key(name) || self.records.contains_key(name) {
            return Err(format!("{at}: duplicate type"));
        }
        if body.get("enum").is_some() {
            let variants = list(body, "enum")?
                .iter()
                .map(|v| text(v).map(String::from))
                .collect::<Result<Names, _>>()?;
            if variants.is_empty() || body.as_object().is_some_and(|map| map.len() != 1) {
                return Err(format!("{at}: empty or mixed enum"));
            }
            let _ = self.enums.insert(name.into(), variants);
        } else {
            let props = fields(body).map_err(|e| format!("{at}: {e}"))?;
            let _ = self.records.insert(name.into(), (at, props));
        }
        Ok(())
    }

    fn add_slice(&mut self, name: &str, slice: Slice) -> Result<(), String> {
        if self.slices.contains_key(name) {
            return Err(format!("{}: duplicate slice", slice.at));
        }
        for event in slice.events.keys() {
            if self
                .producers
                .insert(event.clone(), name.to_owned())
                .is_some()
            {
                return Err(format!("{}: duplicate producer for {event}", slice.at));
            }
        }
        let _ = self.slices.insert(name.to_owned(), slice);
        Ok(())
    }

    fn build(source: Source) -> Result<Self, String> {
        if source.documents[0].1["apiVersion"] != "teml.org/v-beta-001" {
            return Err("expected teml.org/v-beta-001".into());
        }
        let mut model = Self {
            revision: source.revision,
            slices: BTreeMap::new(),
            views: Messages::new(),
            origins: Names::new(),
            enums: BTreeMap::new(),
            records: BTreeMap::new(),
            producers: BTreeMap::new(),
        };
        for (file, doc) in source.documents {
            for (section, kind) in [
                ("systems", "system"),
                ("screens", "screen"),
                ("automations", "automation"),
            ] {
                for item in list(&doc, section)? {
                    let name = if item.is_string() {
                        text(item)?
                    } else {
                        named(item)?.0
                    };
                    if !model.origins.insert(format!("{kind}:{name}")) {
                        return Err(format!("{file}: duplicate {kind}: {name}"));
                    }
                }
            }
            for entry in list(&doc, "types")? {
                let (name, body) = named(entry)?;
                model.add_type(file.as_str(), name, body)?;
            }
            for (name, props) in messages(&doc, "views")? {
                if model.views.insert(name.clone(), props).is_some() {
                    return Err(format!("{file}: duplicate view {name}"));
                }
            }
            for entry in list(&doc, "slices")? {
                let (name, body) = named(entry)?;
                let at = format!("{file}:slices.{name}");
                let mut slice = parse_slice(name, &at, body).map_err(|e| format!("{at}: {e}"))?;
                if let Some(handler) = body.get("x-eventcore-handler") {
                    let (binding, decision) = slice
                        .split_handler(handler)
                        .map_err(|e| format!("{at}.x-eventcore-handler: {e}"))?;
                    model.add_slice(&binding, decision)?;
                }
                model.add_slice(name, slice)?;
            }
        }
        if model.slices.is_empty() {
            return Err("no slices to check".into());
        }
        Ok(model)
    }
}
