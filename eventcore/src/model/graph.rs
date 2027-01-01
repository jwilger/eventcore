//! Structural checks on the legacy field graph. A seed is an alternative for
//! initialization, not permission to skip validation of an update.

use std::collections::{BTreeMap, BTreeSet};

use super::{
    CheckDiagnostic, CheckOptions, CheckStatus, Descriptor, DescriptorKind, diagnostic_at,
    diagnostic_with_trace_at,
};

type Recipes<'a> = BTreeMap<&'static str, Vec<&'a Descriptor>>;

pub(super) fn invalid_descriptor(descriptor: &Descriptor) -> Option<&'static str> {
    if descriptor.stable_id().trim().is_empty() {
        return Some("descriptor identifier is blank");
    }
    match descriptor.kind {
        DescriptorKind::Field { role, root, .. } => match role {
            "input" | "state" => None,
            "command" | "event" | "read_model" | "effect" | "output" if !root => None,
            _ => Some("unknown field role or root outside input/state"),
        },
        DescriptorKind::Mapping { target, .. } | DescriptorKind::Assumption { target, .. }
            if target.trim().is_empty() =>
        {
            Some("registration target is blank")
        }
        DescriptorKind::Mapping {
            sources,
            temporal_sources,
            ..
        } => {
            if sources.is_empty() || sources.iter().any(|source| source.trim().is_empty()) {
                return Some("mapping requires nonblank sources");
            }
            (sources.len() != temporal_sources.len())
                .then_some("mapping requires one temporal flag per source")
        }
        DescriptorKind::Assumption { .. } => None,
    }
}

type Consumers = BTreeMap<&'static str, Vec<&'static str>>;

pub(super) fn consumers(mappings: &Recipes<'_>) -> Consumers {
    let mut consumers = Consumers::new();
    for recipe in mappings.values().flatten() {
        if let DescriptorKind::Mapping {
            target, sources, ..
        } = recipe.kind
        {
            for &source in sources {
                consumers.entry(source).or_default().push(target);
            }
        }
    }
    consumers
}

// Follow all possible updates, not just the recipe that established a seed.
// Mark each field once so feedback through previous values terminates.
pub(super) fn field_status(
    fields: impl Iterator<Item = &'static str>,
    consumers: &Consumers,
    assumptions: impl Iterator<Item = &'static str>,
) -> BTreeMap<&'static str, CheckStatus> {
    let mut pending: Vec<_> = assumptions.collect();
    let mut assumed = BTreeSet::new();
    while let Some(source) = pending.pop() {
        if assumed.insert(source)
            && let Some(targets) = consumers.get(source)
        {
            pending.extend(targets);
        }
    }
    fields
        .map(|field| {
            let status = if assumed.contains(field) {
                CheckStatus::Assumed
            } else {
                CheckStatus::Verified
            };
            (field, status)
        })
        .collect()
}

// Keep one deterministic consumer chain, not a path per possible consumer.
const TRACE_LIMIT: usize = 8;

fn dependency_trace(
    consumers: &Consumers,
    mut field: &'static str,
    missing: Option<&str>,
) -> Vec<String> {
    let mut trace = Vec::new();
    if let Some(source) = missing {
        trace.push(source.to_owned());
    }
    while trace.len() < TRACE_LIMIT && !trace.iter().any(|item| item == field) {
        trace.push(field.to_owned());
        let Some(&consumer) = consumers.get(field).and_then(|targets| targets.first()) else {
            break;
        };
        field = consumer;
    }
    trace.reverse();
    trace
}

