//! Local witnesses only. No inference about which events a command actually folds.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::{Names, Scenario};
use crate::{Fact, Fields, Kind, Outcome};

#[derive(Clone)]
pub(super) enum Boundary<'a> {
    When,
    Given(usize),
    Excluded(usize, String),
    Observation(std::rc::Rc<BTreeSet<&'a str>>),
}

#[derive(Clone)]
pub(super) struct Input<'a> {
    pub fact: &'a Fact,
    pub fields: &'a Fields,
    pub boundary: Boundary<'a>,
    // Update selections refer to the *destination*, not the event property.
    pub update: Option<&'a Names>,
}

impl Input<'_> {
    fn label(&self) -> String {
        match &self.boundary {
            Boundary::When => format!("When {}", self.fact.name),
            Boundary::Given(i) | Boundary::Excluded(i, _) => {
                format!("Given[{i}] {}", self.fact.name)
            }
            Boundary::Observation(_) => format!("observed {}", self.fact.name),
        }
    }

    fn exposed(&self, key: &str) -> bool {
        match &self.boundary {
            Boundary::Observation(keys) => keys.contains(key),
            _ => self.fields.contains_key(key),
        }
    }
}

// Use bounded comparisons even for long repeated strings or nested records.
fn equal(a: &Value, b: &Value, remaining: &mut usize) -> Option<bool> {
    *remaining = remaining.checked_sub(1)?;
    match (a, b) {
        (Value::String(a), Value::String(b)) => {
            *remaining = remaining.checked_sub(a.len().min(b.len()) / 64)?;
            Some(a == b)
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                return Some(false);
            }
            for (x, y) in a.iter().zip(b) {
                if !equal(x, y, remaining)? {
                    return Some(false);
                }
            }
            Some(true)
        }
        (Value::Object(a), Value::Object(b)) => {
            if a.len() != b.len() {
                return Some(false);
            }
            for (key, x) in a {
                let Some(y) = b.get(key) else {
                    return Some(false);
                };
                if !equal(x, y, remaining)? {
                    return Some(false);
                }
            }
            Some(true)
        }
        _ => Some(a == b),
    }
}

pub(super) struct Contrast<'a> {
    at: &'a str,
    command: &'a str,
    key: &'a str,
    outputs: &'a [Fact],
}

impl<'a> Contrast<'a> {
    pub(super) fn between(
        first: &'a Scenario,
        case: &'a Scenario,
        fields: &Fields,
        remaining: &mut usize,
    ) -> Option<Option<Self>> {
        let (Some(left), Some(right), Outcome::Success(outputs)) =
            (&first.example.when, &case.example.when, &first.expected)
        else {
            return Some(None);
        };
        let a = &first.example.given;
        let b = &case.example.given;
        if a.len() != b.len() {
            return Some(None);
        }
        for (x, y) in a.iter().zip(b) {
            if x.name != y.name || !equal(&x.data, &y.data, remaining)? {
                return Some(None);
            }
        }
        let l = left.data.as_object()?;
        let r = right.data.as_object()?;
        if l.len() != r.len() {
            return Some(None);
        }
        let mut changed = None;
        for (key, x) in l {
            let Some(y) = r.get(key) else {
                return Some(None);
            };
            if !equal(x, y, remaining)? {
                if changed.is_some() || !fields.contains_key(key) {
                    return Some(None);
                }
                changed = Some(key);
            }
        }
        Some(changed.map(|key| Self {
            at: &first.at,
            command: &left.name,
            key,
            outputs,
        }))
    }

    fn hint(
        &self,
        index: usize,
        output: &Fact,
        key: &str,
        value: &Value,
        remaining: &mut usize,
    ) -> Option<String> {
        let other = self.outputs.get(index)?;
        if other.name != output.name {
            return None;
        }
        let (kind, change) = if equal(other.data.get(key)?, value, remaining)? {
            ("possible default", "unchanged")
        } else {
            ("possible derivation", "changed")
        };
        Some(format!(
            "{kind}: compared with {}, only When {}.{} varied; assertion {change}. Default rule or missing control input?",
            self.at, self.command, self.key
        ))
    }
}

pub(super) enum Evidence {
    Supplied(String),
    Open(String),
}

// Compute shared context once per input/output pair, not once per field.
// An asserted observation can contradict identity even if it cannot supply it.
pub(super) struct Candidate<'a> {
    input: &'a Input<'a>,
    disagreement: Option<&'a str>,
}

