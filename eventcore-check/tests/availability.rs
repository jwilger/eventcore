#![cfg(feature = "experimental-teml")]

use eventcore_check::teml::Workflow;

const MODEL: &str = r"apiVersion: teml.org/v-beta-001
systems: [Board]
views: [{Card: {tenant: s, author: s}}]
slices:
  - Save:
      trigger: {system: Board}
      command: {Save: {tenant: s, actor: s}}
      events: [{Saved: {tenant: s, actor: s}}]
      views: [{Card: [tenant, author]}]
      specs:
        - name: supplied
          given: []
          when: {Save: {tenant: north, actor: private-id}}
          then: [{Saved: {tenant: north, actor: private-id}}]
  - Show:
      view: Card
      specs:
        - name: show card
          given: [{Saved: {tenant: north, actor: private-id}}]
          then: [{Card: {tenant: north, author: private-id}}]
";

fn question(source: &str, at: &str, target: &str, parts: &[&str]) {
    let workflow = Workflow::parse(source).unwrap();
    for findings in [workflow.check(), workflow.check_exact_givens()] {
        assert!(
            findings.iter().any(|f| f.at.ends_with(at)
                && f.message.starts_with(target)
                && parts.iter().all(|s| f.message.contains(s))),
            "{findings:#?}"
        );
        assert!(!format!("{findings:?}").contains("private-id"));
    }
}

#[test]
fn possible_rename_is_not_verification_or_permission_to_cross_an_update_boundary() {
    question(
        MODEL,
        "show card",
        "Card.author",
        &["possible rename", "Given[0] Saved.actor", "query"],
    );
    let coincidental = MODEL.replace("actor: s", "actor: s, reviewer: s").replace(
        "actor: private-id",
        "actor: private-id, reviewer: private-id",
    );
    question(
        &coincidental,
        "show card",
        "Card.author",
        &["ambiguous", "Saved.actor", "Saved.reviewer"],
    );
    question(
        &MODEL.replace("[tenant, author]", "[tenant]"),
        "show card",
        "Card.author",
        &["missing path", "update"],
    );
    question(
        &MODEL.replace("system: Board", "system: Unknown"),
        "show card",
        "Card.author",
        &["missing path", "Saved", "Save"],
    );
    question(
        &MODEL.replace("author: private-id", "author: different"),
        "show card",
        "Card.author",
        &["insufficient", "query", "Saved"],
    );
}

#[test]
fn a_wrong_tenant_or_revision_must_not_supply_even_a_matching_property() {
    let direct = MODEL.replace("author", "actor");
    assert!(Workflow::parse(&direct).unwrap().check().is_empty());
    for field in ["tenant", "revision"] {
        let other = direct
            .replace("Card: {tenant: north", "Card: {tenant: south")
            .replace("tenant", field);
        question(&other, "show card", "Card.actor", &["conflict", field]);
        let command = direct
            .replace("Save: {tenant: north", "Save: {tenant: south")
            .replace("tenant", field);
        question(&command, "supplied", "Saved.actor", &["conflict", field]);
    }
}

const DEFAULTS: &str = r"apiVersion: teml.org/v-beta-001
systems: [Board]
slices:
  - Add:
      trigger: {system: Board}
      command: {Add: {kind: s, team: s}}
      events: [{Added: {hours: int, unit: s}}]
      specs:
        - name: task
          given: []
          when: {Add: {kind: task, team: a}}
          then: [{Added: {hours: 4, unit: hours}}]
        - name: meeting
          given: []
          when: {Add: {kind: meeting, team: a}}
          then: [{Added: {hours: 1, unit: hours}}]
";

#[test]
fn isolated_contrast_is_only_a_default_hint() {
    question(
        DEFAULTS,
        "meeting",
        "Added.hours",
        &[
            "possible derivation",
            "Add.kind",
            "changed",
            "specs[0]",
            "missing",
        ],
    );
    question(
        DEFAULTS,
        "meeting",
        "Added.unit",
        &["possible default", "Add.kind", "unchanged"],
    );
    question(
        &DEFAULTS.replace("meeting, team: a", "meeting, team: b"),
        "meeting",
        "Added.hours",
        &["insufficient"],
    );
    question(
        &DEFAULTS.replace("kind: meeting", "kind: task"),
        "meeting",
        "same Given",
        &["conflicting Then"],
    );
    let empty = DEFAULTS
        .replace("kind: s, team: s", "")
        .replace("kind: task, team: a", "")
        .replace("kind: meeting, team: a", "");
    question(&empty, "task", "Added.hours", &["missing path", "initial"]);
}

#[test]
fn observed_context_can_disqualify_even_if_it_cannot_supply_a_value() {
    let source = include_str!("fixtures/release.teml.yaml")
        .replace(
            "views: [LatestRelease]",
            "views: [{LatestRelease: [deployed_at]}]",
        )
        .replace(
            "PublishRelease: {release: v1",
            "PublishRelease: {release: v2",
        );
    question(
        &source,
        "announce the deployment",
        "PublishRelease.deployed_at",
        &["conflict", "LatestRelease.release"],
    );
    question(
        &MODEL.replace("Card: {tenant: north", "Card: {tenant: south"),
        "show card",
        "Card.author",
        &["conflict", "Saved.tenant"],
    );
}

