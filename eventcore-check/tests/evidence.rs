#![cfg(feature = "experimental-teml")]

use eventcore_check::teml::Workflow;

const RELEASE: &str = include_str!("fixtures/release.teml.yaml");
const APPROVAL: &str = include_str!("fixtures/approval.teml.yaml");

fn messages(source: &str) -> Vec<String> {
    Workflow::parse(source)
        .unwrap()
        .check()
        .into_iter()
        .map(|f| f.message)
        .collect()
}

#[test]
fn same_inputs_cannot_require_different_decisions() {
    // Given two commands no longer distinguishable by revision.
    let same = APPROVAL.replace("rev-2", "rev-1");
    let findings = messages(&same);
    assert_eq!(findings.len(), 1);
    assert!(findings[0].contains("approve the checked revision"));
    assert!(findings[0].contains("same Given and When"));
    // Then two different rejection names or success sequences also conflict.
    for outcome in ["{error: AlreadyApproved}", "{RevisionApproved: {}}"] {
        let other = format!(
            "{APPROVAL}
        - name: ambiguous
          given: [{{EvidenceRecorded: {{change: change-1, revision: rev-1}}}}]
          when: {{ApproveRevision: {{change: change-1, revision: rev-2}}}}
          then: [{outcome}]"
        );
        assert!(
            messages(&other)
                .iter()
                .any(|m| m.contains("conflicting Then"))
        );
    }
}

#[test]
fn partial_assertions_accumulate_without_turning_omissions_into_nulls() {
    // Given repeated examples: even disjoint assertions on the same observation are useful.
    let mut model = APPROVAL.to_string();
    for (index, expected) in [
        "{}",
        "{revision: rev-2}",
        "{change: change-1}",
        "{revision: rev-2}",
    ]
    .iter()
    .enumerate()
    {
        model.push_str(&format!(
            "
        - name: partial {index}
          given: []
          when: {{ApproveRevision: {{change: change-1, revision: rev-2}}}}
          then: [{{RevisionApproved: {expected}}}]"
        ));
    }
    assert_eq!(messages(&model), Vec::<String>::new());
    // Then a contradictory value identifies its source, not the first partial Then.
    let bad = model.trim_end_matches("{revision: rev-2}}]").to_string() + "{revision: rev-1}}]";
    assert!(messages(&bad)[0].contains("partial 1"));
    let empty = model
        .trim_end_matches("[{RevisionApproved: {revision: rev-2}}]")
        .to_string()
        + "[]";
    assert!(messages(&empty)[0].contains("partial 0"));
}

fn release_view() -> &'static str {
    RELEASE.split_once("  - AnnounceRelease:").unwrap().0
}

#[test]
fn explicit_view_updates_must_select_at_least_one_property() {
    // Given a grounded producer and its view, both update forms establish a path.
    let update = |selection: &str| release_view().replace("views: [LatestRelease]", selection);
    for source in [
        release_view(),
        &update("views: [{LatestRelease: [release, deployed_at]}]"),
    ] {
        assert!(
            Workflow::parse(source)
                .unwrap()
                .check_exact_givens()
                .is_empty()
        );
    }
    // Then an empty selection fails before either check can credit the update.
    let error = Workflow::parse(&update("views: [{LatestRelease: []}]")).unwrap_err();
    assert!(
        error.contains("RecordRelease: empty update for LatestRelease"),
        "{error}"
    );
}

#[test]
fn explicit_updates_must_account_for_properties_asserted_in_this_history() {
    // Given one producer that touches only the release key.
    let restricted = release_view().replace(
        "views: [LatestRelease]",
        "views: [{LatestRelease: [release]}]",
    );
    let workflow = Workflow::parse(&restricted).unwrap();
    // Then both checks ask about the timestamp at the observation, not the key.
    for findings in [workflow.check(), workflow.check_exact_givens()] {
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].at.contains("ShowRelease"));
        assert!(findings[0].message.contains("LatestRelease.deployed_at"));
    }
    // A second producer only contributes evidence when present in the Given.
    let two_producers = restricted
        + r"  - Deploy:
      trigger: {system: Pipeline}
      command: {Deploy: {}}
      events: [{Deployed: {}}]
      views: [{LatestRelease: [deployed_at]}]
      specs:
        - name: deploy
          given: []
          when: {Deploy: {}}
          then: [{Deployed: {}}]
