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

/// What the checker extracted from one binding: its kind, the Rust types
/// behind it, and the shapes of everything it accepts and produces.
///
/// A contract is read from the JSON Schemas of the bound types, the
/// [`Scope`] and any selection made with [`Binding::with_rejections`]. It does
/// not depend on any TEML document. Get one from [`Application::contract`] or
/// [`Application::contracts`] to assert in a test that a type is seen the way
/// you expect, or to print what a binding declares.
///
/// The schemas are trusted. A schema that a custom `Serialize` or
/// `JsonSchema` implementation makes differ from the real wire format
/// produces a contract that differs from the real behavior.
#[derive(Debug)]
pub struct Contract {
    /// Whether the binding is a command, a view or an automation.
    pub kind: Kind,
    /// The Rust type name of the bound command or projector, from
    /// `std::any::type_name`. It identifies the binding to a reader and is not
    /// a stable identifier.
    pub implementation: &'static str,
    /// The Rust type name of the command's state or the projector's context.
    pub state: &'static str,
    /// The bound event type's `Event::event_type_name`, the name its events
    /// are stored under. Two bindings connect only if these are equal.
    pub event_type: &'static str,
    /// The command's name and properties. `None` for a view or an automation.
    pub input: Option<(String, Fields)>,
    /// The events named in [`Scope::history`], with their properties as the
    /// event type deserializes them.
    pub history: Messages,
    /// The events named in [`Scope::outputs`] with their properties as the
    /// event type serializes them. For a view, the one view record. For an
    /// automation, the commands it may select.
    pub outputs: Messages,
    /// The refusals the command declares, with their properties. By default
    /// this is every variant of its refusal type; [`Binding::with_rejections`]
    /// selects a subset. Empty for a view or an automation.
    pub rejections: Messages,
    /// The triggers from [`Scope::sources`].
    pub sources: BTreeSet<String>,
    /// Whether an empty successful result is permitted, from
    /// [`Scope::no_op`].
    pub no_op: bool,
}

/// The result of running one example, with the evidence of what was read.
///
/// Returned by [`Application::run`].
pub struct Execution {
    /// What the code produced, or its refusal.
    pub outcome: Outcome,
    /// The streams the command declared and read, and the Given events that
    /// reached `apply`.
    pub trace: probe::Trace,
}

type Runner = dyn Fn(&Binding, Example) -> Run;
type Run = Pin<Box<dyn Future<Output = Result<Execution, String>>>>;

