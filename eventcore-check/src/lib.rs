//! Experimental offline checks of a **selected** application boundary. No global
//! registry, production hooks or inference of Rust function purity.
//!
//! Enable `experimental-check` to compose [`Application`] from real commands
//! and projectors, inspect contracts, check wiring and run isolated examples.
//! `experimental-teml` includes those APIs plus pinned workflow scenarios.

#![cfg(feature = "experimental-check")]

mod application;
pub mod probe;
mod shape;

pub use application::{Application, Binding, Contract, Execution};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Logical property names and types. `?` marks optional, `[]` a list.
pub type Fields = BTreeMap<String, String>;
/// Logical message name to its fields.
pub type Messages = BTreeMap<String, Fields>;

/// One logical event, command, error or view. Adapters use externally tagged
/// event enums and plain records for command inputs and view results.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Fact {
    pub name: String,
    pub data: Value,
}

impl Fact {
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

/// Only an explicit domain rejection can match a rejection specification.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Success(Vec<Fact>),
    Rejected(Fact),
}

/// Not every event present in the fixture must be read. In particular a
/// different tenant's history can be there to demonstrate isolation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Example {
    pub given: Vec<Fact>,
    pub when: Option<Fact>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Change,
    View,
    Automation,
}

/// Per-slice capability limits. These are checked against the actual enum and
/// observed calls. They do not prove that every branch uses a particular fact.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// Event variants permitted to reach the fold (including ignored events).
    pub history: BTreeSet<String>,
    /// Event variants the command may commit, or commands the automation may issue.
    pub outputs: BTreeSet<String>,
    /// Explicit trigger authorities (`system:WorkOS`, `screen:Editor`, etc.).
    pub sources: BTreeSet<String>,
    /// Successful empty result is a separate outcome.
    pub no_op: bool,
}

/// An issue names its evidence, not a claim about unobserved execution.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Finding {
    pub at: String,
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