";
    assert!(messages(&two_producers)[0].contains("LatestRelease.deployed_at"));
    let combined = two_producers.replace(
        "          then:\n            - LatestRelease:",
        "            - Deployed: {}\n          then:\n            - LatestRelease:",
    );
    // An update identifies a possible writer, not the source of the time.
    // The other event contains the time but updates only the release key.
    let open = combined.replace("{LatestRelease: [deployed_at]}", "LatestRelease");
    for source in [combined, open] {
        let model = Workflow::parse(&source).unwrap();
        for findings in [model.check(), model.check_exact_givens()] {
            assert_eq!(findings.len(), 1, "{findings:?}");
            assert!(findings[0].at.contains("ShowRelease"));
            assert!(
                findings[0]
                    .message
                    .contains("LatestRelease.deployed_at: no direct source")
            );
        }
        // Both the observed history and its producer now supply a timestamp.
        let supplied = source
            .replace(
                "command: {Deploy: {}}",
                "command: {Deploy: {deployed_at: s}}",
            )
            .replace(
                "events: [{Deployed: {}}]",
                "events: [{Deployed: {deployed_at: s}}]",
            )
            .replace(
                "Deployed: {}",
                "Deployed: {deployed_at: '2026-11-30T10:00:00Z'}",
            )
            .replace(
                "Deploy: {}",
                "Deploy: {deployed_at: '2026-11-30T10:00:00Z'}",
            );
        assert!(
            Workflow::parse(&supplied)
                .unwrap()
                .check_exact_givens()
                .is_empty()
        );
    }
}

#[test]
fn a_declared_field_is_not_evidence_of_a_non_null_grounded_input() {
    // Given matching optional fields but no timestamp in the observed event.
    let optional = release_view().replace("deployed_at: s", "deployed_at: 's?'");
    assert!(messages(&optional).is_empty());
    let time = "                deployed_at: '2026-11-30T10:00:00Z'";
    for source in [
        optional.replace(time, "                deployed_at: null"),
        optional.replace(time, ""),
        optional.replace("trigger: {system: Pipeline}", "trigger: {system: Missing}"),
        optional.replacen("deployed_at: 's?'", "deployed_at: dt", 1),
    ] {
        // Then the view reports an unresolved calculation, not a proof of impossibility.
        assert!(
            messages(&source)
                .iter()
                .any(|m| m.contains("LatestRelease.deployed_at: no direct source"))
        );
    }
}

#[test]
fn a_conflicting_timestamp_blocks_even_a_matching_release() {
    // Given the right release but a different deployment time in the view,
    let source = release_view().replace(
        ", deployed_at: '2026-11-30T10:00:00Z'",
        ", deployed_at: '2026-11-30T11:00:00Z'",
    );
    let report = Workflow::parse(&source).unwrap().design_report(false);
    // Then even a non-identity field can rule out the entire candidate.
    assert!(!report.sources.iter().any(|f| f.at.contains("ShowRelease")));
    assert_eq!(report.findings.len(), 2, "{:?}", report.findings);
    assert!(report.findings.iter().any(|f| {
        f.message
            .starts_with("LatestRelease.deployed_at: no direct source")
    }));
    assert!(report.findings.iter().any(|f| {
        f.message
            .starts_with("LatestRelease.release: no direct source")
            && f.message.contains("conflict")
            && f.message.contains("ReleaseRecorded.deployed_at")
    }));
}

