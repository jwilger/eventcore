use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::Hash;

use serde_json::Value;

use super::availability::{Assertion, Boundary, Contrast, Evidence, Input, candidates};
use super::{Scenario, Slice, Workflow};
use crate::{Example, Fact, Fields, Finding, Kind, Outcome};

// Each successful scenario is ONE rule. Unioning Givens across scenarios loses
// base cases. Unioning Thens before checking prerequisites invents them.
fn grounded<'a, K: Hash + Eq + ?Sized>(
    model: &'a Workflow,
    key: fn(&'a Fact) -> &'a K,
) -> HashSet<&'a K> {
    // Keep selection evidence scoped to its handler: a command with the
    // same spelling as an event is not a producer of that event.
    let handlers: HashSet<_> = model
        .slices
        .values()
        .filter_map(|s| s.handler.as_deref())
        .collect();
    let mut waiting = HashMap::<(Option<&str>, &K), Vec<usize>>::new();
    let mut rules = Vec::new();
    let mut ready = VecDeque::new();
    for (name, slice) in &model.slices {
        if (slice.kind != Kind::Change && slice.handler.is_none())
            || !slice.triggers.iter().any(|s| model.origins.contains(s))
        {
            continue;
        }
        for case in &slice.scenarios {
            let Outcome::Success(outputs) = &case.expected else {
                continue;
            };
            let index = rules.len();
            for fact in &case.example.given {
                waiting.entry((None, key(fact))).or_default().push(index);
            }
            let mut needs = case.example.given.len();
            if handlers.contains(name.as_str()) {
                let command = case
                    .example
                    .when
                    .as_ref()
                    .expect("change scenarios have a When");
                waiting
                    .entry((Some(name.as_str()), key(command)))
                    .or_default()
                    .push(index);
                needs += 1;
            }
            rules.push((needs, outputs, slice.handler.as_deref()));
            if needs == 0 {
                ready.push_back(index);
            }
        }
    }
    let mut known = HashSet::new();
    while let Some(index) = ready.pop_front() {
        let (_, outputs, handler) = rules[index];
        for output in outputs {
            let id = (handler, key(output));
            if known.insert(id) {
                for next in waiting.remove(&id).unwrap_or_default() {
                    rules[next].0 -= 1;
                    if rules[next].0 == 0 {
                        ready.push_back(next);
                    }
                }
            }
        }
    }
    known
        .into_iter()
        .filter_map(|(handler, id)| handler.is_none().then_some(id))
        .collect()
}

// Lookup by reader and producer, not field spelling. A path is evidence of
// declared availability, not proof a particular event affects that view.
type Readers<'a> = BTreeMap<&'a str, BTreeSet<&'a str>>;
// Per example, index observable candidates rather than treating access to
// a view (or its underlying raw events) as access to every property.
type Observations<'a> = HashMap<&'a Example, BTreeMap<&'a str, Vec<Input<'a>>>>;

/// The findings of the design check together with the sources it found.
///
/// Returned by [`Workflow::design_report`].
#[derive(Debug)]
pub struct DesignReport {
    /// The questions the check raises, as [`Workflow::check`] returns them, or
    /// as [`Workflow::check_exact_givens`] does if that pass was requested.
    pub findings: Vec<Finding>,
    /// Up to 500 candidates with locations: matching names, types and values,
    /// explicit initial observations, declared screen origins and declared
    /// derivations. Neither a match nor a declaration establishes what the
    /// implementation actually uses.
    pub sources: Vec<Finding>,
    /// Whether more than 500 sources were found and the rest left out.
    pub sources_truncated: bool,
}

// Bound work and diagnostic amplification when many examples share one large schema.
struct Audit<'a> {
    report: DesignReport,
    incomplete: Option<&'static str>,
    remaining: usize,
    hints: usize,
    observations: Observations<'a>,
}

