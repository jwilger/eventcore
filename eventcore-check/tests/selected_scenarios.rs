#![cfg(feature = "experimental-teml")]

use eventcore_check::{Fact, Outcome, teml::Workflow};
use serde_json::json;

#[test]
fn approval_is_pinned_before_an_adapter_can_observe_cases() {
    // Given an approved workflow and an adapter for one private command.
    let model = Workflow::parse(include_str!("fixtures/approval.teml.yaml")).unwrap();
    let revision = "e9a49c5f10ee4411deb8e393ef4dd68bb1b29a72c1351ded4063e86bee869604";
    // When the caller selects a stale revision, a typo or a slice without examples,
    // then no empty test run can pass for a missing selection.
    assert!(model.scenarios("ApproveRevision", "old").is_err());
    assert!(model.scenarios("Unknown", revision).is_err());
    let empty =
        Workflow::parse("apiVersion: teml.org/v-beta-001\nslices: [{Show: {view: Status}}]")
            .unwrap();
    assert!(empty.scenarios("Show", empty.revision()).is_err());

    // When the real command requires translation, only pass its inputs to it.
    let cases = model.scenarios("ApproveRevision", revision).unwrap();
    assert_eq!(cases.len(), 2);
    let first = &cases[0];
    assert!(
        first
            .location()
            .contains(".specs[0] approve the checked revision")
    );
    assert_eq!(first.input().given[0].name, "EvidenceRecorded");
    assert_eq!(
        first.input().when.as_ref().unwrap().data["revision"],
        "rev-1"
    );
    let output = |revision| {
        Outcome::Success(vec![Fact::new(
            "RevisionApproved",
            json!({"revision":revision,"change":"change-1"}),
        )])
    };
    // Then the standard assertion engine compares the translated, committed outcome.
    first.check_outcome(&output("rev-1")).unwrap();
    assert!(
        first
            .check_outcome(&output("rev-2"))
            .unwrap_err()
            .contains("revision")
    );
    assert!(cases[1].check_outcome(&output("rev-2")).is_err());
    cases[1]
        .check_outcome(&Outcome::Rejected(Fact::new("MissingEvidence", json!({}))))
        .unwrap();
}
