use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::error::Error;
use std::future::Future;
use std::pin::Pin;

use eventcore_types::{CommandError, CommandLogic, Event, Projector};
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::shape::{Record, Variants, select};
use crate::{Example, Fact, Fields, Finding, Kind, Messages, Outcome, Scope, probe, shape};

fn output_schema() -> SchemaSettings {
    SchemaSettings::default().for_serialize()
}

/// Extracted independently of TEML. The Rust type names identify the concrete
/// boundaries for inspection, not persistent IDs. Schemas and adapters are trusted.
#[derive(Debug)]
pub struct Contract {
    pub kind: Kind,
    pub implementation: &'static str,
    pub state: &'static str,
    /// Default EventCore reader filter and persisted event type identity.
    pub event_type: &'static str,
    pub input: Option<(String, Fields)>,
    pub history: Messages,
    pub outputs: Messages,
    pub rejections: Messages,
    pub sources: BTreeSet<String>,
    pub no_op: bool,
}

pub struct Execution {
    pub outcome: Outcome,
    pub trace: probe::Trace,
}

type Runner = dyn Fn(&Binding, Example) -> Run;
type Run = Pin<Box<dyn Future<Output = Result<Execution, String>>>>;

/// An inspectable binding can only be created together with executable code.
pub struct Binding {
    contract: Contract,
    input: Option<Record>,
    history: Variants,
    outputs: Variants,
    rejections: Variants,
    run: Box<Runner>,
}

fn history<E: Event>(given: Vec<Fact>, variants: &Variants) -> Result<Vec<E>, String> {
    given
        .into_iter()
        .map(|given| {
            let record = variants
                .get(&given.name)
                .ok_or_else(|| format!("unknown history: {}", given.name))?;
            record.validate(&given)?;
            let value = if record.unit {
                Value::String(given.name.clone())
            } else {
                serde_json::json!({(&given.name): given.data})
            };
            let event: E = serde_json::from_value(value)
                .map_err(|_| format!("cannot construct historical {}", given.name))?;
            // An omitted default may be filled, but a supplied identity or
            // payload must not silently change before the probe sees it.
            let encoded = fact(&event)?;
            if encoded.name != given.name
                || given
                    .data
                    .as_object()
                    .expect("validated record")
                    .iter()
                    .any(|(key, value)| encoded.data.get(key) != Some(value))
            {
                return Err(format!("constructing {} changed Given data", given.name));
            }
            Ok(event)
        })
        .collect()
}

fn encode<T: Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|_| "logical output serialization failed".into())
}

fn fact<T: Serialize>(value: T) -> Result<Fact, String> {
    match encode(value)? {
        Value::String(name) => Ok(Fact::new(name, serde_json::json!({}))),
        other => Fact::tagged(other),
    }
}

fn tagged<T: Serialize>(values: Vec<T>) -> Result<Outcome, String> {
    values
        .into_iter()
        .map(fact)
        .collect::<Result<_, _>>()
        .map(Outcome::Success)
}

impl Binding {
    /// Run the real command on a fresh store. `D` is the domain rejection
    /// enum, downcast by type, never via Display. Use a separate input DTO
    /// and `command_from` when the command needs a trusted translation.
    pub fn command<C, D>(name: &str, scope: Scope) -> Result<Self, String>
    where
        C: CommandLogic + JsonSchema + DeserializeOwned + 'static,
        C::Event: JsonSchema,
        D: Error + JsonSchema + Serialize + 'static,
    {
        Self::command_from::<C, C, D>(name, scope, Ok)
    }

    /// The translation receives only the logical When, never Then or the
    /// Given history. It is an explicit trust boundary, not a purity proof.
    pub fn command_from<I, C, D>(
        name: &str,
        scope: Scope,
        translate: fn(I) -> Result<C, String>,
    ) -> Result<Self, String>
    where
        I: JsonSchema + DeserializeOwned + 'static,
        C: CommandLogic + 'static,
        C::Event: JsonSchema,
        D: Error + JsonSchema + Serialize + 'static,
    {
        let input = shape::record::<I>(SchemaSettings::default().for_deserialize())?;
        let history_shapes =
            shape::variants::<C::Event>(SchemaSettings::default().for_deserialize())?;
        let outputs = shape::variants::<C::Event>(output_schema())?;
        let rejections = shape::variants::<D>(output_schema())?;
        let contract = Contract {
            kind: Kind::Change,
            implementation: std::any::type_name::<C>(),
            state: std::any::type_name::<C::State>(),
            event_type: C::Event::event_type_name(),
            input: Some((name.into(), input.logical())),
            history: select(&scope.history, &history_shapes)?,
            outputs: select(&scope.outputs, &outputs)?,
            rejections: select(rejections.keys(), &rejections)?,
            sources: scope.sources,
            no_op: scope.no_op,
        };
        let run = Box::new(move |binding: &Binding, example: Example| -> Run {
            let given = history(example.given, &binding.history);
            Box::pin(async move {
                let when = example.when.ok_or("missing command")?;
                let input = serde_json::from_value(when.data)
                    .map_err(|_| "cannot construct command input")?;
                let observed = probe::command(translate(input)?, given?).await?;
                let outcome = match observed.result {
                    Ok(events) => tagged(events)?,
                    Err(CommandError::BusinessRuleViolation(error)) => {
                        let domain = error
                            .downcast_ref::<D>()
                            .ok_or("unexpected rejection type")?;
                        Outcome::Rejected(fact(domain)?)
                    }
                    Err(_) => return Err("execution failed outside domain decision".into()),
                };
                Ok(Execution {
                    outcome,
                    trace: observed.trace,
                })
            })
        });
        Ok(Self {
            contract,
            input: Some(input),
            history: history_shapes,
            outputs,
            rejections,
            run,
        })
    }

