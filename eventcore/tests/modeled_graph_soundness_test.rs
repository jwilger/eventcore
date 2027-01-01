#![cfg(feature = "experimental-model-check")]

use eventcore::{
    ModelInput, ModelOutput, mapping,
    model::{CheckOptions, CheckStatus, Descriptor as D, FieldValue, check, check_descriptors},
};

#[derive(ModelInput)]
struct Request {
    #[model(origin)]
    amount: u64,
}

#[derive(ModelOutput)]
struct Receipt {
    amount: u64,
}

mapping! { CopyAmount: Request.amount => Receipt.amount using copy; }

#[test]
fn verified_describes_the_linked_graph_not_use_of_a_mapping() {
    // Given a linked copy recipe and an actual input.
    let request = Request::model_builder().amount(25).build();
    // When the builder receives a value unrelated to the recipe.
    let receipt = Receipt::model_builder()
        .amount(FieldValue::from_value(999))
        .build();
    // Then the graph still passes: the checker never observed construction.
    assert_ne!(request.as_ref().amount, receipt.as_ref().amount);
    assert_eq!(check().unwrap().status, CheckStatus::Verified);
}

#[test]
fn one_named_source_can_supply_multiple_fields_without_claiming_other_names() {
    // Given assumption names that also identify a field and a mapping.
    let mut graph = vec![
        D::field("input", "Input.x", true),
        D::field("read_model", "Row.x", false),
        D::field("read_model", "Row.y", false),
        D::field("output", "View.x", false),
        D::mapping("native", &["Row.x"], "View.x", &[false]),
        D::assumption("native", "Row.x"),
        D::assumption("native", "Row.y"),
        D::assumption("Input.x", "Row.y"),
    ];
    // When both names are permitted, then all three pairs are valid.
    let options = CheckOptions::default()
        .allow_assumption("native")
        .allow_assumption("Input.x");
    assert_eq!(
        check_descriptors(&graph, options.clone()).unwrap().status,
        CheckStatus::Assumed
    );

    // Only the same pair registered twice is a duplicate.
    graph.push(D::assumption("native", "Row.x"));
    let error = check_descriptors(&graph, options).unwrap_err();
    assert_eq!(error.diagnostics.len(), 1);
    let duplicate = &error.diagnostics[0];
    assert_eq!(duplicate.code, "ECM002");
    assert_eq!(duplicate.subject, "native");
    assert!(duplicate.message.contains("Row.x"));
    assert!(duplicate.help.contains("assumption"));
}

#[test]
fn field_status_follows_every_branch_including_temporal_updates_but_not_upstream() {
    // Given an independently seeded recurrence with one assumed update source.
    let mut graph = [
        D::field("input", "I", true),
        D::field("read_model", "A", false),
        D::field("state", "S", true),
        D::field("output", "V", false),
        D::field("output", "W", false),
        D::field("output", "X", false),
        D::mapping("update", &["I", "A"], "S", &[false, false]),
        D::mapping("previous", &["S"], "V", &[true]),
        D::mapping("loop", &["V"], "S", &[true]),
        D::mapping("alternative", &["I"], "V", &[false]),
        D::mapping("unrelated", &["I"], "W", &[false]),
        D::mapping("fanout", &["A"], "X", &[false]),
        D::assumption("native", "A"),
    ];
    // When checking either order, then all and only reachable fields are assumed.
    for _ in 0..2 {
        let report =
            check_descriptors(&graph, CheckOptions::default().allow_assumptions()).unwrap();
        use CheckStatus::{Assumed, Verified};
        assert_eq!(
            report.field_status,
            std::collections::BTreeMap::from([
                ("A", Assumed),
                ("I", Verified),
                ("S", Assumed),
                ("V", Assumed),
                ("W", Verified),
                ("X", Assumed),
            ])
        );
        graph.reverse();
    }
}

#[test]
fn missing_producer_help_names_markers_the_field_accepts() {
    // Given unproduced fields with different roles.
    for role in [
        "input",
        "command",
        "event",
        "read_model",
        "effect",
        "output",
        "state",
    ] {
        let field = D::field(role, "Owner.x", false);
        // When checking, then only applicable remedies are suggested.
        let error = check_descriptors(&[field], CheckOptions::default()).unwrap_err();
        let diagnostic = &error.diagnostics[0];
        assert_eq!(diagnostic.code, "ECM003");
        assert!(diagnostic.help.contains("mapping"));
        assert_eq!(diagnostic.help.contains("origin"), role == "input");
        assert_eq!(diagnostic.help.contains("default"), role == "state");
        assert_eq!(diagnostic.help.contains("assumption"), role != "state");
    }
}

#[test]
fn unused_event_help_suggests_a_consumer_not_a_nonexistent_marker() {
    // Given a valid but unconsumed event.
    let graph = [
        D::field("event", "Event.x", false),
        D::assumption("external", "Event.x"),
    ];
    // When inspecting the warning, then its remedy is a real mapping.
    let report = check_descriptors(&graph, CheckOptions::default().allow_assumptions()).unwrap();
    let warning = report
        .warnings
        .iter()
        .find(|warning| warning.code == "ECM103")
        .unwrap();
    assert_eq!(
        warning.help,
        "consume a struct field in a downstream mapping; enum payloads are targets only"
    );
}

