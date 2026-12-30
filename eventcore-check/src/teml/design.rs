use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;

use serde_json::Value;

use super::{Scenario, Slice, Workflow};
use crate::{Example, Fact, Fields, Finding, Kind, Outcome};

// Each successful scenario is ONE rule. Unioning Givens across scenarios loses
// base cases. Unioning Thens before checking prerequisites invents them.
fn grounded<'a, K: Hash + Eq + ?Sized>(
    model: &'a Workflow,
    key: fn(&'a Fact) -> &'a K,
) -> HashSet<&'a K> {
    let mut waiting = HashMap::<&K, Vec<usize>>::new();
    let mut rules = Vec::new();
    let mut ready = VecDeque::new();
    for slice in model.slices.values() {
        if slice.kind != Kind::Change || !slice.triggers.iter().any(|s| model.origins.contains(s)) {
            continue;
        }
        for case in &slice.scenarios {
            let Outcome::Success(outputs) = &case.expected else {
                continue;
            };
            let index = rules.len();
            let needs = &case.example.given;
            for fact in needs {
                waiting.entry(key(fact)).or_default().push(index);
            }
            rules.push((needs.len(), outputs));
            if needs.is_empty() {
                ready.push_back(index);
            }
        }
    }
    let mut known = HashSet::new();
    while let Some(index) = ready.pop_front() {
        for output in rules[index].1 {
            let id = key(output);
            if known.insert(id) {
                for next in waiting.remove(id).unwrap_or_default() {
                    rules[next].0 -= 1;
                    if rules[next].0 == 0 {
                        ready.push_back(next);
                    }
                }
            }
        }
    }
    known
}

// Lookup by reader and producer, not field spelling. A path is evidence of
// declared availability, not proof a particular event affects that view.
type Readers<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;
// Per example, index observable candidates rather than treating access to
// a view (or its underlying raw events) as access to every property.
type Candidates<'a> = BTreeSet<(&'a str, &'a str, bool)>;
type Observations<'a> = HashMap<&'a Example, BTreeMap<&'a str, Candidates<'a>>>;

fn collect_inputs<'a>(inputs: &mut Candidates<'a>, fact: &'a Fact, fields: &'a Fields) {
    if let Some(data) = fact.data.as_object() {
        for (key, value) in data {
            if let Some(ty) = fields.get(key) {
                let _ = inputs.insert((key, ty, value.is_null()));
            }
        }
    }
}

// Bound work and diagnostic amplification when many examples share one large schema.
struct Audit<'a> {
    findings: Vec<Finding>,
    remaining: usize,
    observations: Observations<'a>,
}

impl<'m> Audit<'m> {
    fn inspect(&mut self, fields: &Fields) -> Option<()> {
        self.remaining = self.remaining.checked_sub(fields.len())?;
        Some(())
    }