pub(super) fn validate(
    fields: &BTreeMap<&'static str, &Descriptor>,
    mappings: &Recipes<'_>,
    assumptions: &Recipes<'_>,
    consumers: &Consumers,
    options: &CheckOptions,
    errors: &mut Vec<CheckDiagnostic>,
) {
    let mut grounded = BTreeSet::new();
    for (&field, descriptor) in fields {
        if matches!(descriptor.kind, DescriptorKind::Field { root: true, .. }) {
            let _ = grounded.insert(field);
        } else if !mappings.contains_key(field) && !assumptions.contains_key(field) {
            errors.push(diagnostic_with_trace_at(
                "ECM003",
                field,
                "non-root modeled field has no declared producer",
                match descriptor.kind {
                    DescriptorKind::Field { role: "input", .. } =>
                        "add a mapping, mark an external input #[model(origin)], or declare #[model(assumption = \"name\")]",
                    DescriptorKind::Field { role: "state", .. } =>
                        "add a mapping or declare an initial value such as #[model(default)]",
                    _ => "add a mapping targeting this field or, for a struct field, declare #[model(assumption = \"name\")]",
                },
                dependency_trace(consumers, field, None),
                descriptor.location(),
            ));
        }
    }
    for boundary in assumptions.values().flatten() {
        let DescriptorKind::Assumption { name, target, .. } = boundary.kind else {
            continue;
        };
        if options.allow_all_assumptions || options.allowed_assumptions.contains(name) {
            let _ = grounded.insert(target);
        } else {
            errors.push(diagnostic_at(
                "ECM008", name, format!("assumption boundary for `{target}` is not enabled"),
                format!("use `CheckOptions::default().allow_assumption(\"{name}\")` or replace it with a mapping"),
                boundary.location(),
            ));
        }
    }

    let mut same_step = BTreeMap::new();
    let mut delayed = Vec::new();
    for recipe in mappings.values().flatten() {
        let DescriptorKind::Mapping {
            name,
            target,
            sources,
            temporal_sources,
            ..
        } = recipe.kind
        else {
            continue;
        };
        for (&source, &previous) in sources.iter().zip(temporal_sources) {
            if !fields.contains_key(source) {
                errors.push(diagnostic_with_trace_at(
                    "ECM004",
                    name,
                    format!("mapping source `{source}` is not a modeled field"),
                    "derive a modeled component for the source owner or correct the mapping path",
                    dependency_trace(consumers, target, Some(source)),
                    recipe.location(),
                ));
            } else if previous {
                delayed.push((source, target, *recipe));
            } else {
                same_step
                    .entry(target)
                    .or_insert_with(Vec::new)
                    .push((source, *recipe));
            }
        }
    }

    report_cycles(&same_step, errors);
    propagate_seeds(mappings, &mut grounded);
    for (source, target, recipe) in delayed {
        if !grounded.contains(source) {
            errors.push(diagnostic_with_trace_at(
                "ECM007",
                recipe.stable_id(),
                format!("temporal source `{source}` has no grounded non-temporal seed"),
                "provide an initial recipe derived without previous values",
                vec![target.to_owned(), source.to_owned()],
                recipe.location(),
            ));
        }
    }
}

// Compute the least fixed point even if same-step cycles invalidate the graph.
// Each grounded field discharges each of its source occurrences exactly once.
fn propagate_seeds(mappings: &Recipes<'_>, grounded: &mut BTreeSet<&'static str>) {
    let mut waiting = BTreeMap::new();
    let mut pending = Vec::new();
    for recipe in mappings.values().flatten() {
        let DescriptorKind::Mapping {
            target,
            sources,
            temporal_sources,
            ..
        } = recipe.kind
        else {
            continue;
        };
        if temporal_sources.contains(&true) {
            continue;
        }
        for &source in sources {
            waiting
                .entry(source)
                .or_insert_with(Vec::new)
                .push(pending.len());
        }
        pending.push((target, sources.len()));
    }
    let mut ready: Vec<_> = grounded.iter().copied().collect();
    while let Some(field) = ready.pop() {
        for &index in waiting.get(field).into_iter().flatten() {
            let (target, remaining) = &mut pending[index];
            *remaining -= 1;
            if *remaining == 0 && grounded.insert(*target) {
                ready.push(*target);
            }
        }
    }
}

// Iterative DFS keeps long chains off the call stack.
fn report_cycles(
    edges: &BTreeMap<&'static str, Vec<(&'static str, &Descriptor)>>,
    errors: &mut Vec<CheckDiagnostic>,
) {
    let mut visited = BTreeSet::new();
    let mut active = BTreeMap::new();
    for &start in edges.keys() {
        if !visited.insert(start) {
            continue;
        }
        let _ = active.insert(start, 0);
        let mut stack = vec![(start, edges[start].iter())];
        while let Some((field, remaining)) = stack.last_mut() {
            let Some(&(source, recipe)) = remaining.next() else {
                let _ = active.remove(field);
                let _ = stack.pop();
                continue;
            };
            if let Some(&start) = active.get(source) {
                // Bound both work and storage per back edge. Retain the closing edge.
                let mut cycle = &stack[start..];
                let mut trace = Vec::new();
                if cycle.len() >= TRACE_LIMIT {
                    trace.push(source.to_owned());
                    trace.push("...".to_owned());
                    cycle = &cycle[cycle.len() - (TRACE_LIMIT - 3)..];
                }
                trace.extend(cycle.iter().map(|(field, _)| (*field).to_owned()));
                trace.push(source.to_owned());
                errors.push(diagnostic_with_trace_at(
                    "ECM006", recipe.stable_id(), format!("mapping closes a same-step cycle through `{source}`"),
                    "break the cycle or use `previous(...)` with an independent seed for carried state",
                    trace, recipe.location(),
                ));
            } else if visited.insert(source)
                && let Some(next) = edges.get(source)
            {
                let _ = active.insert(source, stack.len());
                stack.push((source, next.iter()));
            }
        }
    }
}