pub(super) fn candidates<'a>(
    inputs: &'a [Input<'a>],
    case: &Scenario,
    output: &Fact,
    remaining: &mut usize,
) -> Option<Vec<Candidate<'a>>> {
    *remaining = remaining.checked_sub(inputs.len())?;
    let mut result = Vec::new();
    // The caller has scoped observations to one reader and exact history.
    // Splitting the same view over multiple specs cannot erase shared context.
    let mut conflicts = BTreeMap::new();
    for input in inputs {
        let mut disagreement = None;
        for (key, value) in input.fact.data.as_object()? {
            *remaining = remaining.checked_sub(1)?;
            for context in case.example.when.iter().chain([output]) {
                if let Some(other) = context.data.get(key)
                    && !equal(value, other, remaining)?
                {
                    disagreement = Some(key.as_str());
                    break;
                }
            }
            if disagreement.is_some() {
                break;
            }
        }
        if let Boundary::Observation(_) = input.boundary
            && let Some(field) = disagreement
        {
            let _ = conflicts.insert(&input.fact.name, field);
        }
        result.push(Candidate {
            input,
            disagreement,
        });
    }
    for candidate in &mut result {
        if let Some(field) = conflicts.get(&candidate.input.fact.name) {
            candidate.disagreement = Some(*field);
        }
    }
    Some(result)
}

pub(super) struct Assertion<'a> {
    pub kind: Kind,
    pub output: &'a Fact,
    pub index: usize,
    pub key: &'a str,
    pub ty: &'a str,
    pub value: &'a Value,
}

impl Assertion<'_> {
    pub(super) fn examine(
        &self,
        inputs: &[Candidate<'_>],
        contrasts: &[Contrast<'_>],
        remaining: &mut usize,
        hints: &mut usize,
    ) -> Option<Evidence> {
        let mut aliases = BTreeSet::new();
        let mut conflict = None;
        let mut available = None;
        let mut same_name = None;
        let mut excluded = None;
        let mut eligible = Vec::new();
        for candidate in inputs {
            *remaining = remaining.checked_sub(1)?;
            let input = candidate.input;
            if let Boundary::Excluded(_, reason) = &input.boundary {
                excluded = Some(format!("{} {reason}", input.label()));
                continue;
            }
            if input.update.is_some_and(|keys| !keys.contains(self.key)) {
                excluded = Some(format!(
                    "{} update excludes {}.{}",
                    input.label(),
                    self.output.name,
                    self.key
                ));
                continue;
            }
            if input.exposed(self.key)
                && let Some(value) = input.fact.data.get(self.key)
            {
                same_name = Some(input.label());
                if input.fields[self.key] == self.ty && equal(value, self.value, remaining)? {
                    if let Some(other) = candidate.disagreement {
                        conflict = Some(format!("{}.{}", input.label(), other));
                    } else {
                        return Some(Evidence::Supplied(format!(
                            "{}.{}",
                            input.label(),
                            self.key
                        )));
                    }
                }
            }
            eligible.push(candidate);
        }
        // Only unmatched assertions need an alias search.
        for candidate in eligible {
            let input = candidate.input;
            for (key, v) in input.fact.data.as_object()? {
                *remaining = remaining.checked_sub(1)?;
                if !input.exposed(key) {
                    continue;
                }
                let _ = available.get_or_insert_with(|| input.label());
                if key == self.key
                    || v.is_null()
                    || input.fields[key].trim_end_matches('?') != self.ty.trim_end_matches('?')
                    || !equal(v, self.value, remaining)?
                {
                    continue;
                }
                if let Some(other) = candidate.disagreement {
                    let _ = conflict.get_or_insert_with(|| format!("{}.{}", input.label(), other));
                } else if aliases.len() < 3 {
                    let _ = aliases.insert(format!("{}.{}", input.label(), key));
                }
            }
        }
        let ask = match self.kind {
            Kind::View => "calculation, initial value or missing query input?",
            Kind::Change => "calculated or initialized, or is a control input missing?",
            Kind::Automation => "derived from the observed view or missing selector input?",
        };
        let message = if !aliases.is_empty() {
            let label = if aliases.len() == 1 {
                "possible rename"
            } else {
                "ambiguous matches"
            };
            format!(
                "{label}: {} (example equality only); {ask}",
                aliases.into_iter().collect::<Vec<_>>().join(", ")
            )
        } else if let Some(field) = conflict {
            format!(
                "insufficient evidence: conflict on {field}; same subject and revision, or a transformation?"
            )
        } else if let Some(hint) = contrasts
            .iter()
            .find_map(|c| c.hint(self.index, self.output, self.key, self.value, hints))
        {
            hint
        } else if let Some(source) = same_name {
            format!(
                "insufficient evidence: {source}.{} differs in value, context or type; {ask}",
                self.key
            )
        } else if let Some(source) = available {
            format!("insufficient evidence: {source} available; {ask}")
        } else {
            let why = excluded
                .as_deref()
                .unwrap_or("no eligible supplied properties");
            format!("missing path: {why}; {ask}")
        };
        Some(Evidence::Open(message))
    }
}

#[cfg(test)]
mod tests {
    use super::equal;
    use serde_json::json;

    #[test]
    fn comparing_nested_literals_charges_for_each_node_and_long_text() {
        // Object + list + string + two full 64-byte blocks.
        let record = json!({"moves": ["a".repeat(128)]});
        let mut remaining = 5;
        assert_eq!(equal(&record, &record, &mut remaining), Some(true));
        assert_eq!(remaining, 0);
        assert_eq!(equal(&record, &record, &mut 4), None);
        assert_eq!(equal(&record, &json!({"other": []}), &mut 5), Some(false));
    }
}