    /// Replay a fresh projector and query its context. Persistence is not exercised.
    pub fn view<P, V>(
        name: &str,
        history: BTreeSet<String>,
        create: fn() -> P,
        query: fn(P::Context) -> Result<V, String>,
    ) -> Result<Self, String>
    where
        P: Projector,
        P::Event: Event + JsonSchema,
        P::Context: Default,
        P::Error: std::fmt::Debug,
        V: Serialize + JsonSchema + 'static,
    {
        let outputs = BTreeMap::from([(name.to_owned(), shape::record::<V>(output_schema())?)]);
        let name = name.to_owned();
        Self::projection(
            Kind::View,
            Scope {
                history,
                outputs: BTreeSet::from([name.clone()]),
                ..Scope::default()
            },
            outputs,
            create,
            move |state| {
                Ok(Outcome::Success(vec![Fact::new(
                    &name,
                    encode(query(state)?)?,
                )]))
            },
        )
    }

    /// Replay the input projection, then run actual work selection. Observe
    /// intended commands without dispatching them or performing external effects.
    pub fn automation<P, T>(
        scope: Scope,
        create: fn() -> P,
        select_work: fn(P::Context) -> Result<Vec<T>, String>,
    ) -> Result<Self, String>
    where
        P: Projector,
        P::Event: Event + JsonSchema,
        P::Context: Default,
        P::Error: std::fmt::Debug,
        T: Serialize + JsonSchema + 'static,
    {
        let outputs = shape::variants::<T>(output_schema())?;
        Self::projection(Kind::Automation, scope, outputs, create, move |state| {
            tagged(select_work(state)?)
        })
    }

    fn projection<P: Projector>(
        kind: Kind,
        scope: Scope,
        outputs: Variants,
        create: fn() -> P,
        observe: impl Fn(P::Context) -> Result<Outcome, String> + Clone + 'static,
    ) -> Result<Self, String>
    where
        P::Event: Event + JsonSchema,
        P::Context: Default,
        P::Error: std::fmt::Debug,
    {
        let history_shapes =
            shape::variants::<P::Event>(SchemaSettings::default().for_deserialize())?;
        let contract = Contract {
            kind,
            implementation: std::any::type_name::<P>(),
            state: std::any::type_name::<P::Context>(),
            event_type: P::Event::event_type_name(),
            input: None,
            history: select(&scope.history, &history_shapes)?,
            outputs: select(&scope.outputs, &outputs)?,
            rejections: Messages::new(),
            sources: scope.sources,
            no_op: scope.no_op,
        };
        let run = Box::new(move |binding: &Binding, example: Example| -> Run {
            let given = history(example.given, &binding.history);
            let observe = observe.clone();
            Box::pin(async move {
                let observed = probe::project(create(), given?).await?;
                Ok(Execution {
                    outcome: observe(observed.result)?,
                    trace: observed.trace,
                })
            })
        });
        Ok(Self {
            contract,
            input: None,
            history: history_shapes,
            outputs,
            rejections: Variants::new(),
            run,
        })
    }
}

/// Explicit composition, not a scan of all code linked into the binary.
#[derive(Default)]
pub struct Application(BTreeMap<String, Binding>);

impl Application {
    pub fn register(&mut self, slice: &str, binding: Binding) -> Result<(), String> {
        match self.0.entry(slice.into()) {
            Entry::Occupied(_) => Err(format!("duplicate binding: {slice}")),
            Entry::Vacant(entry) => {
                let _ = entry.insert(binding);
                Ok(())
            }
        }
    }

    pub fn contracts(&self) -> impl Iterator<Item = (&str, &Contract)> {
        self.0
            .iter()
            .map(|(name, binding)| (name.as_str(), &binding.contract))
    }

    pub fn contract(&self, slice: &str) -> Option<&Contract> {
        self.0.get(slice).map(|b| &b.contract)
    }