#[test]
fn view_examples_share_assertions_across_slices_with_overlapping_readers() {
    // Given another slice describing the same observation.
    let specs = release_view().split_once("  - ShowRelease:").unwrap().1;
    let second = specs.replace(
        "show deployment time rather than commit time",
        "also show release",
    );
    let model = |body: &str| format!("{}  - AlsoShowRelease:{body}", release_view());
    assert!(messages(&model(&second)).is_empty());
    let partial = second.replace("release: v1, deployed_at:", "deployed_at:");
    let findings = messages(&model(&partial));
    assert_eq!(findings.len(), 1);
    assert!(findings[0].contains("never asserted"));

    // When the second slice disagrees, both checks identify both examples.
    let conflicting = second.replace("LatestRelease: {release: v1", "LatestRelease: {release: v2");
    let check_disagreement = |source: &str, comparable: bool| {
        let workflow = Workflow::parse(source).unwrap();
        for findings in [workflow.check(), workflow.check_exact_givens()] {
            assert_eq!(
                findings.len(),
                if comparable { 3 } else { 2 },
                "{findings:?}"
            );
            // The timestamp matches, but the conflicting release blocks borrowing it.
            for field in ["release", "deployed_at"] {
                assert!(
                    findings.iter().any(|f| {
                        f.at.ends_with("also show release")
                            && f.message
                                .starts_with(&format!("LatestRelease.{field}: no direct source"))
                            && (field == "release"
                                || (f.message.contains("conflict")
                                    && f.message.contains("ReleaseRecorded.release")))
                    }),
                    "{findings:?}"
                );
            }
            if comparable {
                assert!(
                    findings.iter().any(|f| {
                        f.at.ends_with("show deployment time rather than commit time")
                            && f.message.contains("also show release, conflicting Then")
                    }),
                    "{findings:?}"
                );
            }
        }
    };
    check_disagreement(&model(&conflicting), true);
    // Adding a second reader cannot hide a contradiction for Announcer.
    let overlap = conflicting.replace(
        "{automation: Announcer}",
        "{automation: Announcer}, {screen: Console}",
    );
    let source = model(&overlap) + "screens: [Console]\n";
    check_disagreement(&source, true);
    // Multiple shared readers witnessing the same pair need only one diagnostic.
    let both = source.replace(
        "readBy: [{automation: Announcer}]",
        "readBy: [{automation: Announcer}, {screen: Console}]",
    );
    check_disagreement(&both, true);
    // Empty reader lists still describe comparable initial observations.
    let anonymous = model(&conflicting).replace("readBy: [{automation: Announcer}]", "readBy: []");
    check_disagreement(&anonymous, true);
    // A different reader is a different boundary.
    let other = conflicting.replace("automation: Announcer", "screen: Console");
    let source = model(&other) + "screens: [Console]\n";
    check_disagreement(&source, false);
}

#[test]
fn enum_names_cannot_shadow_type_syntax() {
    for name in [
        "s", "g", "date", "dt", "int", "bool", "dec", "<nested>", "State?", "State[]",
    ] {
        let source = format!("{APPROVAL}types: [{{'{name}': {{enum: [Open, Closed]}}}}]");
        let error = Workflow::parse(&source).unwrap_err();
        assert!(
            error.contains(&format!("reserved type name {name}")),
            "{error}"
        );
    }
    // Ordinary enum properties still require a declared variant.
    let source = APPROVAL.replace("revision: s", "revision: Revision")
        + "types: [{Revision: {enum: [rev-1, rev-2]}}]\n";
    assert!(messages(&source).is_empty());
    assert!(
        messages(&source.replace("[rev-1, rev-2]", "[rev-1]"))[0]
            .contains("incompatible example type Revision")
    );
}

#[test]
fn an_asserted_event_does_not_supply_its_own_revision() {
    // Given a downstream example that exactly repeats the upstream Then.
    let missing = APPROVAL
        .replace(
            "RecordEvidence: {change: s, revision: s}",
            "RecordEvidence: {change: s}",
        )
        .replace(
            "RecordEvidence: {change: change-1, revision: rev-1}",
            "RecordEvidence: {change: change-1}",
        );
    let model = Workflow::parse(&missing).unwrap();
    for findings in [model.check(), model.check_exact_givens()] {
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert!(findings[0].at.ends_with("record passing checks"));
        assert!(
            findings[0]
                .message
                .contains("EvidenceRecorded.revision: no direct source")
        );
    }
    // A renamed input may be a legitimate derivation, not a proven direct source.
    let renamed = APPROVAL
        .replace(
            "RecordEvidence: {change: s, revision:",
            "RecordEvidence: {change: s, selected:",
        )
        .replace(
            "RecordEvidence: {change: change-1, revision:",
            "RecordEvidence: {change: change-1, selected:",
        );
    assert!(messages(&renamed)[0].contains("calculated or initialized"));
    // A later command can obtain a field from its own Given instead.
    let historical = APPROVAL
        .replace(
            "ApproveRevision: {change: s, revision: s}",
            "ApproveRevision: {revision: s}",
        )
        .replace(
            "ApproveRevision: {change: change-1, revision:",
            "ApproveRevision: {revision:",
        );
    assert_eq!(messages(&historical), Vec::<String>::new());
}

