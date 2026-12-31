//! Workshop checks concern the source examples, not whether an application passes them.
#![cfg(feature = "experimental-teml")]

use std::fs;

use eventcore_check::{Finding, teml::Workflow};

fn check(source: &str) -> Vec<Finding> {
    Workflow::parse(source).unwrap().check()
}

fn expect_finding(findings: &[Finding], at: &str, details: &[&str]) {
    assert!(
        findings
            .iter()
            .any(|f| f.at.contains(at) && details.iter().all(|detail| f.message.contains(detail))),
        "expected {details:?} at {at}, got {findings:#?}"
    );
}

const READINGS: &str = r"
apiVersion: teml.org/v-beta-001
systems: [Meter]
slices:
  - Record:
      trigger: { system: Meter }
      command: { Record: { value: int } }
      events: [{ Recorded: { value: int, change: int } }]
      specs:
        - name: next reading
          given: [{ Recorded: { value: 3, change: 3 } }]
          when: { Record: { value: 5 } }
          then: [{ Recorded: { change: 2 } }]
        - name: first reading
          given: []
          when: { Record: { value: 3 } }
          then: [{ Recorded: { value: 3 } }]
";

#[test]
fn an_update_and_a_command_with_the_same_name_are_not_view_evidence() {
    // Given a view updated by Record, but no example of reading it.
    let source = READINGS
        .replace("slices:", "views: [{Record: {value: int}}]\nslices:")
        .replace("      specs:", "      views: [Record]\n      specs:");
    // When checking the otherwise covered model, then ask about the missing view.
    expect_finding(&check(&source), "Record", &["no view slice"]);
}

#[test]
fn cli_separates_clean_findings_and_usage_failures() {
    // Given standard TEML fixtures, when invoked as a CI check, then distinguish
    // structural questions from a usage failure; neither may exit successfully.
    let run = |args: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_eventcore-check"))
            .args(args)
            .output()
            .unwrap()
    };
    assert_eq!(run(&[]).status.code(), Some(2));
    assert_eq!(
        run(&["--exact-givens", "tests/fixtures/admission.teml.yaml"])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        run(&["tests/fixtures/approval.teml.yaml"]).status.code(),
        Some(0)
    );
    let release = run(&["tests/fixtures/release.teml.yaml"]);
    assert_eq!(release.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&release.stderr).contains("automation Then"));
    assert!(String::from_utf8_lossy(&release.stdout).contains("not proved"));
}

#[test]
fn grouped_questions_preserve_every_location_and_the_exit_code() {
    // Given two scenarios with the same workshop question, even a label that looks
    // like another location must not change how diagnostics are grouped.
    let file = std::env::temp_dir().join(format!("ec-grouped-{}.yaml", std::process::id()));
    let source = READINGS
        .replace(
            "then: [{ Recorded: { value: 3 } }]",
            "then: [{ Recorded: { value: 3, change: 3 } }]",
        )
        .replace("change: int", "change: int, baseline: int")
        .replace("change: 2", "change: 2, baseline: 0")
        .replace(
            "then: [{ Recorded: { value: 3, change: 3",
            "then: [{ Recorded: { value: 3, change: 3, baseline: 0",
        )
        .replace("first reading", "first reading.specs[3]");
    fs::write(&file, source).unwrap();
    let run = |flags: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_eventcore-check"))
            .args(flags)
            .arg(&file)
            .output()
            .unwrap()
    };
    // When switching between raw and grouped output,
    let raw = run(&[]);
    let grouped = run(&["--grouped"]);
    let exact = run(&["--exact-givens", "--grouped"]);
    fs::remove_file(file).unwrap();
    // Then report one copy of each question with all occurrences still visible.
    let question = "Recorded.baseline: no direct source";
    assert_eq!(raw.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(raw.stderr)
            .unwrap()
            .matches(question)
            .count(),
        2
    );
    for result in [grouped, exact] {
        assert_eq!(result.status, raw.status);
        let text = String::from_utf8(result.stderr).unwrap();
        assert_eq!(text.matches(question).count(), 1);
        assert!(text.contains(".specs[0] next reading"));
        assert!(text.contains(".specs[1] first reading.specs[3]"));
        assert!(text.contains("partial setup"));
    }
}

