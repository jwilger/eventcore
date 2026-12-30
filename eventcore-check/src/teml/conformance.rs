use std::collections::{BTreeMap, BTreeSet};

use super::{Slice, Workflow};
use crate::{Application, Contract, Fact, Finding, Kind, Outcome};

/// Counts are per scenario, not per assertion. A successful example does not
/// clear any design or contract finding. Traces index the original Given lists.
#[derive(Debug, Default)]
pub struct Report {
    pub passed: usize,
    pub total: usize,
    pub findings: Vec<Finding>,
    /// Indexed by slice name and zero-based scenario position, never by display label.
    pub traces: BTreeMap<(String, usize), crate::probe::Trace>,
    pub coverage: Vec<Coverage>,
    /// (Binding, event) pairs permitted by the implementation but never observed
    /// reaching `apply` in a passing scenario. A Given alone isn't a read.
    pub unexercised_history: BTreeSet<(String, String)>,
}

/// Distinguish exercising one declared output from proving all combinations.
#[derive(Debug, PartialEq, Eq)]
pub struct Coverage {
    pub binding: String,
    pub variant: String,
    pub specified: bool,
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
    /// Check translated results using the same partial property assertions, ordered
    /// sequences and refusal names as [`Workflow::run`]. Propagate infrastructure
    /// failures separately: neither an empty result nor a refusal represents one.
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
    /// Compare this exact set of slices against an independently composed
    /// application. No inferred negative permission from an omitted Given.
    pub fn compare(&self, app: &Application) -> Vec<Finding> {
        let mut issues = app.inspect();
        let mut automated: BTreeMap<_, Vec<&Slice>> = BTreeMap::new();
        for (name, slice) in &self.slices {
            if slice.kind == Kind::Automation {
                let candidates = automated.entry(&slice.subject).or_default();
                if let Some(first) = candidates.first() {
                    issues.push(Finding::new(
                        &slice.at,
                        format!(
                            "ambiguous automated command {} also declared at {}",
                            slice.subject, first.at
                        ),
                    ));
                }
                candidates.push(slice);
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

    /// Run the examples even when structural findings remain, but never run a
    /// different revision. Use only trusted, isolated application bindings:
    /// arbitrary Rust code can still perform effects. No fallback setup values.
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