#[test]
fn recurrence_requires_an_independent_seed_regardless_of_names_or_order() {
    // Given the same recurrence in both lexical orientations.
    for (field, source) in [("A", &["A"][..]), ("Z", &["Z"][..])] {
        let mut graph = vec![
            D::field("read_model", field, false),
            D::field("read_model", "B", false),
            D::mapping("step", &["B"], field, &[false]),
            D::mapping("lag", source, "B", &[true]),
        ];
        // When no independent seed exists, neither edge is a same-step cycle.
        let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
        assert_eq!(error.diagnostics.len(), 1);
        assert_eq!(error.diagnostics[0].code, "ECM007");
        graph.reverse();
        assert_eq!(
            check_descriptors(&graph, CheckOptions::default())
                .unwrap_err()
                .diagnostics,
            error.diagnostics
        );

        // Then a transitive seed suffices, even though B initially has no value.
        graph.extend([
            D::field("input", "I", true),
            D::field("event", "E", false),
            D::mapping("emit", &["I"], "E", &[false]),
            D::mapping("seed", &["I", "E"], field, &[false, false]),
        ]);
        assert_eq!(
            check_descriptors(&graph, CheckOptions::default())
                .unwrap()
                .status,
            CheckStatus::Verified
        );
    }
}

#[test]
fn a_seed_cannot_borrow_a_previous_value_through_an_intermediate_field() {
    // Given an apparent seed with one grounded and one delayed dependency.
    let graph = [
        D::field("input", "I", true),
        D::field("read_model", "A", false),
        D::field("read_model", "B", false),
        D::mapping("lag", &["A"], "B", &[true]),
        D::mapping("seed", &["I", "B"], "A", &[false, false]),
    ];
    // When checking all inputs, then the delayed source remains ungrounded.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert_eq!(error.diagnostics[0].code, "ECM007");
}

#[test]
fn mutual_delays_need_independent_initial_values() {
    // Given two fields that each read the other's previous value.
    let mut graph = vec![
        D::field("read_model", "A", false),
        D::field("read_model", "B", false),
        D::mapping("lag_a", &["A"], "B", &[true]),
        D::mapping("lag_b", &["B"], "A", &[true]),
    ];
    // When neither is seeded, then both delayed inputs fail.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert_eq!(
        error.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
        ["ECM007", "ECM007"]
    );
    // An allowed boundary can ground A, and a same-step mapping can then seed B.
    graph.extend([
        D::assumption("external", "A"),
        D::mapping("seed_b", &["A"], "B", &[false]),
    ]);
    assert_eq!(
        check_descriptors(&graph, CheckOptions::default().allow_assumption("external"))
            .unwrap()
            .status,
        CheckStatus::Assumed
    );
}

#[test]
fn roots_and_accepted_assumptions_do_not_hide_other_recipes() {
    // Given a rooted state with two boundaries and two broken updates.
    let graph = [
        D::field("state", "S", true),
        D::assumption("native", "S"),
        D::assumption("other", "S"),
        D::mapping("missing", &["unknown"], "S", &[false]),
        D::mapping("loop", &["S"], "S", &[false]),
    ];
    // When only one boundary is enabled, then all three failures remain visible.
    let error =
        check_descriptors(&graph, CheckOptions::default().allow_assumption("native")).unwrap_err();
    assert_eq!(
        error
            .diagnostics
            .iter()
            .map(|d| (d.code, d.subject.as_str()))
            .collect::<Vec<_>>(),
        [
            ("ECM004", "missing"),
            ("ECM006", "loop"),
            ("ECM008", "other")
        ]
    );
    assert_eq!(
        check_descriptors(&graph[..3], CheckOptions::default().allow_assumptions())
            .unwrap()
            .status,
        CheckStatus::Assumed
    );
}

#[test]
fn a_same_step_cycle_is_invalid_even_with_a_seed_and_temporal_alternative() {
    // Given an otherwise seeded recurrence with another same-step recipe.
    let graph = [
        D::field("state", "A", true),
        D::field("read_model", "B", false),
        D::mapping("step", &["B"], "A", &[false]),
        D::mapping("lag", &["A"], "B", &[true]),
        D::mapping("ordinary", &["A"], "B", &[false]),
    ];
    // When all alternatives are inspected, then the ordinary cycle fails.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert_eq!(error.diagnostics[0].code, "ECM006");
    assert_eq!(error.diagnostics[0].trace, ["A", "B", "A"]);
}