/// One command, view or automation, made inspectable and runnable.
///
/// A binding holds the [`Contract`] extracted from its types and a function
/// that runs an [`Example`] against the real code. The three kinds have their
/// own constructors: [`Binding::command`] and [`Binding::command_from`] for a
/// command, [`Binding::view`] for a read model and [`Binding::automation`] for
/// a projector that selects commands. Register the result with
/// [`Application::register`].
///
/// # What the bound types must provide
///
/// The checker reads the JSON Schema that `schemars` generates for each type
/// and rejects shapes outside the subset it understands, returning an error
/// from the constructor:
///
/// - An event type, a refusal type and an automation's command type are
///   externally tagged enums, which is serde's default. Each variant is a unit
///   variant or has named fields. The variant name is the event, refusal or
///   command name.
/// - A command input and a view record are structs with named fields.
/// - A field is a string, a boolean, an integer, a list of one of those, or an
///   `Option` of any of those. A string whose schema has the format `uuid`,
///   `date` or `date-time` is reported as `g`, `date` or `dt`. Floating-point
///   numbers, maps, nested structs, lists of optional elements and any schema
///   keyword beyond these are rejected.
///
/// A field whose Rust type has no `JsonSchema` implementation says what it
/// looks like in JSON with a `schemars` attribute, such as
/// `#[schemars(with = "String")]` on a `StreamId`.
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
    /// Binds a command that can be deserialized directly from an example's
    /// When.
    ///
    /// `C` is the command and `name` is the command name a When must carry.
    /// `D` is the command's refusal type: an enum implementing
    /// `std::error::Error` that the command returns through
    /// `CommandError::BusinessRuleViolation`. A refusal is recognized by
    /// downcasting to `D`, never by its message. By default every variant of
    /// `D` is declared as a refusal. If commands share an error enum, use
    /// [`Binding::with_rejections`] to declare only the variants this command
    /// can return. A command that never refuses can bind an empty enum.
    ///
    /// When run, the binding builds the command from the When, appends the
    /// Given events to a fresh in-memory store, and executes the command once
    /// with retries disabled, as [`probe::command`] describes.
    ///
    /// # Errors
    ///
    /// Returns a message if the schema of `C`, `C::Event` or `D` is outside
    /// the supported subset, or if `scope` names an event that is not a
    /// variant of `C::Event`.
    pub fn command<C, D>(name: &str, scope: Scope) -> Result<Self, String>
    where
        C: CommandLogic + JsonSchema + DeserializeOwned + 'static,
        C::Event: JsonSchema,
        D: Error + JsonSchema + Serialize + 'static,
    {
        Self::command_from::<C, C, D>(name, scope, Ok)
    }

    /// Binds a command that is built from a separate input type.
    ///
    /// Use this when the real command cannot derive `Deserialize` and
    /// `JsonSchema`, for example because it borrows a clock or holds a type
    /// with no JSON form. `I` is the input record whose fields are the
    /// command's properties in an example, and `translate` turns it into the
    /// command. Otherwise this behaves as [`Binding::command`].
    ///
    /// `translate` receives the When alone, never the Given or the expected
    /// result. It is trusted: a translation that changes a value makes the
    /// check pass or fail for reasons the model does not show. An `Err` from
    /// it fails the run with that message.
    ///
    /// # Errors
    ///
    /// Returns a message if the schema of `I`, `C::Event` or `D` is outside
    /// the supported subset, or if `scope` names an event that is not a
    /// variant of `C::Event`.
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

    /// Sets the refusals a command may return, by serialized variant name.
    ///
    /// After [`Binding::command`] or [`Binding::command_from`], call
    /// `.with_rejections(["Duplicate".into()].into())?` to declare just
    /// `Duplicate`. An empty set declares that the command never refuses.
    /// Each call replaces the previous selection.
    ///
    /// TEML comparison and coverage require a scenario for each selected
    /// refusal. The command still returns the original enum `D`: if it returns
    /// an unselected variant, [`Application::run`] fails with `undeclared
    /// domain rejection`.
    ///
    /// # Errors
    ///
    /// Returns a message if the binding is not a command or a name is not
    /// a variant in the serialization schema of `D`.
    pub fn with_rejections(mut self, names: BTreeSet<String>) -> Result<Self, String> {
        if self.contract.kind != Kind::Change {
            return Err("only commands can declare domain rejections".into());
        }
        self.contract.rejections = select(&names, &self.rejections)?;
        Ok(self)
    }

    /// Binds a read model as a projector and a query.
    ///
    /// `name` is the view's name and the name of the one record a run
    /// returns. `history` lists the events allowed to reach the projector.
    /// When run, the binding applies the Given events in order to a projector
    /// made by `create`, starting from `P::Context::default()`, and passes
    /// the resulting context to `query`. The record `V` that `query` returns
    /// is the outcome. An `Err` from `query` fails the run.
    ///
    /// The projector is called directly, as [`probe::project`] describes.
    /// `run_projection`, checkpoints and the read model's storage are not
    /// exercised.
    ///
    /// # Errors
    ///
    /// Returns a message if the schema of `P::Event` or `V` is outside the
    /// supported subset, or if `history` names an event that is not a
    /// variant of `P::Event`.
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

    /// Binds an automation as a projector and a work selection.
    ///
    /// `T` is an enum with one variant for each command the automation can
    /// issue. When run, the binding applies the Given events to a projector
    /// made by `create`, as [`Binding::view`] does, and passes the context to
    /// `select_work`. The commands it returns are the outcome, in order. They
    /// are reported and not dispatched: no handler runs and no external effect
    /// is performed by the checker itself.
    ///
    /// In `scope`, `history` lists the events allowed to reach the projector,
    /// `outputs` the commands the automation may select, and `sources` the
    /// automation's own name as `automation:Name`. [`Application::inspect`]
    /// expects a separate command binding for each command named in `outputs`,
    /// with the same command name and with that `automation:Name` among its
    /// sources.
    ///
    /// # Errors
    ///
    /// Returns a message if the schema of `P::Event` or `T` is outside the
    /// supported subset, or if `scope` names an event or command that is not a
    /// variant of the bound type.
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