    /// Audit declared connections. Not a claim that a producer is reachable
    /// or that this registry includes every route in the deployment. Each automation
    /// command needs a separate Change binding with the same logical input name.
    /// Checks field presence, nullability, lists and coarse scalar types (including
    /// integer formats), not arbitrary schema constraints or custom Serde behavior.
    pub fn inspect(&self) -> Vec<Finding> {
        let mut issues = vec![];
        if self.0.is_empty() {
            issues.push(Finding::new("application", "no executable bindings"));
        }
        let mut events = BTreeMap::new();
        let mut commands = BTreeMap::new();
        let mut issued = BTreeSet::new();
        for (name, binding) in &self.0 {
            let contract = &binding.contract;
            if let (Some((command, _)), Some(input)) = (&contract.input, &binding.input) {
                if commands
                    .insert(command, (input, &contract.sources))
                    .is_some()
                {
                    issues.push(Finding::new(
                        name,
                        format!("ambiguous handler for {command}"),
                    ));
                }
                for event in contract.outputs.keys() {
                    if events
                        .insert(event, (contract.event_type, &binding.outputs[event]))
                        .is_some()
                    {
                        issues.push(Finding::new(name, format!("ambiguous producer of {event}")));
                    }
                }
            }
            if contract.kind != Kind::View && contract.sources.is_empty() {
                issues.push(Finding::new(name, "input authority not identified"));
            }
            if contract.kind == Kind::Automation {
                for source in &contract.sources {
                    for command in contract.outputs.keys() {
                        let _ = issued.insert((source, command));
                    }
                }
            }
        }
        for (name, binding) in &self.0 {
            let contract = &binding.contract;
            if let Some((command, _)) = &contract.input {
                for source in &contract.sources {
                    if source.starts_with("automation:") && !issued.contains(&(source, command)) {
                        issues.push(Finding::new(
                            name,
                            format!("missing {source} issuing {command}"),
                        ));
                    }
                }
            }
            if contract.kind == Kind::Automation {
                for command in contract.outputs.keys() {
                    match commands.get(command) {
                        Some((input, allowed)) if input.accepts(&binding.outputs[command]) => {
                            for source in contract.sources.difference(allowed) {
                                issues.push(Finding::new(
                                    name,
                                    format!("handler for {command} does not declare {source}"),
                                ));
                            }
                        }
                        _ => issues.push(Finding::new(
                            name,
                            format!("missing or incompatible command handler for {command}"),
                        )),
                    }
                }
            }
            for event in contract.history.keys() {
                let input = &binding.history[event];
                if !events.get(event).is_some_and(|&(event_type, output)| {
                    event_type == contract.event_type
                        && input.unit == output.unit
                        && input.accepts(output)
                }) {
                    issues.push(Finding::new(
                        name,
                        format!("missing or incompatible producer for {event}"),
                    ));
                }
            }
        }
        issues
    }

    /// Check outcomes and replay scope against observed `apply` calls. Unread
    /// fixture facts are allowed; an empty stream read is still recorded.
    pub async fn run(&self, slice: &str, example: Example) -> Result<Execution, String> {
        let (execution, validation) = self.observe(slice, example).await?;
        validation?;
        Ok(execution)
    }

    // Keep replay evidence even when post-execution scope checks fail.
    pub(crate) async fn observe(
        &self,
        slice: &str,
        example: Example,
    ) -> Result<(Execution, Result<(), String>), String> {
        let binding = self.0.get(slice).ok_or("missing executable binding")?;
        let contract = &binding.contract;
        if contract.input.as_ref().map(|i| &i.0) != example.when.as_ref().map(|i| &i.name) {
            return Err("wrong command or unexpected When".into());
        }
        if let (Some(input), Some(when)) = (&binding.input, &example.when) {
            input.validate(when)?;
        }
        let names: Vec<_> = example.given.iter().map(|f| f.name.clone()).collect();
        let execution = (binding.run)(binding, example).await?;
        let validation = binding.validate(&execution, &names);
        Ok((execution, validation))
    }
}

impl Binding {
    fn validate(&self, execution: &Execution, names: &[String]) -> Result<(), String> {
        let contract = &self.contract;
        for &index in &execution.trace.applied {
            let name = names.get(index).ok_or("invalid replay index")?;
            if !contract.history.contains_key(name) {
                return Err(format!("undeclared history reached fold: {name}"));
            }
        }
        match &execution.outcome {
            Outcome::Rejected(fact) => self
                .rejections
                .get(&fact.name)
                .ok_or("undeclared domain rejection")?
                .validate(fact)?,
            Outcome::Success(items) => {
                if items.is_empty() && !contract.no_op {
                    return Err("undeclared no-op".into());
                }
                for item in items {
                    if !contract.outputs.contains_key(&item.name) {
                        return Err(format!("undeclared output: {}", item.name));
                    }
                    self.outputs[&item.name].validate(item)?;
                }
            }
        }
        Ok(())
    }
}