#[test]
fn repeated_outputs_have_distinct_locations() {
    let source = MODEL.replace("then: [{Saved: {tenant: north, actor: private-id}}]", "then: [{Saved: {tenant: north, actor: private-id}}, {Saved: {tenant: south, actor: private-id}}]");
    let report = Workflow::parse(&source).unwrap().design_report(false);
    assert!(
        report
            .sources
            .iter()
            .any(|f| f.message.contains("Then[0] Saved.actor"))
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.message.contains("Then[1] Saved.actor"))
    );
}

#[test]
fn wide_copies_do_not_consume_the_comparison_budget() {
    let fields = |v: &str| {
        (0..600)
            .map(|n| format!("key{n}: {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let source = MODEL
        .split("  - Show:")
        .next()
        .unwrap()
        .replace("tenant: s, actor: s", &fields("int"))
        .replace("tenant: north, actor: private-id", &fields("1"))
        .replace("views: [{Card: {tenant: s, author: s}}]", "")
        .replace("views: [{Card: [tenant, author]}]", "");
    let report = Workflow::parse(&source).unwrap().design_report(false);
    assert_eq!(report.findings, []);
    assert_eq!(report.sources.len(), 500);
    assert!(report.sources_truncated);
}

#[test]
fn contrast_requires_the_same_history_not_just_an_equal_number_of_events() {
    let model = DEFAULTS
        .replace(
            "  - Add:",
            "  - Seed:
      trigger: {system: Board}
      command: {Seed: {key: int}}
      events: [{Opened: {key: int}}, {Closed: {key: int}}]
      specs:
        - name: seed
          given: []
          when: {Seed: {key: 9}}
          then: [{Opened: {key: 9}}, {Closed: {key: 9}}]
  - Add:",
        )
        .replace(
            "given: []\n          when: {Add:",
            "given: [{Opened: {key: 9}}]\n          when: {Add:",
        );
    question(&model, "meeting", "Added.hours", &["possible derivation"]);
    for other in ["Closed: {key: 9}", "Opened: {key: 2}"] {
        let changed = model.replace(
            "meeting\n          given: [{Opened: {key: 9}}]",
            &format!("meeting\n          given: [{{{other}}}]"),
        );
        question(&changed, "meeting", "Added.hours", &["insufficient"]);
    }
}

#[test]
fn nulls_and_different_types_are_not_rename_evidence_and_the_preview_is_bounded() {
    let nulls = MODEL
        .replace("actor: s", "actor: 's?'")
        .replace("author: s", "author: 's?'")
        .replace("private-id", "null");
    question(&nulls, "show card", "Card.author", &["insufficient"]);
    question(
        &MODEL.replace("author: s", "author: g"),
        "show card",
        "Card.author",
        &["insufficient"],
    );
    let aliases = MODEL
        .replace("actor: s", "actor: s, b: s, c: s, d: s")
        .replace(
            "actor: private-id",
            "actor: private-id, b: private-id, c: private-id, d: private-id",
        );
    let findings = Workflow::parse(&aliases).unwrap().check();
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].message.matches("Given[0] Saved.").count(), 3);
}

#[test]
fn partial_observations_share_context_for_the_same_view_reader_and_history() {
    let source = include_str!("fixtures/release.teml.yaml").replace(
        "LatestRelease: {release: v1, deployed_at:", "LatestRelease: {deployed_at:",
    ).replace("  - AnnounceRelease:", "        - name: also show release
          given: [{ReleaseRecorded: {release: v1, committed_at: '2026-11-30T09:00:00Z', deployed_at: '2026-11-30T10:00:00Z'}}]
          then: [{LatestRelease: {release: v1}}]
  - AnnounceRelease:");
    let changed = source.replace(
        "PublishRelease: {release: v1",
        "PublishRelease: {release: v2",
    );
    question(
        &changed,
        "announce the deployment",
        "PublishRelease.deployed_at",
        &["conflict", "LatestRelease.release"],
    );
    let report = Workflow::parse(&source).unwrap().design_report(false);
    assert!(report.sources.iter().any(|f| {
        f.message
            .starts_with("PublishRelease.deployed_at: candidate")
    }));
}

#[test]
fn unrelated_records_do_not_hide_a_compatible_rename_or_contrast() {
    let source = MODEL.replace(
        "given: [{Saved:",
        "given: [{Saved: {tenant: south, actor: private-id}}, {Saved:",
    );
    question(
        &source,
        "show card",
        "Card.author",
        &["possible rename", "Given[1] Saved.actor"],
    );
    let source = DEFAULTS.replace(
        "        - name: task",
        "        - name: unrelated
          given: []
          when: {Add: {kind: task, team: b}}
          then: [{Added: {hours: 4, unit: hours}}]
        - name: task",
    );
    question(
        &source,
        "meeting",
        "Added.hours",
        &["possible derivation", "Add.kind", "specs[1]"],
    );
}

#[test]
fn contrast_sample_counts_only_the_first_eight_nonempty_successes() {
    // Given unrelated examples and a no-op, only task isolates the kind.
    let source = |count: usize| {
        let unrelated = "        - name: unrelated
          given: []
          when: {Add: {kind: task, team: b}}
          then: [{Added: {hours: 4}}]
"
        .repeat(count);
        DEFAULTS.replace(
            "        - name: task",
            &format!(
                "        - name: no-op
          given: []
          when: {{Add: {{kind: ignored, team: c}}}}
          then: []
{unrelated}        - name: task"
            ),
        )
    };
    // Then crossing the cap removes a hint, never the open question.
    question(
        &source(7),
        "meeting",
        "Added.hours",
        &["possible derivation"],
    );
    question(&source(8), "meeting", "Added.hours", &["insufficient"]);
}