#[test]
fn a_same_step_cycle_does_not_change_seed_propagation() {
    // Given the same cycle in both lexical orientations, with a delayed consumer.
    for (field, source) in [("A", &["A"][..]), ("Z", &["Z"][..])] {
        let mut graph = vec![
            D::field("input", "I", true),
            D::field("read_model", field, false),
            D::field("read_model", "B", false),
            D::field("output", "C", false),
            D::mapping("forward", source, "B", &[false]),
            D::mapping("back", &["B"], field, &[false]),
            D::mapping("lag", &["B"], "C", &[true]),
        ];
        // Without an independent seed, both errors apply.
        let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
        assert_eq!(
            error.diagnostics.iter().map(|d| d.code).collect::<Vec<_>>(),
            ["ECM006", "ECM007"]
        );

        // When a seed reaches B through the cycle, only the cycle remains invalid.
        graph.push(D::mapping("seed", &["I"], field, &[false]));
        let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
        assert_eq!(error.diagnostics.len(), 1);
        assert_eq!(error.diagnostics[0].code, "ECM006");
    }
}

#[test]
fn overlapping_cycles_keep_bounded_traces_with_the_closing_edge() {
    // Given a chain with a back edge to its first field at every step.
    let mut graph = Vec::new();
    for (field, name, sources) in [
        ("A", "a", &["B", "A"]),
        ("B", "b", &["C", "A"]),
        ("C", "c", &["D", "A"]),
        ("D", "d", &["E", "A"]),
        ("E", "e", &["F", "A"]),
        ("F", "f", &["G", "A"]),
        ("G", "g", &["H", "A"]),
        ("H", "h", &["I", "A"]),
        ("I", "i", &["J", "A"]),
    ] {
        graph.push(D::field("state", field, true));
        graph.push(D::mapping(name, sources, field, &[false, false]));
    }
    graph.push(D::field("input", "J", true));
    // When reporting cycles, then long traces retain both ends without copying the chain.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert!(
        error
            .diagnostics
            .iter()
            .all(|d| d.code == "ECM006" && d.trace.len() <= 8)
    );
    let deep = error.diagnostics.iter().find(|d| d.subject == "i").unwrap();
    assert_eq!(deep.trace, ["A", "...", "E", "F", "G", "H", "I", "A"]);
}

#[test]
fn missing_dependencies_include_a_representative_consumer_chain() {
    // Given a consumer downstream of both kinds of missing dependency.
    let mut graph = [
        D::field("output", "View", false),
        D::field("event", "Event", false),
        D::field("state", "State", false),
        D::mapping("render", &["Event"], "View", &[false]),
        D::mapping("emit", &["State", "Unknown"], "Event", &[false, false]),
    ];
    // When registration order changes, then the dependency context stays stable.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert_eq!(error.diagnostics[0].trace, ["View", "Event", "State"]);
    assert_eq!(error.diagnostics[1].trace, ["View", "Event", "Unknown"]);
    graph.reverse();
    assert_eq!(
        check_descriptors(&graph, CheckOptions::default())
            .unwrap_err()
            .diagnostics,
        error.diagnostics
    );
}

#[test]
fn missing_producer_trace_keeps_the_nearest_eight_fields() {
    // Given a long derivation starting at a missing state field.
    let mut graph = Vec::new();
    for (mapping, name, source) in [
        ("ab", "B", &["A"][..]),
        ("bc", "C", &["B"][..]),
        ("cd", "D", &["C"][..]),
        ("de", "E", &["D"][..]),
        ("ef", "F", &["E"][..]),
        ("fg", "G", &["F"][..]),
        ("gh", "H", &["G"][..]),
        ("hi", "I", &["H"][..]),
    ] {
        graph.push(D::field("output", name, false));
        graph.push(D::mapping(mapping, source, name, &[false]));
    }
    // When the checker reports the unknown A, then only its nearest consumers fit.
    let error = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    assert_eq!(
        error.diagnostics[0].trace,
        ["H", "G", "F", "E", "D", "C", "B", "A"]
    );
}

#[test]
fn invalid_descriptors_cannot_supply_evidence() {
    // Given independently malformed declarations, including both mask directions.
    for invalid in [
        D::mapping("short", &["I"], "I", &[]),
        D::mapping("long", &["I"], "I", &[true, false]),
        D::mapping("empty", &[], "I", &[]),
        D::mapping(" ", &["I"], "I", &[true]),
        D::mapping("blank_source", &[" "], "I", &[false]),
        D::mapping("blank_target", &["I"], "", &[false]),
        D::assumption("native", " "),
        D::assumption("", "I"),
        D::field("input", " ", true),
        D::field("unknown", "X", true),
        D::field("output", "X", true),
    ] {
        // When checking even permissively, then each declaration fails validation.
        let error = check_descriptors(
            &[D::field("input", "I", true), invalid],
            CheckOptions::default().allow_assumptions(),
        )
        .unwrap_err();
        assert!(error.diagnostics.iter().any(|d| d.code == "ECM009"));
    }
}

#[test]
fn conflicting_roles_cannot_overwrite_a_field() {
    // Given a label shared by two roles.
    let mut graph = [D::field("input", "X", true), D::field("output", "X", false)];
    // When registration order changes, then the duplicate remains the same error.
    let first = check_descriptors(&graph, CheckOptions::default()).unwrap_err();
    graph.reverse();
    assert_eq!(first.diagnostics[0].code, "ECM002");
    assert_eq!(
        first.diagnostics,
        check_descriptors(&graph, CheckOptions::default())
            .unwrap_err()
            .diagnostics
    );
}