    // Same recorded inputs, different required observations: ask which input
    // is missing. Do not assume matching literals in *different* contexts are
    // correlated, or require disjoint partial assertions to be identical.
    fn contrasts<'a>(&mut self, slice: &'a Slice, groups: &mut ExampleGroups<'a>) {
        for case in &slice.scenarios {
            let (first, values) = groups
                .entry(&case.example)
                .or_insert((case, BTreeMap::new()));
            if let Some(other) = conflicting_example(first, case, values) {
                self.issue(&case.at, format!("same Given and When as {other}, conflicting Then; what information distinguishes these cases?"));
            }
        }
    }

    // Hash each history once, not once per reader. Only the assertion index
    // fans out; bound that product even when the document itself is small.
    fn view_contrasts<'a>(&mut self, slice: &'a Slice, groups: &mut ViewGroups<'a>) -> Option<()> {
        let observations = groups.entry(&slice.subject).or_default();
        for case in &slice.scenarios {
            let readers = observations.entry(&case.example).or_default();
            let Outcome::Success(items) = &case.expected else {
                return None;
            };
            let data = items.first()?.data.as_object()?;
            let mut conflicts = BTreeSet::new();
            let targets = slice
                .readers
                .iter()
                .map(Some)
                .chain(slice.readers.is_empty().then_some(None));
            for reader in targets {
                self.remaining = self.remaining.checked_sub(1)?.checked_sub(data.len())?;
                let assertions = readers.entry(reader).or_default();
                for (key, value) in data {
                    let (old, at) = assertions.entry(key).or_insert((value, &case.at));
                    if *old != value && conflicts.insert(*at) {
                        self.issue(&case.at, format!("same Given and When as {at}, conflicting Then; what information distinguishes these cases?"));
                    }
                }
            }
        }
        Some(())
    }

    fn issue(&mut self, at: &str, message: impl Into<String>) {
        if self.findings.len() < 500 {
            self.findings.push(Finding::new(at, message));
        } else if self.findings.len() == 500 {
            self.findings.push(Finding::new(
                "workflow",
                "diagnostic limit exceeded; additional findings omitted",
            ));
        }
    }

    // Follow only concrete examples, never recursively expand a declaration.
    // Both input depth and property name length are bounded by the parser.
    fn record(
        &mut self,
        model: &Workflow,
        at: &str,
        path: &str,
        value: &Value,
        props: &Fields,
        setup: bool,
    ) -> Option<()> {
        self.inspect(props)?;
        if let Some(obj) = value.as_object() {
            for key in obj.keys() {
                if !props.contains_key(key) {
                    self.issue(at, format!("{path}: unexpected property {key}"));
                }
            }
        }
        for (key, ty) in props {
            match value.get(key) {
                None if setup && !ty.ends_with('?') => self.issue(
                    at,
                    format!("{path}.{key}: partial setup; no example value for required input"),
                ),
                Some(v) => self.value(model, at, &format!("{path}.{key}"), v, ty, setup)?,
                _ => {}
            }
        }
        Some(())
    }

    fn value(
        &mut self,
        model: &Workflow,
        at: &str,
        path: &str,
        value: &Value,
        ty: &str,
        setup: bool,
    ) -> Option<()> {
        let base = ty.strip_suffix('?').unwrap_or(ty);
        if value.is_null() && ty.ends_with('?') {
            return Some(());
        }
        let valid = if let Some(inner) = base.strip_suffix("[]") {
            if let Some(items) = value.as_array() {
                for (i, item) in items.iter().enumerate() {
                    self.value(model, at, &format!("{path}[{i}]"), item, inner, setup)?;
                }
                return Some(());
            }
            false
        } else if let Some((_, fields)) = model.records.get(base) {
            if value.is_object() {
                return self.record(model, at, path, value, fields, setup);
            }
            false
        } else if let Some(variants) = model.enums.get(base) {
            value.as_str().is_some_and(|v| variants.contains(v))
        } else {
            match base {
                "int" => value.is_i64() || value.is_u64(),
                "bool" => value.is_boolean(),
                "s" | "g" | "date" | "dt" => value.is_string(),
                // The schema always reports the missing exact decimal evidence.
                "dec" => value.is_number(),
                // Unsupported and unresolved types are reported at their declaration.
                _ => return Some(()),
            }
        };
        if !valid {
            self.issue(at, format!("{path}: incompatible example type {ty}"));
        }
        Some(())
    }

    fn history_path(
        &mut self,
        model: &Workflow,
        slice: &Slice,
        readers: &Readers<'_>,
        at: &str,
        event: &str,
    ) -> Option<()> {
        let producer = &model.slices[&model.producers[event]];
        match slice.kind {
            Kind::Change => (),
            Kind::View => {
                if !producer.updates.contains_key(&slice.subject) {
                    self.issue(at, format!("Given {event}: no declared update to {}; isolation example or missing path?",slice.subject));
                }
            }
            Kind::Automation => {
                let views = readers.get(slice.triggers.first()?.as_str());
                if let Some(views) = views {
                    self.remaining = self.remaining.checked_sub(producer.updates.len())?;
                    if !producer.updates.keys().any(|v| views.contains(v.as_str())) {
                        self.issue(at,format!("Given {event}: no declared path to an input view of {}; isolation example or missing path?", slice.subject));
                    }
                }
            }
        }
        Some(())
    }

    fn schema(&mut self, model: &Workflow, at: &str, name: &str, fields: &Fields) {
        let mut unknown = Vec::new();
        let mut unsupported = Vec::new();
        for (key, ty) in fields {
            let base = ty.strip_suffix('?').unwrap_or(ty).trim_end_matches("[]");
            if matches!(base, "dec" | "any" | "<nested>") {
                unsupported.push(format!("{key}: {ty}"));
            } else if !super::PRIMITIVES.contains(&base)
                && !model.enums.contains_key(base)
                && !model.records.contains_key(base)
            {
                unknown.push(format!("{key}: {ty}"));
            }
        }
        for (reason, keys) in [
            ("unresolved types", unknown),
            ("outside the checking profile", unsupported),
        ] {
            if let Some(keys) = preview(keys.into_iter()) {
                self.issue(at, format!("{name}: {reason}: {keys}"));
            }
        }
    }

    fn slice(
        &mut self,
        model: &'m Workflow,
        slice: &'m Slice,
        known: &HashSet<&str>,
        readers: &Readers<'_>,
    ) -> Option<()> {
        self.boundaries(model, slice, readers)?;
        self.producers(model, slice, known);
        self.scenarios(model, slice, known, readers)
    }

    fn boundaries(&mut self, model: &Workflow, slice: &Slice, readers: &Readers<'_>) -> Option<()> {
        let at = &slice.at;
        if slice.scenarios.is_empty() {
            self.issue(at, "no behavioral scenarios");
        }
        for role in slice.triggers.iter().chain(&slice.readers) {
            if !model.origins.contains(role) {
                self.issue(at, format!("unknown boundary: {role}"));
            }
        }
        if slice.kind != Kind::View {
            if let Some(input) = &slice.command {
                self.schema(model, at, &slice.subject, input);
            } else {
                self.issue(at, "command input properties unspecified");
            }
            if slice.triggers.is_empty() {
                self.issue(
                    at,
                    "where does this command originate? no trigger identified",
                );
            }
        } else if !model.views.contains_key(&slice.subject) {
            self.issue(at, format!("unknown view {}", slice.subject));
        }
        for source in &slice.triggers {
            if source.starts_with("screen:")
                && let Some(props) = &slice.command
            {
                self.inspect(props)?;
                if let Some(fields) =
                    preview(props.keys().map(|key| format!("{}.{key}", slice.subject)))
                {
                    self.issue(at, format!(
                        "{source}: origin of {fields} unresolved (entered, observed or displayed?); a trigger alone does not establish it"
                    ));
                }
            }
            if source.starts_with("automation:") && !readers.contains_key(source.as_str()) {
                self.issue(at, format!("{source}: missing input view"));
            }
        }
        Some(())
    }

    fn producers(&mut self, model: &Workflow, slice: &Slice, known: &HashSet<&str>) {
        let at = &slice.at;
        for (name, changes) in &slice.updates {
            match model.views.get(name) {
                None => self.issue(at, format!("unknown view update: {name}")),
                Some(props)
                    if changes
                        .as_ref()
                        .is_some_and(|keys| keys.iter().any(|k| !props.contains_key(k))) =>
                {
                    self.issue(at, format!("{name}: unknown view update property"))
                }
                _ => {}
            }
        }
        for (event, fields) in &slice.events {
            self.schema(model, at, event, fields);
            if !known.contains(event.as_str()) {
                let message = if slice.kind == Kind::Automation {
                    format!(
                        "{event}: automation Then specifies commands, not the resulting decision"
                    )
                } else {
                    format!(
                        "{event}: no grounded producing scenario; check trigger, missing outcome or cyclic history"
                    )
                };
                self.issue(at, message);
            }
        }
    }

    // A §12.4 update permits touching a property, including as a lookup key.
    // Ask separately about direct input candidates. This is not a requirement
    // to copy a field: calculations and initial values need behavioral review.
    fn view_assertions(
        &mut self,
        model: &'m Workflow,
        slice: &'m Slice,
        case: &'m Scenario,
        view: &'m Fact,
        known: &HashSet<&str>,
    ) -> Option<()> {
        let mut touched = BTreeSet::new();
        let mut unspecified = false;
        let mut supplied = BTreeSet::new();
        for event in &case.example.given {
            let Some(update) = model
                .producers
                .get(&event.name)
                .and_then(|producer| model.slices[producer].updates.get(&view.name))
            else {
                continue; // history_path reports missing edges separately.
            };
            if let Some(keys) = update {
                self.remaining = self.remaining.checked_sub(keys.len())?;
                touched.extend(keys);
            } else {
                unspecified = true;
            }
            if !known.contains(event.name.as_str()) {
                continue;
            }
            let schema = model.event(&event.name)?;
            for (key, value) in event.data.as_object()? {
                if update.as_ref().is_some_and(|keys| !keys.contains(key)) {
                    continue;
                }
                if let Some(ty) = schema.get(key)
                    && model.views[&view.name].get(key) == Some(ty)
                {
                    let _ = supplied.insert((key, value.is_null()));
                }
            }
        }
        let mut candidates = Candidates::new();
        for (key, value) in view.data.as_object()? {
            if !case.example.given.is_empty() {
                if !unspecified && !touched.contains(key) {
                    self.issue(&case.at, format!("{}.{}: no declared update in this Given touches the asserted property; initial value or missing path?", view.name, key));
                    continue;
                }
                if !supplied.contains(&(key, value.is_null())) {
                    self.issue(&case.at, format!("{}.{}: no direct source in the grounded Given updates; how is this value calculated or initialized?", view.name, key));
                    continue;
                }
            }
            // An empty-history observation explicitly establishes initial values.
            if let Some(ty) = model.views[&view.name].get(key) {
                let _ = candidates.insert((key.as_str(), ty.as_str(), value.is_null()));
            }
        }
        let readers = self.observations.entry(&case.example).or_default();
        for reader in &slice.readers {
            if reader.starts_with("automation:") {
                readers.entry(reader).or_default().extend(&candidates);
            }
        }
        Some(())
    }

    // No Then can supply its own inputs. Keep calculations possible and ask
    // for evidence rather than guessing formulas or banning a renamed field.
    fn output_sources(
        &mut self,
        slice: &Slice,
        case: &Scenario,
        items: &[Fact],
        command_inputs: &Candidates<'_>,
    ) -> Option<()> {
        let (inputs, source) = match slice.kind {
            Kind::View => return Some(()),
            Kind::Change => (
                Some(command_inputs),
                "When or grounded Given events".to_owned(),
            ),
            Kind::Automation => {
                let reader = slice.triggers.first()?;
                let observed = self
                    .observations
                    .get(&case.example)
                    .and_then(|r| r.get(reader.as_str()));
                (observed, format!("{reader}'s input views for this Given"))
            }
        };
        let mut missing = BTreeSet::new();
        for fact in items {
            let fields = match slice.kind {
                Kind::Change => slice.events.get(&fact.name),
                _ => slice.command.as_ref(),
            };
            for (key, value) in fact.data.as_object()? {
                if let Some(ty) = fields.and_then(|f| f.get(key))
                    && !inputs
                        .is_some_and(|available| available.contains(&(key, ty, value.is_null())))
                {
                    let _ = missing.insert((&fact.name, key));
                }
            }
        }
        for (name, key) in missing {
            self.issue(&case.at, format!("{name}.{key}: no direct source in {source}; how is this value calculated or initialized?"));
        }
        Some(())
    }

    fn scenarios(
        &mut self,
        model: &'m Workflow,
        slice: &'m Slice,
        known: &HashSet<&str>,
        readers: &Readers<'_>,
    ) -> Option<()> {
        let mut asserted = BTreeSet::new();
        for case in &slice.scenarios {
            let at = &case.at;
            let mut inputs = Candidates::new();
            for fact in &case.example.given {
                if let Some(fields) = model.event(&fact.name) {
                    self.record(model, at, &fact.name, &fact.data, fields, true)?;
                    self.history_path(model, slice, readers, at, &fact.name)?;
                    if !known.contains(fact.name.as_str()) {
                        let producer = &model.producers[&fact.name];
                        let reason = if model.slices[producer].kind == Kind::Automation {
                            "has only an automated handler declaration"
                        } else {
                            "has no grounded scenario path"
                        };
                        self.issue(at, format!("Given {} {reason} via {producer}", fact.name));
                    } else if slice.kind == Kind::Change {
                        collect_inputs(&mut inputs, fact, fields);
                    }
                } else {
                    self.issue(
                        at,
                        format!(
                            "Given {}: no producer in this workflow or its parts",
                            fact.name
                        ),
                    );
                }
            }
            if let (Some(input), Some(fields)) = (&case.example.when, &slice.command) {
                self.record(model, at, &input.name, &input.data, fields, true)?;
                collect_inputs(&mut inputs, input, fields);
            }
            if let Outcome::Success(items) = &case.expected {
                self.output_sources(slice, case, items, &inputs)?;
                for fact in items {
                    let fields = match slice.kind {
                        Kind::View => model.views.get(&fact.name),
                        Kind::Change => slice.events.get(&fact.name),
                        Kind::Automation => slice.command.as_ref(),
                    };
                    if let Some(fields) = fields {
                        self.record(model, at, &fact.name, &fact.data, fields, false)?;
                        if slice.kind == Kind::View {
                            self.view_assertions(model, slice, case, fact, known)?;
                        }
                    }
                    if let Some(data) = fact.data.as_object() {
                        for key in data.keys() {
                            let _ = asserted.insert((&fact.name, key));
                        }
                    }
                }
            }
        }
        let outputs: Vec<_> = match slice.kind {
            Kind::Change => slice.events.iter().collect(),
            Kind::View => model
                .views
                .get_key_value(&slice.subject)
                .into_iter()
                .collect(),
            Kind::Automation => slice.command.iter().map(|f| (&slice.subject, f)).collect(),
        };
        for (name, fields) in outputs {
            self.inspect(fields)?;
            if let Some(missing) = preview(
                fields
                    .keys()
                    .filter(|key| !asserted.contains(&(name, *key)))
                    .map(|key| format!("{name}.{key}")),
            ) {
                self.issue(&slice.at, format!("{missing}: never asserted in a Then"));
            }
        }
        Some(())
    }
}

