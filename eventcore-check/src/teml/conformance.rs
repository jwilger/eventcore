use std::collections::{BTreeMap, BTreeSet};

use super::{Slice, Workflow};
use crate::{Application, Contract, Fact, Finding, Kind, Outcome};

/// The result of running every scenario of a [`Workflow`] against an
/// [`Application`].
///
/// Returned by [`Workflow::run`]. A scenario that passes clears no finding
/// from the design check or the contract comparison, which are separate.
#[derive(Debug, Default)]
pub struct Report {
    /// The number of scenarios whose result matched.
    pub passed: usize,
    /// The number of scenarios in the document.
    pub total: usize,
    /// One finding for each scenario that did not pass, located at the
    /// scenario, with the reason: a result that differs, a run that failed,
    /// a step outside the binding's scope, or a missing binding.
    pub findings: Vec<Finding>,
    /// The [`Trace`](crate::probe::Trace) of each scenario that executed,
    /// keyed by slice name and the scenario's zero-based index in that slice.
    /// The indices in a trace refer to the scenario's own Given list.
    pub traces: BTreeMap<(String, usize), crate::probe::Trace>,
    /// One row for each event, refusal and no-op that a binding declares.
    pub coverage: Vec<Coverage>,
    /// Pairs of slice name and event name where the binding's scope allows
    /// the event into `apply` and no passing scenario caused it to arrive
    /// there. An event that merely appears in a Given does not count.
    pub unexercised_history: BTreeSet<(String, String)>,
}

/// Whether one result that a binding declares was exercised by a scenario.
///
/// A covered row means one example of that result passed. It does not mean
/// every input that leads to the result was tried.
#[derive(Debug, PartialEq, Eq)]
pub struct Coverage {
    /// The slice name the binding is registered under.
    pub binding: String,
    /// The declared result: `output:Name` for an event a command may commit
    /// or a command an automation may select, `error:Name` for a refusal, or
    /// `no-op` for an empty successful result.
    pub variant: String,
    /// Whether some scenario of the slice expects this result.
    pub specified: bool,
    /// Whether some scenario that expects this result passed.
    pub passed: bool,
}

fn signatures(outcome: &Outcome) -> Vec<String> {
    match outcome {
        Outcome::Rejected(error) => vec![format!("error:{}", error.name)],
        Outcome::Success(items) if items.is_empty() => vec!["no-op".into()],
        Outcome::Success(items) => items.iter().map(|f| format!("output:{}", f.name)).collect(),
    }
}

fn declarations(c: &Contract) -> impl Iterator<Item = String> + '_ {
    c.outputs
        .keys()
        .map(|n| format!("output:{n}"))
        .chain(alternatives(c))
}

fn alternatives(c: &Contract) -> impl Iterator<Item = String> + '_ {
    c.rejections
        .keys()
        .map(|n| format!("error:{n}"))
        .chain(c.no_op.then(|| "no-op".to_owned()))
}

// TEML examples may omit assertions. Do not match an explicit null with a
// missing key. Lists and event/command sequences retain length and order.
fn check_fact(actual: &Fact, expected: &Fact) -> Result<(), String> {
    if actual.name != expected.name {
        return Err(format!(
            "expected {}, observed {}",
            expected.name, actual.name
        ));
    }
    if let Some(assertions) = expected.data.as_object() {
        for (key, value) in assertions {
            if actual.data.get(key) != Some(value) {
                return Err(format!("{}.{} differs or is absent", expected.name, key));
            }
        }
    }
    Ok(())
}

fn assertions(actual: &Outcome, expected: &Outcome) -> Result<(), String> {
    match (actual, expected) {
        (Outcome::Rejected(a), Outcome::Rejected(e)) => check_fact(a, e),
        (Outcome::Success(a), Outcome::Success(e)) if a.len() == e.len() => {
            for (i, (a, e)) in a.iter().zip(e).enumerate() {
                check_fact(a, e).map_err(|m| format!("Then[{i}]: {m}"))?;
            }
            Ok(())
        }
        _ => Err(format!(
            "expected {:?}, observed {:?}",
            signatures(expected),
            signatures(actual)
        )),
    }
}

impl super::Scenario {
    /// Compares a result with what the scenario's Then asserts.
    ///
    /// The comparison is the one [`Workflow::run`] uses. The kind of result
    /// must match: a refusal for an expected refusal, a success otherwise. A
    /// refusal is matched by name alone. For a success, the number, names and
    /// order of the records must match, and within each record every property
    /// the scenario lists must be present with exactly that value. Properties
    /// the scenario omits are not checked, and a property the scenario gives
    /// as `null` is not matched by an absent one.
    ///
    /// Report an infrastructure failure from your adapter as its own error.
    /// Neither an empty success nor a refusal stands for one.
    ///
    /// # Errors
    ///
    /// Returns a message that names the first difference.
    pub fn check_outcome(&self, actual: &Outcome) -> Result<(), String> {
        assertions(actual, &self.expected)
    }
}

