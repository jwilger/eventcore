#![cfg(feature = "experimental-teml")]

use eventcore_check::teml::Workflow;

const ROOT: &str = r"apiVersion: teml.org/v-beta-001
systems: [Scheduler]
types:
  - Plan: {moves: 'Placement[]', parent: 'Plan?'}
  - Placement: {key: s, above: 's?', mode: Mode}
  - Mode: {enum: [Before, After]}
slices:
  - Apply:
      trigger: {system: Scheduler}
      command: {Apply: {plan: Plan}}
      events: [{Applied: {plan: Plan}}]
      specs:
        - name: first placement
          given: []
          when: {Apply: {plan: {moves: [{key: A, mode: After}, {key: B, mode: Before, above: A}], parent: {moves: [], parent: null}}}}
          then: [{Applied: {plan: {moves: [{key: A}]}}}]
";

#[test]
fn a_named_record_is_not_an_unknown_type_or_an_unbounded_schema_expansion() {
    // Given a forward reference and finite instances of a recursive declaration,
    // When the setup is complete and the assertion partial, no fields are invented.
    let check = |source: &str| Workflow::parse(source).unwrap().check();
    assert_eq!(check(ROOT), []);
    // Then a single wrong leaf is localized, even in a list or nested record.
    for (from, to, problem) in [
        (
            "mode: Before",
            "mode: Unknown",
            "Apply.plan.moves[1].mode: incompatible example type Mode",
        ),
        (
            "above: A",
            "above: 3",
            "Apply.plan.moves[1].above: incompatible example type s?",
        ),
        (
            "parent: null",
            "parent: false",
            "Apply.plan.parent.parent: incompatible example type Plan",
        ),
        (
            "key: A, mode: After",
            "key: A",
            "Apply.plan.moves[0].mode: partial setup",
        ),
        (
            "{key: A}",
            "{typo: A}",
            "Applied.plan.moves[0]: unexpected property typo",
        ),
        (
            "{key: A}",
            "{key: 9}",
            "Applied.plan.moves[0].key: incompatible example type s",
        ),
        (
            "{key: A}",
            "true",
            "Applied.plan.moves[0]: incompatible example type Placement",
        ),
        (
            "moves: []",
            "moves: true",
            "Apply.plan.parent.moves: incompatible example type Placement[]",
        ),
    ] {
        let issues = check(&ROOT.replace(from, to));
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].at.ends_with("first placement"));
        assert!(issues[0].message.contains(problem), "{issues:?}");
    }
}

#[test]
fn declaration_gaps_are_not_reported_as_bad_values() {
    // Given an unsupported leaf type, even when no instance supplies it,
    // Then report the limitation at the declaration, not once per example.
    for (ty, why) in [
        ("dec?", "outside"),
        ("any?", "outside"),
        ("Absent[]?", "unresolved"),
    ] {
        let source = ROOT.replace(
            "parent: 'Plan?'",
            &format!("parent: 'Plan?', estimate: '{ty}'"),
        );
        let issues = Workflow::parse(&source).unwrap().check();
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].at.ends_with("types.Plan"));
        assert!(issues[0].message.contains(why));
        assert!(issues[0].message.contains(&format!("estimate: {ty}")));
    }
}

#[test]
fn records_cannot_shadow_another_type_or_mix_enum_and_object_syntax() {
    for extra in [
        "Mode: {}",
        "Plan: {}",
        "Plan: {enum: [X]}",
        "any: {}",
        "s: {}",
        "'T?': {}",
        "'T[]': {}",
        "T: {enum: [X], field: s}",
    ] {
        let source = ROOT.replace("slices:", &format!("  - {extra}\nslices:"));
        assert!(Workflow::parse(&source).is_err(), "{extra}");
    }
}

#[test]
fn a_profile_gap_does_not_mask_bad_primitive_values() {
    // Given a list of records containing both supported and limited types,
    let source = ROOT
        .replace("key: s,", "key: s, active: 'bool?', cost: 'dec?',")
        .replace("mode: After", "mode: After, active: false, cost: 2.5")
        .replace("mode: Before", "mode: Before, active: 1, cost: true");
    // When one item has incorrect JSON types, report both bad fields there
    // in addition to the declaration-level lack of exact decimal support.
    let issues = Workflow::parse(&source).unwrap().check();
    assert_eq!(issues.len(), 3, "{issues:?}");
    for message in [
        "outside the checking profile: cost: dec?",
        "Apply.plan.moves[1].active: incompatible example type bool?",
        "Apply.plan.moves[1].cost: incompatible example type dec?",
    ] {
        assert!(
            issues.iter().any(|issue| issue.message.contains(message)),
            "{issues:?}"
        );
    }
}