#[test]
fn work_selection_needs_an_observed_input_for_each_assertion() {
    // Given a timestamp still present in the raw event but absent from the reader's view.
    let missing = RELEASE
        .replace(
            "LatestRelease: {release: s, deployed_at: s}",
            "LatestRelease: {release: s}",
        )
        .replace(
            "LatestRelease: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}",
            "LatestRelease: {release: v1}",
        );
    for source in [
        missing,
        RELEASE.replace(
            "views: [LatestRelease]",
            "views: [{LatestRelease: [release]}]",
        ),
    ] {
        let model = Workflow::parse(&source).unwrap();
        for findings in [model.check(), model.check_exact_givens()] {
            assert!(
                findings
                    .iter()
                    .any(|f| f.at.ends_with("announce the deployment")
                        && f.message
                            .contains("PublishRelease.deployed_at: no direct source")),
                "{findings:?}"
            );
            assert!(
                !findings
                    .iter()
                    .any(|f| f.message.contains("PublishRelease.release:"))
            );
        }
    }
}

#[test]
fn initial_work_requires_an_explicit_initial_observation() {
    // Given a selector that acts without any event history, no later view will do.
    let initial = RELEASE.replace(
        "          then: []",
        "          then: [{PublishRelease: {release: initial}}]",
    );
    assert!(
        messages(&initial)
            .iter()
            .any(|m| m.contains("PublishRelease.release: no direct source"))
    );
    let witnessed = initial.replace("  - AnnounceRelease:", "        - name: initial observation\n          given: []\n          then: [{LatestRelease: {release: initial}}]\n  - AnnounceRelease:");
    let issues = messages(&witnessed);
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].contains("automation Then specifies commands"));
}

#[test]
fn distinguish_multiple_view_and_automation_questions() {
    // Given an automation example, not a scenario for the resulting command decision.
    let baseline = messages(RELEASE);
    assert_eq!(baseline.len(), 1);
    assert!(baseline[0].contains("automation Then specifies commands"));
    let without_reader = RELEASE.replace("readBy: [{automation: Announcer}]", "readBy: []");
    assert!(
        messages(&without_reader)
            .iter()
            .any(|m| m.contains("missing input view"))
    );
    for (edit, expected) in [
        ("views: [Elsewhere]", "unknown view update: Elsewhere"),
        (
            "views: [{LatestRelease: [other]}]",
            "unknown view update property",
        ),
        (
            "views: [{LatestRelease: [release]}]",
            "automation Then specifies commands",
        ),
    ] {
        let source = RELEASE.replace("views: [LatestRelease]", edit);
        assert!(messages(&source).iter().any(|m| m.contains(expected)));
    }
    let unknown = RELEASE
        .replace("view: LatestRelease", "view: Unknown")
        .replace("- LatestRelease: {release: v1", "- Unknown: {release: v1");
    let findings = messages(&unknown);
    assert!(findings.iter().any(|m| m.contains("unknown view Unknown")));
    assert!(findings.iter().any(|m| m.contains("missing input view")));
}