impl<'m> Audit<'m> {
    // Append after every pass, including exact Givens, so this notice never
    // competes with ordinary findings or their truncation warning.
    fn finish(mut self) -> DesignReport {
        if let Some(reason) = self.incomplete {
            self.report.findings.push(Finding::new("workflow", reason));
        }
        self.report
    }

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
        if self.report.findings.len() < 500 {
            self.report.findings.push(Finding::new(at, message));
        } else if self.report.findings.len() == 500 {
            self.report.findings.push(Finding::new(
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
                let declared = slice.origins.get(source);
                if let Some(origins) = declared {
                    for (key, origin) in origins {
                        self.support(
                            at,
                            &format!("{}.{key}", slice.subject),
                            &format!("{source} ({origin})"),
                        );
                    }
                }
                if let Some(fields) = preview(
                    props
                        .keys()
                        .filter(|key| !declared.is_some_and(|origins| origins.contains_key(*key)))
                        .map(|key| format!("{}.{key}", slice.subject)),
                ) {
                    self.issue(at, format!(
                        "{source}: origin of {fields} unresolved (entered, observed or displayed?); a trigger alone does not establish it"
                    ));
                }
            }
            if slice.kind == Kind::Automation && !readers.contains_key(source.as_str()) {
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

    fn support(&mut self, at: &str, target: &str, source: &str) {
        if self.report.sources.len() < 500 {
            self.report
                .sources
                .push(Finding::new(at, format!("{target}: candidate in {source}")));
        } else {
            self.report.sources_truncated = true;
        }
    }

    // Index only properties with local evidence. Initial views are explicit
    // observations, never inferred from an arbitrary empty-history command.
    fn assertions(
        &mut self,
        model: &'m Workflow,
        slice: &'m Slice,
        case: &'m Scenario,
        items: &'m [Fact],
        inputs: &[Input<'m>],
        contrasts: &[Contrast<'_>],
    ) -> Option<()> {
        let mut seen = BTreeSet::new();
        let repeated: BTreeSet<_> = items
            .iter()
            .map(|f| &f.name)
            .filter(|name| !seen.insert(*name))
            .collect();
        for (index, fact) in items.iter().enumerate() {
            let fields = match slice.kind {
                Kind::View => model.views.get(&fact.name),
                Kind::Change => slice.events.get(&fact.name),
                Kind::Automation => slice.command.as_ref(),
            };
            let Some(fields) = fields else { continue };
            self.record(model, &case.at, &fact.name, &fact.data, fields, false)?;
            let candidates = candidates(inputs, case, fact, &mut self.remaining)?;
            let mut supported = BTreeSet::new();
            for (key, value) in fact.data.as_object()? {
                let Some(ty) = fields.get(key) else { continue };
                let target = if repeated.contains(&fact.name) {
                    format!("Then[{index}] {}.{key}", fact.name)
                } else {
                    format!("{}.{key}", fact.name)
                };
                if let Some(names) = slice
                    .derived
                    .get(&fact.name)
                    .and_then(|props| props.get(key))
                {
                    self.remaining = self.remaining.checked_sub(names.len())?;
                    let command = case.example.when.as_ref()?;
                    if let Some(missing) =
                        names.iter().find(|name| command.data.get(*name).is_none())
                    {
                        self.issue(
                            &case.at,
                            format!(
                                "{target}: missing derivation input When {}.{missing}",
                                command.name
                            ),
                        );
                        continue;
                    }
                    let inputs = preview(
                        names
                            .iter()
                            .map(|name| format!("When {}.{name}", command.name)),
                    )?;
                    self.support(
                        &case.at,
                        &target,
                        &format!("declared derivation from {inputs}"),
                    );
                } else if slice.kind == Kind::View && case.example.given.is_empty() {
                    self.support(&case.at, &target, "explicit initial observation");
                } else {
                    let assertion = Assertion {
                        kind: slice.kind,
                        output: fact,
                        index,
                        key,
                        ty,
                        value,
                    };
                    match assertion.examine(
                        &candidates,
                        contrasts,
                        &mut self.remaining,
                        &mut self.hints,
                    )? {
                        Evidence::Supplied(source) => self.support(&case.at, &target, &source),
                        Evidence::Open(reason) => {
                            let source = match slice.kind {
                                Kind::Change => "When or grounded Given events".to_owned(),
                                Kind::View => "grounded Given updates".to_owned(),
                                Kind::Automation => format!(
                                    "{}'s input views for this Given",
                                    slice.triggers.first()?
                                ),
                            };
                            self.issue(
                                &case.at,
                                format!("{target}: no direct source in {source}; {reason}"),
                            );
                            continue;
                        }
                    }
                }
                let _ = supported.insert(key.as_str());
            }
            if slice.kind == Kind::View {
                let observation = Input {
                    fact,
                    fields,
                    boundary: Boundary::Observation(std::rc::Rc::new(supported)),
                    update: None,
                };
                let readers = self.observations.entry(&case.example).or_default();
                for reader in &slice.readers {
                    if reader.starts_with("automation:") {
                        readers.entry(reader).or_default().push(observation.clone());
                    }
                }
            }
        }
        Some(())
    }

    // At most eight earlier successes per command. Optional hints have
    // their own budget; exhaustion must never hide a required question.
    fn sample_contrasts(
        &mut self,
        slice: &'m Slice,
        case: &'m Scenario,
        items: &[Fact],
        anchors: &mut Vec<&'m Scenario>,
    ) -> Vec<Contrast<'m>> {
        let mut contrasts = Vec::new();
        if let Some(fields) = &slice.command {
            for anchor in anchors.iter() {
                if let Some(Some(contrast)) =
                    Contrast::between(anchor, case, fields, &mut self.hints)
                {
                    contrasts.push(contrast);
                }
            }
            if !items.is_empty() && anchors.len() < 8 {
                anchors.push(case);
            }
        }
        contrasts
    }

    fn scenarios(
        &mut self,
        model: &'m Workflow,
        slice: &'m Slice,
        known: &HashSet<&str>,
        readers: &Readers<'_>,
    ) -> Option<()> {
        let mut asserted = BTreeSet::new();
        let mut anchors: Vec<&Scenario> = Vec::new();
        for case in &slice.scenarios {
            let at = &case.at;
            let mut inputs = Vec::new();
            for (i, fact) in case.example.given.iter().enumerate() {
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
                        inputs.push(Input {
                            fact,
                            fields,
                            boundary: Boundary::Excluded(i, format!("{reason} via {producer}")),
                            update: None,
                        });
                    } else {
                        let update = match slice.kind {
                            Kind::Change => None,
                            Kind::Automation => continue,
                            Kind::View => {
                                let producer = &model.slices[&model.producers[&fact.name]];
                                let Some(keys) = producer.updates.get(&slice.subject) else {
                                    inputs.push(Input {
                                        fact,
                                        fields,
                                        boundary: Boundary::Excluded(
                                            i,
                                            format!("has no declared update to {}", slice.subject),
                                        ),
                                        update: None,
                                    });
                                    continue;
                                };
                                keys.as_ref()
                            }
                        };
                        inputs.push(Input {
                            fact,
                            fields,
                            boundary: Boundary::Given(i),
                            update,
                        });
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
                inputs.insert(
                    0,
                    Input {
                        fact: input,
                        fields,
                        boundary: Boundary::When,
                        update: None,
                    },
                );
            }
            if let Outcome::Success(items) = &case.expected {
                if slice.kind == Kind::Automation {
                    let reader = slice.triggers.first()?;
                    if let Some(observed) = self
                        .observations
                        .get(&case.example)
                        .and_then(|r| r.get(reader.as_str()))
                    {
                        self.remaining = self.remaining.checked_sub(observed.len())?;
                        inputs.extend_from_slice(observed);
                    }
                }
                let contrasts = self.sample_contrasts(slice, case, items, &mut anchors);
                self.assertions(model, slice, case, items, &inputs, &contrasts)?;
                for fact in items {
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

    /// Runs the design check and returns its findings.
    ///
    /// The check reads the document alone. It asks about
    ///
    /// - boundaries: a command with no trigger or no declared properties, a
    ///   trigger or reader that is not declared;
    /// - grounding: a Given event that no slice produces, a view that no
    ///   slice updates or specifies;
    /// - shape: a value that does not fit its declared type, an unexpected or
    ///   missing property, a type outside the checking profile;
    /// - coverage: a slice with no scenarios, a declared property that no
    ///   Then asserts;
    /// - sources: a value asserted in a Then for which the When and the Given
    ///   events hold no property of the same name, type and value;
    /// - contradiction: the same Given and When with conflicting Thens.
    ///
    /// An event is *grounded*, and may appear in a Given, once some
    /// successful scenario whose own Given events are grounded produces an
    /// event of that name. Only the scenarios of a command slice with a
    /// declared trigger count, including a decision specified separately in
    /// `x-eventcore-handler`. That decision also needs a grounded selection
    /// of its command. Selecting work alone does not ground an event.
    ///
    /// A screen trigger alone does not establish its fields' origins; declare
    /// them with `x-eventcore-origins`. Use `x-eventcore-derived` to identify
    /// When inputs for computed event properties. Declarations answer only
    /// the named questions and do not prove a calculation is correct.
    ///
    /// Returns at most 500 ordinary findings, plus separate notices if further
    /// findings were omitted or the analysis ran out of work budget. Neither
    /// notice can displace the other.
    ///
    /// An empty result means the examples are shaped consistently. It does
    /// not establish that the Given events of a scenario can occur together,
    /// that two properties with the same value refer to the same thing, or
    /// that the business rules are right.
    pub fn check(&self) -> Vec<Finding> {
        self.audit().finish().findings
    }

    /// Runs the design check with a stricter pass over Given events.
    ///
    /// In addition to the findings of [`Workflow::check`], each Given event
    /// must match, property for property and value for value, an event
    /// asserted in the Then of a successful scenario whose own Given events
    /// are matched in the same way. An automated decision's When must likewise
    /// match a grounded selection to supply an exact Given. Use it when the examples are meant to
    /// chain, so that one scenario's Then is another's Given. When scenarios
    /// use independent sample data, the extra findings are noise.
    ///
    /// A match does not show that the events of a Given occur together, in
    /// that order, or only once.
    pub fn check_exact_givens(&self) -> Vec<Finding> {
        self.design_report(true).findings
    }

    /// Runs the design check and returns its findings together with the
    /// source candidates it found, including declared origins and derivations.
    ///
    /// With `exact_givens` set, the findings are those of
    /// [`Workflow::check_exact_givens`], and otherwise those of
    /// [`Workflow::check`]. The sources are the same either way.
    pub fn design_report(&self, exact_givens: bool) -> DesignReport {
        let mut audit = self.audit();
        if !exact_givens {
            return audit.finish();
        }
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
        audit.finish()
    }

    fn audit(&self) -> Audit<'_> {
        let known = grounded(self, |f| f.name.as_str());
        let mut audit = Audit {
            report: DesignReport {
                findings: Vec::new(),
                sources: Vec::new(),
                sources_truncated: false,
            },
            incomplete: None,
            remaining: 1_000_000,
            hints: 100_000,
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
                    audit.incomplete =
                        Some("reader comparison limit exceeded; incomplete analysis");
                    break;
                }
            } else {
                audit.contrasts(slice, &mut ExampleGroups::new());
            }
            if audit.slice(self, slice, &known, &readers).is_none() {
                audit.incomplete = Some("schema comparison limit exceeded; incomplete analysis");
                break;
            }
        }
        audit
    }
}