impl Slice {
    fn compare(&self, c: &Contract, model: &Workflow, issues: &mut Vec<Finding>) {
        let at = &self.at;
        if self.kind != c.kind {
            issues.push(Finding::new(at, "binding kind differs"));
            return;
        }
        if c.sources != self.triggers {
            issues.push(Finding::new(at, "input authorities differ"));
        }
        let examples: BTreeSet<_> = self
            .scenarios
            .iter()
            .flat_map(|s| &s.example.given)
            .map(|f| &f.name)
            .collect();
        for (name, shape) in &c.history {
            if model.event(name) != Some(shape) {
                issues.push(Finding::new(
                    at,
                    format!("missing or different historical schema: {name}"),
                ));
            }
            if !examples.contains(name) {
                issues.push(Finding::new(
                    at,
                    format!("history not represented in Given: {name}"),
                ));
            }
            if self.kind == Kind::View
                && !model
                    .producers
                    .get(name)
                    .is_some_and(|p| model.slices[p].updates.contains_key(&self.subject))
            {
                issues.push(Finding::new(
                    at,
                    format!(
                        "no update of {} declared by producer of {name}",
                        self.subject
                    ),
                ));
            }
        }
        // An out-of-scope Given might demonstrate isolation rather than a read.
        // Only the real replay can distinguish those cases.
        match self.kind {
            Kind::Change => {
                self.check_command(c, issues);
                for case in &self.scenarios {
                    if let Outcome::Rejected(error) = &case.expected
                        && !c.rejections.contains_key(&error.name)
                    {
                        issues.push(Finding::new(
                            &case.at,
                            format!("no typed rejection {}", error.name),
                        ));
                    }
                }
            }
            Kind::View | Kind::Automation => {
                let expected = if self.kind == Kind::View {
                    model.views.get(&self.subject)
                } else {
                    self.command.as_ref()
                };
                if !expected.is_some_and(|fields| c.outputs.iter().eq([(&self.subject, fields)])) {
                    issues.push(Finding::new(
                        at,
                        format!("output contract differs: {}", self.subject),
                    ));
                }
            }
        }
        let covered: BTreeSet<_> = self
            .scenarios
            .iter()
            .flat_map(|s| signatures(&s.expected))
            .collect();
        for variant in declarations(c) {
            if !covered.contains(&variant) {
                issues.push(Finding::new(at, format!("no scenario for {variant}")));
            }
        }
        if !c.no_op && covered.contains("no-op") {
            issues.push(Finding::new(at, "no-op missing from binding"));
        }
    }

    fn check_command(&self, c: &Contract, issues: &mut Vec<Finding>) {
        if !c.input.as_ref().is_some_and(|(name, fields)| {
            name == &self.subject && Some(fields) == self.command.as_ref()
        }) {
            issues.push(Finding::new(
                &self.at,
                format!("command input differs: {}", self.subject),
            ));
        }
        if c.outputs != self.events {
            issues.push(Finding::new(&self.at, "committed event contract differs"));
            for event in c.outputs.keys().filter(|e| !self.events.contains_key(*e)) {
                issues.push(Finding::new(
                    &self.at,
                    format!("undeclared committed event: {event}"),
                ));
            }
        }
    }
}

// Automation examples observe work selection, not the handler's replay or
// decision. Only its committed events are modeled.
fn check_handler(name: &str, c: &Contract, candidates: &[&Slice], issues: &mut Vec<Finding>) {
    for slice in candidates {
        slice.check_command(c, issues);
        if c.sources != slice.triggers {
            issues.push(Finding::new(name, "automated command authority differs"));
        }
    }
    for event in c.history.keys() {
        issues.push(Finding::new(
            name,
            format!("uncovered handler history: {event}"),
        ));
    }
    for variant in alternatives(c) {
        issues.push(Finding::new(name, format!("no scenario for {variant}")));
    }
}