#[test]
fn concrete_witnesses_cannot_borrow_a_seed_from_another_revision() {
    // Given two correlated histories, only rev-1 has an independent first fact.
    let yaml = include_str!("fixtures/approval.teml.yaml");
    assert_eq!(Workflow::parse(yaml).unwrap().check_exact_givens(), []);
    let cycle = yaml.replace(
        "  - ApproveRevision:",
        r"        - name: use rev-2 approval as its own evidence
          given: [{RevisionApproved: {revision: rev-2, change: change-1}}]
          when: {RecordEvidence: {change: change-1, revision: rev-2}}
          then: [{EvidenceRecorded: {change: change-1, revision: rev-2}}]
  - ApproveRevision:",
    );
    let cycle = cycle.replace(
        "        - name: evidence for",
        r"        - name: approve rev-2
          given: [{EvidenceRecorded: {revision: rev-2, change: change-1}}]
          when: {ApproveRevision: {change: change-1, revision: rev-2}}
          then: [{RevisionApproved: {change: change-1, revision: rev-2}}]
        - name: evidence for",
    );
    // When the types all have producers, but the concrete facts depend on each other.
    let model = Workflow::parse(&cycle).unwrap();
    assert_eq!(model.check(), []);
    let findings = model.check_exact_givens();
    // Then neither occurrence has a concrete example chain, even though both
    // records also occur verbatim in a Then. Don't print property values.
    assert_eq!(findings.len(), 2);
    expect_finding(
        &findings,
        "approve rev-2",
        &["Given[0] EvidenceRecorded", "no grounded Then"],
    );
    expect_finding(&findings, "own evidence", &["RevisionApproved"]);
    assert!(findings.iter().all(|f| !f.message.contains("change-1")));
}

#[test]
fn empty_history_grounds_recursive_alternative_and_partial_thens_cover_both_fields() {
    // Given separate first and subsequent readings, not a union of their histories.
    let report = Workflow::parse(READINGS).unwrap().design_report(false);
    // Then both fields are covered, but only the first value is copied directly.
    assert_eq!(report.sources.len(), 1);
    expect_finding(
        &report.sources,
        "first reading",
        &["Recorded.value", "When Record.value"],
    );
    // The change (5 - 3) is calculated, not copied from the previous change.
    assert_eq!(report.findings.len(), 1, "{:#?}", report.findings);
    expect_finding(
        &report.findings,
        "next reading",
        &["Recorded.change: no direct source", "calculat"],
    );
}

#[test]
fn an_empty_history_for_another_outcome_cannot_break_a_cycle() {
    // Given a successful base case, but only for Connected, not Started or Stopped.
    let findings = check(
        r"
apiVersion: teml.org/v-beta-001
systems: [Timer]
slices:
  - Start:
      trigger: { system: Timer }
      command: { Start: {} }
      events: [{ Connected: {} }, { Started: {} }]
      specs:
        - name: connect
          when: { Start: {} }
          then: [{ Connected: {} }]
        - name: restart
          given: [{ Connected: {} }, { Stopped: {} }]
          when: { Start: {} }
          then: [{ Started: {} }]
  - Stop:
      trigger: { system: Timer }
      command: { Stop: {} }
      events: [{ Stopped: {} }]
      specs:
        - name: stop timer
          given: [{ Started: {} }]
          when: { Stop: {} }
          then: [{ Stopped: {} }]
",
    );
    // Then neither side can supply the other's history.
    expect_finding(&findings, "restart", &["Given Stopped", "no grounded"]);
    expect_finding(&findings, "stop timer", &["Given Started", "no grounded"]);
}

#[test]
fn missing_or_unknown_trigger_leaves_even_the_first_reading_ungrounded() {
    for (trigger, problem) in [
        ("", "no trigger"),
        (
            "trigger: { system: Ghost }",
            "unknown boundary: system:Ghost",
        ),
    ] {
        // Given no identified source, when checking the same scenarios ...
        let findings = check(&READINGS.replace("trigger: { system: Meter }", trigger));
        // Then the example command alone cannot establish a producer.
        expect_finding(&findings, "Record", &[problem]);
        expect_finding(
            &findings,
            "next reading",
            &["Given Recorded", "no grounded"],
        );
    }
}