/// The bindings chosen for checking, each under the name of the slice it
/// implements.
///
/// An application is assembled by hand with [`Application::register`]. The
/// checker does not scan the program for commands, so a command or projector
/// that was not registered is invisible to every check.
/// `Application::default()` is empty.
#[derive(Default)]
pub struct Application(BTreeMap<String, Binding>);

impl Application {
    /// Adds a binding under a slice name.
    ///
    /// The slice name is how [`Application::run`] and a TEML document refer to
    /// the binding. It may differ from the command name given to
    /// [`Binding::command`].
    ///
    /// # Errors
    ///
    /// Returns a message if a binding is already registered under `slice`.
    pub fn register(&mut self, slice: &str, binding: Binding) -> Result<(), String> {
        match self.0.entry(slice.into()) {
            Entry::Occupied(_) => Err(format!("duplicate binding: {slice}")),
            Entry::Vacant(entry) => {
                let _ = entry.insert(binding);
                Ok(())
            }
        }
    }

    /// Returns every slice name with its [`Contract`], in name order.
    pub fn contracts(&self) -> impl Iterator<Item = (&str, &Contract)> {
        self.0
            .iter()
            .map(|(name, binding)| (name.as_str(), &binding.contract))
    }

    /// Returns the [`Contract`] of the binding registered under `slice`, if
    /// there is one.
    pub fn contract(&self, slice: &str) -> Option<&Contract> {
        self.0.get(slice).map(|b| &b.contract)
    }

    /// Audits how the registered bindings connect to each other.
    ///
    /// No code under check runs. The findings, each located at a slice name,
    /// report:
    ///
    /// - an application with no bindings;
    /// - two command bindings with the same command name, or two that can
    ///   commit the same event;
    /// - a command or automation binding with no source in its scope;
    /// - an event in a binding's history that no bound command commits under
    ///   the same event type name and with a compatible shape;
    /// - a command that an automation may select for which no command binding
    ///   exists, or whose binding takes different properties, or does not
    ///   list that automation among its sources;
    /// - a command binding that lists an automation as a source when no bound
    ///   automation selects that command.
    ///
    /// Shapes are compared by property presence, optionality, lists and the
    /// coarse types of [`Fields`], with integers compared by width. Other
    /// schema constraints and custom serde behavior are not seen.
    ///
    /// An empty result means the registered bindings are consistent with each
    /// other. It does not mean that a producer is reachable or that the
    /// application contains every route of the deployed system.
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

    /// Runs one example against the binding registered under `slice`.
    ///
    /// The Given facts are checked against the event type and turned into
    /// events. For a command, the When is checked and turned into the command,
    /// which is executed once, with retries disabled, on a fresh in-memory
    /// store holding the Given events. For a view or an automation the events
    /// are applied to a fresh projector. The result comes back as an
    /// [`Execution`].
    ///
    /// After the run, the result is checked against the binding's [`Contract`]:
    /// every Given event that reached `apply` must be in `history`, every
    /// committed event or selected command must be in `outputs` and fit its
    /// declared shape, an empty successful result needs `no_op`, and a refusal
    /// must be declared in [`Contract::rejections`]. A Given event that never
    /// reached `apply` is allowed even if its name is outside `history`,
    /// provided it is a variant of the bound event type.
    ///
    /// This method compares nothing with an expected result. Assert on the
    /// returned [`Execution::outcome`] yourself.
    ///
    /// # Errors
    ///
    /// Returns a message, and no `Execution`, when
    ///
    /// - no binding is registered under `slice`;
    /// - the When is missing for a command, present for a view or an
    ///   automation, or names a different command;
    /// - a Given or When fact has an unknown name, an unexpected property, or
    ///   a missing or wrongly typed property, or does not deserialize into the
    ///   bound type;
    /// - the command fails with anything other than a refusal, such as a
    ///   store error, a stream it did not declare, or a refusal of a type
    ///   other than the bound one;
    /// - a projector's `apply`, a view's query or an automation's selection
    ///   returns an error;
    /// - the result steps outside the scope as described above.
    ///
    /// The messages leave out application error text and stream IDs.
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
            Outcome::Rejected(fact) => {
                if !contract.rejections.contains_key(&fact.name) {
                    return Err("undeclared domain rejection".into());
                }
                self.rejections[&fact.name].validate(fact)?;
            }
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