fn preview(mut fields: impl Iterator<Item = String>) -> Option<String> {
    let mut names = fields.by_ref().take(6).collect::<Vec<_>>();
    if fields.next().is_some() {
        names.push("…".into());
    }
    (!names.is_empty()).then(|| names.join(", "))
}

type ReaderAssertions<'a> =
    BTreeMap<Option<&'a String>, BTreeMap<&'a String, (&'a Value, &'a str)>>;
type ViewGroups<'a> = HashMap<&'a str, HashMap<&'a Example, ReaderAssertions<'a>>>;
type ExampleGroups<'a> = HashMap<&'a Example, (&'a Scenario, Assertions<'a>)>;
type Assertions<'a> = BTreeMap<(usize, &'a str), (&'a Value, &'a str)>;

fn conflicting_example<'a>(
    first: &'a Scenario,
    case: &'a Scenario,
    values: &mut Assertions<'a>,
) -> Option<&'a str> {
    let (Outcome::Success(previous), Outcome::Success(current)) = (&first.expected, &case.expected)
    else {
        return (first.expected != case.expected).then_some(&first.at);
    };
    if previous
        .iter()
        .map(|f| &f.name)
        .ne(current.iter().map(|f| &f.name))
    {
        return Some(&first.at);
    }
    for (i, fact) in current.iter().enumerate() {
        for (key, value) in fact.data.as_object()? {
            let (old, at) = values.entry((i, key)).or_insert((value, &case.at));
            if *old != value {
                return Some(at);
            }
        }
    }
    None
}