#[test]
fn trigger_and_reader_references_must_identify_one_role_each() {
    // Given the release workshop, each malformed reference must fail at its own slice.
    for (reference, problem) in [
        (
            "[{system: Pipeline}]",
            "expected readBy list, trigger mapping or multiple triggers",
        ),
        (
            "{system: Pipeline, screen: Console}",
            "ambiguous trigger or reader",
        ),
        (
            "[{system: Pipeline}, {system: Pipeline}]",
            "ambiguous trigger or reader",
        ),
        (
            "{system: Pipeline, wireframe: deploy.png}",
            "wireframes require a screen",
        ),
        (
            "[{system: Pipeline}, {automation: Announcer}]",
            "automation must be the only trigger",
        ),
    ] {
        let source = RELEASE.replace("{system: Pipeline}", reference);
        let error = Workflow::parse(&source).unwrap_err();
        assert!(
            error.ends_with(&format!("slices.RecordRelease: {problem}")),
            "{error}"
        );
    }
    for (reference, problem) in [
        (
            "{automation: Announcer}",
            "expected readBy list, trigger mapping or multiple triggers",
        ),
        ("[{system: Pipeline}]", "a system cannot read a view"),
        (
            "[{automation: Announcer, screen: Console}]",
            "ambiguous trigger or reader",
        ),
        (
            "[{wireframe: deploy.png}]",
            "missing trigger or reader kind",
        ),
    ] {
        let source = RELEASE.replace(
            "readBy: [{automation: Announcer}]",
            &format!("readBy: {reference}"),
        );
        let error = Workflow::parse(&source).unwrap_err();
        assert!(
            error.ends_with(&format!("slices.ShowRelease: {problem}")),
            "{error}"
        );
    }
}

#[test]
fn distinct_triggers_and_multiple_wireframes_for_one_reader_are_valid() {
    // Given two ways to record a release and two screens of the same reader.
    let source = RELEASE
        .replace("systems:", "screens: [Console]\nsystems:")
        .replace("{system: Pipeline}", "[{system: Pipeline}, {screen: Console}]")
        .replace("readBy: [{automation: Announcer}]", "readBy: [{automation: Announcer}, {screen: Console, wireframe: list.png}, {screen: Console, wireframe: detail.png}]");
    // Then only the screen input origin and the automation decision remain open.
    let findings = messages(&source);
    assert_eq!(findings.len(), 2, "{findings:?}");
    assert!(findings.iter().any(|m| m.contains("screen:Console: origin of RecordRelease.committed_at, RecordRelease.deployed_at, RecordRelease.release unresolved")));
    assert!(
        findings
            .iter()
            .any(|m| m.contains("automation Then specifies commands"))
    );
}

#[test]
fn change_slices_need_events_and_cannot_declare_readers() {
    for replacement in [
        "events: []",
        "readBy: [{automation: Announcer}]\n      events: [{ReleaseRecorded: {}}]",
    ] {
        let source = RELEASE.replace(
            "events:\n        - ReleaseRecorded: {release: s, committed_at: s, deployed_at: s}",
            replacement,
        );
        let error = Workflow::parse(&source).unwrap_err();
        assert!(
            error.ends_with("slices.RecordRelease: expected change events or view"),
            "{error}"
        );
    }
}

#[test]
fn history_must_reach_the_view_and_the_automation_that_reads_it() {
    // Given a producer updating a different view with the same field name.
    let source = RELEASE
        .replace("views: [LatestRelease]", "views: [Archive]")
        .replace("views:\n", "views:\n  - Archive: {release: s}\n");
    let findings = Workflow::parse(&source).unwrap().check();
    // Then both consumers identify the missing path at the example that uses it.
    for (example, problem) in [
        (
            "show deployment time rather than commit time",
            "Given ReleaseRecorded: no declared update to LatestRelease",
        ),
        (
            "announce the deployment",
            "Given ReleaseRecorded: no declared path to an input view of PublishRelease",
        ),
    ] {
        assert!(
            findings
                .iter()
                .any(|f| f.at.ends_with(example) && f.message.starts_with(problem)),
            "{findings:?}"
        );
    }
}

#[test]
fn negative_integer_revisions_are_valid_in_setup_and_observations() {
    let source = APPROVAL
        .replace("revision: s", "revision: int")
        .replace("revision: rev-1", "revision: -2")
        .replace("revision: rev-2", "revision: -1");
    assert_eq!(messages(&source), Vec::<String>::new());
}

#[test]
fn unknown_schema_types_are_previewed_even_without_example_values() {
    // Given six unresolved optional fields and a supported revision.
    let source = APPROVAL.replace("RecordEvidence: {change: s, revision: s}",
        "RecordEvidence: {change: s, revision: s, a: 'A?', b: 'B?', c: 'C?', d: 'D?', e: 'E?', f: 'F?'}");
    let preview = "RecordEvidence: unresolved types: a: A?, b: B?, c: C?, d: D?, e: E?, f: F?";
    assert_eq!(messages(&source), [preview]);
    // Then a seventh field is indicated, not silently dropped or printed in full.
    let wider = source.replace("f: 'F?'", "f: 'F?', g: 'G?'");
    assert_eq!(messages(&wider), [format!("{preview}, …")]);
}