#[test]
fn a_known_screen_does_not_explain_where_the_command_value_came_from() {
    // Given a declared screen instead of the meter API ...
    let source = READINGS
        .replace("systems: [Meter]", "screens: [Panel]")
        .replace("system: Meter", "screen: Panel");
    let findings = check(&source);
    // Then the question concerns the input field, not an unknown trigger.
    expect_finding(
        &findings,
        "Record",
        &["screen:Panel", "Record.value", "unresolved"],
    );
    assert!(
        !findings
            .iter()
            .any(|f| f.message.contains("unknown boundary"))
    );
}

#[test]
fn partial_given_and_when_leave_required_setup_values_unspecified() {
    // Given partial instances in both setup positions ...
    let source = READINGS
        .replace("value: 3, change: 3", "value: 3")
        .replace("Record: { value: 5 }", "Record: {}");
    let findings = check(&source);
    // Then identify each missing value at the scenario that needs it.
    for field in ["Recorded.change", "Record.value"] {
        expect_finding(&findings, "next reading", &[field, "partial setup"]);
    }
}

#[test]
fn a_field_present_in_history_but_never_asserted_is_a_coverage_gap() {
    // Given a complete historical reading but no assertion of the change ...
    let findings = check(&READINGS.replace("change: 2", "value: 5"));
    expect_finding(&findings, "Record", &["Recorded.change", "never asserted"]);
}

#[test]
fn a_view_example_is_not_a_declaration_that_an_event_updates_the_view() {
    // Given a view with a scenario but no update on Record ...
    let source = format!(
        "{READINGS}
  - ShowLatest:
      view: Latest
      specs:
        - name: latest value
          given: [{{ Recorded: {{ value: 3, change: 3 }} }}]
          then: [{{ Latest: {{ value: 3 }} }}]
views: [{{ Latest: {{ value: int }} }}]"
    );
    let findings = check(&source);
    expect_finding(&findings, "Latest", &["no slice updates"]);
}

#[test]
fn an_included_slice_can_supply_history_missing_from_the_root() {
    // Given a root that consumes an event it does not produce ...
    let root = r"
apiVersion: teml.org/v-beta-001
systems: [Meter]
slices:
  - Reset:
      trigger: { system: Meter }
      command: { Reset: {} }
      events: [{ ResetDone: {} }]
      specs:
        - name: reset after reading
          given: [{ Recorded: { value: 3, change: 3 } }]
          when: { Reset: {} }
          then: [{ ResetDone: {} }]
";
    expect_finding(
        &check(root),
        "reset after reading",
        &["Given Recorded", "no producer"],
    );

    // When the same root includes the recording slice ...
    let dir = std::env::temp_dir().join(format!("eventcore-workshop-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("root.yaml");
    fs::write(&path, format!("{root}include: [readings.yaml]\n")).unwrap();
    fs::write(
        dir.join("readings.yaml"),
        &READINGS[READINGS.find("slices:").unwrap()..],
    )
    .unwrap();
    let workflow = Workflow::load(&path);
    fs::remove_dir_all(dir).unwrap();

    // Then the merged source supplies the missing history. Only the included
    // slice's calculation question remains.
    let findings = workflow.unwrap().check();
    assert_eq!(findings.len(), 1, "{findings:#?}");
    expect_finding(
        &findings,
        "readings.yaml:slices.Record.specs[0] next reading",
        &["Recorded.change: no direct source"],
    );
}

#[test]
fn a_slice_that_is_neither_a_change_nor_a_view_is_rejected_at_parse_time() {
    let error =
        Workflow::parse("apiVersion: teml.org/v-beta-001\nslices: [{ Notify: {} }]").unwrap_err();
    assert!(
        error.contains("Notify") && error.contains("events or view"),
        "{error}"
    );
}

#[test]
fn two_slices_cannot_claim_the_same_event() {
    let source = format!(
        "{READINGS}  - Import:\n      events: [{{ Recorded: {{ value: int, change: int }} }}]\n"
    );
    let error = Workflow::parse(&source).unwrap_err();
    assert!(
        error.contains("duplicate producer") && error.contains("Recorded"),
        "{error}"
    );
}