impl Workflow {
    /// Compares the document with the bindings of an application, without
    /// running anything.
    ///
    /// The result starts with the findings of [`Application::inspect`]. Then
    /// each slice is compared with the binding registered under the slice's
    /// name, and the findings report:
    ///
    /// - a slice with no binding, and a binding that is not a slice of the
    ///   document;
    /// - a binding of a different kind, or whose sources differ from the
    ///   slice's triggers;
    /// - for a command: a command name or properties that differ, and events
    ///   the binding may commit that differ from the slice's events;
    /// - for a view or an automation: an output record that differs from the
    ///   declared view or command;
    /// - an event in the binding's history whose properties differ from the
    ///   document's, or which appears in no Given of the slice;
    /// - for a view: an event in the binding's history whose producing slice
    ///   does not list the view among the views it updates;
    /// - a refusal a scenario expects that is missing from the bound refusal
    ///   type or excluded from this command's declared subset;
    /// - an event, a refusal or a no-op the binding declares for which the
    ///   slice has no scenario. By default every refusal variant counts;
    ///   [`crate::Binding::with_rejections`] narrows the selection;
    /// - a scenario that expects an empty success when the binding's scope
    ///   has `no_op` set to `false`;
    /// - a command that more than one automation slice issues.
    ///
    /// With `x-eventcore-handler`, the named binding is checked as a separate
    /// change slice. Otherwise a command binding without its own slice can
    /// handle work selected by an automation. Its command properties, events
    /// and sources are compared with that slice, but its history and refusals
    /// remain uncovered because selection never runs a handler.
    ///
    /// A Given that holds an event outside the binding's history is not a
    /// finding: it may be there to show that the event is not read, which
    /// only a run can tell.
    pub fn compare(&self, app: &Application) -> Vec<Finding> {
        let mut issues = app.inspect();
        let mut automated: BTreeMap<_, Vec<&Slice>> = BTreeMap::new();
        let mut selectors = BTreeMap::new();
        for (name, slice) in &self.slices {
            if slice.kind == Kind::Automation {
                if let Some(first) = selectors.insert(&slice.subject, slice) {
                    issues.push(Finding::new(
                        &slice.at,
                        format!(
                            "ambiguous automated command {} also declared at {}",
                            slice.subject, first.at
                        ),
                    ));
                }
                if slice.handler.is_none() {
                    automated.entry(&slice.subject).or_default().push(slice);
                }
            }
            if let Some(c) = app.contract(name) {
                slice.compare(c, self, &mut issues);
            } else {
                issues.push(Finding::new(&slice.at, "no executable binding"));
            }
        }
        for (name, c) in app.contracts() {
            if self.slices.contains_key(name) {
                continue;
            }
            if let Some((input, _)) = &c.input
                && let Some(candidates) = automated.remove(input)
            {
                check_handler(name, c, &candidates, &mut issues);
            } else {
                issues.push(Finding::new(name, "binding not in workflow"));
            }
        }
        for (name, candidates) in automated {
            for slice in candidates {
                issues.push(Finding::new(
                    &slice.at,
                    format!("missing automated command handler for {name}"),
                ));
            }
        }
        issues
    }

    /// Runs every scenario against the application's bindings.
    ///
    /// Each scenario runs as [`Application::run`] describes, and its result
    /// is compared with the scenario's Then by the rules of
    /// [`Scenario::check_outcome`](super::Scenario::check_outcome). A scenario
    /// that fails, cannot run, or has no binding becomes a finding in the
    /// [`Report`], and the run continues with the next.
    ///
    /// This method calls neither [`Workflow::check`] nor
    /// [`Workflow::compare`], and it runs the scenarios whatever those would
    /// report.
    ///
    /// The bindings execute real application code. Run trusted code with
    /// synthetic data and without production credentials.
    ///
    /// # Errors
    ///
    /// Returns a message, without running anything, if `approved_revision`
    /// differs from [`Workflow::revision`]. The check stops a test from
    /// passing against a model that changed without review, provided the
    /// approved value is kept where the code change cannot also change it.
    /// Passing `workflow.revision()` defeats it.
    pub async fn run(&self, app: &Application, approved_revision: &str) -> Result<Report, String> {
        self.require_revision(approved_revision)?;
        let mut report = Report {
            total: self.scenario_count(),
            unexercised_history: app
                .contracts()
                .flat_map(|(name, c)| {
                    c.history
                        .keys()
                        .map(move |event| (name.to_owned(), event.clone()))
                })
                .collect(),
            ..Report::default()
        };
        let mut passed = BTreeSet::new();
        let mut specified = BTreeSet::new();
        for (name, slice) in &self.slices {
            for (index, case) in slice.scenarios.iter().enumerate() {
                if let Some(contract) = app.contract(name) {
                    if contract.kind != slice.kind {
                        report
                            .findings
                            .push(Finding::new(&case.at, "binding kind differs"));
                        continue;
                    }
                    if let Some((command, _)) = &contract.input
                        && command != &slice.subject
                    {
                        report
                            .findings
                            .push(Finding::new(&case.at, "logical command differs"));
                        continue;
                    }
                }
                let variants = signatures(&case.expected).into_iter().map(|v| (name, v));
                specified.extend(variants.clone());
                let result = match app.observe(name, case.example.clone()).await {
                    Err(e) => Err(e),
                    Ok((execution, validation)) => {
                        let result =
                            validation.and_then(|()| case.check_outcome(&execution.outcome));
                        if result.is_ok() {
                            for &i in &execution.trace.applied {
                                let event = &case.example.given[i].name;
                                let _ = report
                                    .unexercised_history
                                    .remove(&(name.clone(), event.clone()));
                            }
                        }
                        let _ = report.traces.insert((name.clone(), index), execution.trace);
                        result
                    }
                };
                if let Err(message) = result {
                    report.findings.push(Finding::new(&case.at, message));
                } else {
                    report.passed += 1;
                    passed.extend(variants);
                }
            }
        }
        for (name, c) in app.contracts() {
            for variant in declarations(c) {
                let key = (&name.to_owned(), variant.clone());
                report.coverage.push(Coverage {
                    binding: name.into(),
                    variant,
                    specified: specified.contains(&key),
                    passed: passed.contains(&key),
                });
            }
        }
        Ok(report)
    }
}