#[test]
fn malformed_observations_are_not_no_ops() {
    for source in [
        RELEASE.replace(
            "- LatestRelease: {release: v1, deployed_at: '2026-11-30T10:00:00Z'}",
            "[]",
        ),
        APPROVAL.replace(
            "- RevisionApproved: {change: change-1",
            "- AnotherOutcome: {change: change-1",
        ),
        APPROVAL.replace("- error: MissingEvidence", "- error: ''"),
        format!("{APPROVAL}types: [{{Status: {{enum: []}}}}]"),
        format!("{APPROVAL}types: [{{Status: {{enum: [A]}}}}, {{Status: {{enum: [B]}}}}]"),
    ] {
        assert!(Workflow::parse(&source).is_err(), "{source}");
    }
}

#[test]
fn names_have_bounded_nonblank_single_line_labels() {
    for name in [" ", "", "\\ncontrol", &"a".repeat(257)] {
        let source = APPROVAL.replace("name: record passing checks", &format!("name: \"{name}\""));
        assert!(Workflow::parse(&source).is_err());
    }
    let source = APPROVAL.replace("record passing checks", &"a".repeat(256));
    assert!(Workflow::parse(&source).is_ok());
}

#[test]
fn large_workshops_report_diagnostic_truncation_and_work_limits() {
    // Given more than 500 missing behavioral specifications, the last
    // diagnostic must make clear the list is incomplete.
    let mut source = String::from("apiVersion: teml.org/v-beta-001\nslices:\n");
    for i in 0..502 {
        source.push_str(&format!("  - Read{i}: {{view: Missing}}\n"));
    }
    let issues = messages(&source);
    assert_eq!(issues.len(), 501);
    assert!(issues[500].contains("additional findings omitted"));

    // A small document can cause many repeated comparisons against one wide view.
    let mut source = String::from("apiVersion: teml.org/v-beta-001\nviews:\n  - Wide:\n");
    for i in 0..1_000 {
        source.push_str(&format!("      value{i}: int\n"));
    }
    source.push_str("slices:\n  - Show: \n      view: Wide\n      specs:\n");
    for i in 0..1_001 {
        source.push_str(&format!(
            "        - {{name: case{i}, then: [{{Wide: {{}}}}]}}\n"
        ));
    }
    assert!(
        messages(&source)
            .iter()
            .any(|m| m.contains("comparison limit exceeded"))
    );
}

#[test]
fn incomplete_analysis_survives_the_finding_cap() {
    // Given enough unanswered questions to fill the report before the wide view,
    let mut source = String::from("apiVersion: teml.org/v-beta-001\nviews:\n  - Wide:\n");
    for i in 0..1_000 {
        source.push_str(&format!("      value{i}: int\n"));
    }
    source.push_str("slices:\n");
    for i in 0..251 {
        source.push_str(&format!("  - Read{i}: {{view: Missing}}\n"));
    }
    source.push_str("  - Show:\n      view: Wide\n      specs:\n");
    for i in 0..1_001 {
        source.push_str(&format!(
            "        - {{name: case{i}, then: [{{Wide: {{}}}}]}}\n"
        ));
    }
    // When the work budget is also exhausted, including in strict mode,
    let model = Workflow::parse(&source).unwrap();
    for findings in [model.check(), model.check_exact_givens()] {
        // Then both notices survive, separately from the 500 ordinary findings.
        assert_eq!(findings.len(), 502);
        assert!(
            findings[500]
                .message
                .contains("additional findings omitted")
        );
        assert!(findings[501].message.contains("incomplete analysis"));
    }
}

#[test]
fn declared_optional_and_collection_elements_are_still_typed() {
    let source = APPROVAL
        .replace("revision: s", "revision: 'int[]?'")
        .replace("revision: rev-1", "revision: [3]")
        .replace("revision: rev-2", "revision: null");
    assert!(messages(&source).is_empty());
    assert!(!messages(&source.replace("[3]", "[3, true]")).is_empty());
    assert!(!messages(&source.replace("[3]", "true")).is_empty());
}
