//! Read-only TEML beta-001 scenario evidence. Run the official validator too:
//! this checker is deliberately not a second implementation of TEML compliance.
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

/// One case from a pinned slice. Supply only [`Self::input`] to the application;
/// compare its actual logical result afterwards with [`Self::check_outcome`].
pub struct Scenario {
    at: String,
    example: Example,
    expected: Outcome,
}

impl Scenario {
    /// Diagnostic location, including the zero-based scenario index and label.
    pub fn location(&self) -> &str {
        &self.at
    }

    /// The original Given and optional When, without filling in missing properties.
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
}

/// Immutable model tied to the exact bytes of the root and all its parts.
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
    let mut scenarios = Vec::new();
    for (index, spec) in list(body, "specs")?.iter().enumerate() {
        let label = text(&spec["name"]).map_err(|e| format!("specs[{index}]: {e}"))?;
        scenarios.push(
            scenario(
                spec,
                format!("{at}.specs[{index}] {label}"),
                kind,
                subject,
                &events,
            )
            .map_err(|e| format!("specs[{index}]: {e}"))?,
        );
    }
    Ok(Slice {
        at: at.into(),
        kind,
        subject: subject.into(),
        command,
        events,
        triggers,
        readers,
        updates,
        scenarios,
    })
}

impl Workflow {
    /// Parse a self-contained document without accessing the filesystem.
    pub fn parse(yaml: &str) -> Result<Self, String> {
        Self::build(Source::parse(yaml)?)
    }
    /// Read from a stable checkout. Includes are direct relative children of
    /// the model directory tree; no remote, nested or symlinked includes.
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::build(Source::load(path)?)
    }
    /// Content fingerprint, **not** evidence of stakeholder approval.
    pub fn revision(&self) -> &str {
        &self.revision
    }
    pub fn scenario_count(&self) -> usize {
        self.slices.values().map(|s| s.scenarios.len()).sum()
    }

    fn require_revision(&self, approved_revision: &str) -> Result<(), String> {
        if approved_revision != self.revision() {
            return Err("workflow revision does not match approved fingerprint".into());
        }
        Ok(())
    }

    /// Select one nonempty slice in document order for a custom test adapter.
    /// The caller supplies an independently pinned revision. This does not inspect
    /// bindings, run any code, grant coverage or attest that the revision was approved.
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
                let slice = parse_slice(name, &at, body).map_err(|e| format!("{at}: {e}"))?;
                for event in slice.events.keys() {
                    if model
                        .producers
                        .insert(event.clone(), name.to_owned())
                        .is_some()
                    {
                        return Err(format!("{at}: duplicate producer for {event}"));
                    }
                }
                if model.slices.insert(name.to_owned(), slice).is_some() {
                    return Err(format!("{at}: duplicate slice"));
                }
            }
        }
        if model.slices.is_empty() {
            return Err("no slices to check".into());
        }
        Ok(model)
    }
}