impl Workflow {
    pub(super) fn event(&self, name: &str) -> Option<&Fields> {
        self.slices.get(self.producers.get(name)?)?.events.get(name)
    }

    /// Check event-type grounding and example coverage. Empty findings do NOT
    /// imply reachable combinations, correct identities or sufficient business rules.
    pub fn check(&self) -> Vec<Finding> {
        self.audit().findings
    }

    /// Also ask for an example chain witnessing each individual Given, comparing
    /// whole parsed records (no wildcards or invented joins). Useful when examples
    /// deliberately reuse identifiers. A gap can just mean different sample data.
    /// This does not establish that facts coexist, occur in order or are unique.
    pub fn check_exact_givens(&self) -> Vec<Finding> {
        let mut audit = self.audit();
        let known = grounded(self, |fact| fact);
        for case in self.slices.values().flat_map(|s| &s.scenarios) {
            for (i, fact) in case.example.given.iter().enumerate() {
                if !known.contains(fact) {
                    audit.issue(&case.at, format!(
                        "Given[{i}] {}: no grounded Then with exactly these properties and values; check subject, revision, partial assertions or sample data",
                        fact.name
                    ));
                }
            }
        }
        audit.findings
    }

    fn audit(&self) -> Audit<'_> {
        let known = grounded(self, |f| f.name.as_str());
        let mut audit = Audit {
            findings: Vec::new(),
            remaining: 1_000_000,
            observations: Observations::new(),
        };
        for (name, (at, fields)) in &self.records {
            audit.schema(self, at, name, fields);
        }
        let mut readers = Readers::new();
        let mut modeled_views = BTreeSet::new();
        for slice in self.slices.values() {
            if slice.kind == Kind::View && self.views.contains_key(&slice.subject) {
                let _ = modeled_views.insert(&slice.subject);
                for reader in &slice.readers {
                    let _ = readers.entry(reader).or_default().insert(&slice.subject);
                }
            }
        }
        let updates: BTreeSet<_> = self
            .slices
            .values()
            .flat_map(|s| s.updates.keys())
            .collect();
        for (name, fields) in &self.views {
            audit.schema(self, name, name, fields);
            if !modeled_views.contains(name) {
                audit.issue(name, "no view slice specifies this view's behavior");
            }
            if !updates.contains(name) {
                audit.issue(name, "no slice updates this view");
            }
        }
        let mut view_groups = HashMap::new();
        // Index view observations before work selection, independent of slice names.
        let slices = || self.slices.values();
        for slice in slices()
            .filter(|s| s.kind != Kind::Automation)
            .chain(slices().filter(|s| s.kind == Kind::Automation))
        {
            if slice.kind == Kind::View {
                if audit.view_contrasts(slice, &mut view_groups).is_none() {
                    audit.issue(
                        "workflow",
                        "reader comparison limit exceeded; incomplete analysis",
                    );
                    break;
                }
            } else {
                audit.contrasts(slice, &mut ExampleGroups::new());
            }
            if audit.slice(self, slice, &known, &readers).is_none() {
                audit.issue(
                    "workflow",
                    "schema comparison limit exceeded; incomplete analysis",
                );
                break;
            }
        }
        audit
    }
}
