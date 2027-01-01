#![cfg(feature = "experimental-model-check")]

use eventcore::{
    ModelReadModel,
    model::{CheckOptions, CheckStatus},
};

// ANCHOR: assumption_field
#[derive(ModelReadModel)]
struct NativeReadModel {
    #[model(assumption = "native-sql-account-history")]
    balance: u64,
    #[model(assumption = "native-sql-account-history")]
    updated_at: u64,
}
// ANCHOR_END: assumption_field

#[test]
fn strict_check_rejects_a_named_assumption_boundary() {
    // Given two columns from the same native query.
    // ANCHOR: build_assumed
    let model = NativeReadModel::model_builder()
        .balance(1)
        .updated_at(42)
        .build();
    assert_eq!(model.as_ref().balance, 1);
    assert_eq!(model.as_ref().updated_at, 42);
    // ANCHOR_END: build_assumed

    // When no source is approved, then each field needs approval, not a rename.
    let error = eventcore::model::check().expect_err("strict checks reject assumptions");
    assert_eq!(error.diagnostics.len(), 2);
    for (diagnostic, field) in error.diagnostics.iter().zip(["balance", "updated_at"]) {
        assert_eq!(diagnostic.code, "ECM008");
        assert!(diagnostic.message.contains(field));
    }
}

#[test]
fn opted_in_named_assumption_reports_assumed() {
    // ANCHOR: allow_assumption
    let report = eventcore::model::check_with(
        CheckOptions::default().allow_assumption("native-sql-account-history"),
    )
    .expect("the explicitly accepted boundary is allowed");

    assert_eq!(report.status, CheckStatus::Assumed);
    assert_eq!(
        report.field_status["NativeReadModel.balance"],
        CheckStatus::Assumed
    );
    assert_eq!(
        report.field_status["NativeReadModel.updated_at"],
        CheckStatus::Assumed
    );
    // ANCHOR_END: allow_assumption
}
