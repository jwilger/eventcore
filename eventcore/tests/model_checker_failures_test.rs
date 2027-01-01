#![cfg(feature = "experimental-model-check")]

use eventcore::ModelReadModel;

/// A checker failure must be reported from the linked runtime model, not from
/// a separate specification language.
#[derive(ModelReadModel)]
struct UnproducedBalance {
    balance: u64,
}

#[derive(eventcore::ModelEffect)]
enum Notification {
    Sent(u64),
}

#[test]
fn missing_enum_payload_requires_a_mapping_not_a_field_attribute() {
    // Given a modeled enum whose payload has no source.
    let Notification::Sent(value) = Notification::Sent(1);
    assert_eq!(value, 1);
    // When the linked graph is checked, then help limits markers to structs.
    let error = eventcore::model::check().expect_err("no payload producer");
    let diagnostic = error
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "ECM003" && diagnostic.subject == "Notification.Sent")
        .expect("payload diagnostic");
    assert!(diagnostic.help.contains("mapping"));
    assert!(diagnostic.help.contains("struct field"));
}

#[test]
fn checker_reports_a_non_root_field_without_an_executable_producer() {
    let model = UnproducedBalance::model_builder()
        .balance(eventcore::model::FieldValue::from_value(1))
        .build();
    assert_eq!(model.as_ref().balance, 1);

    let error = eventcore::model::check().expect_err("the field has no mapping or root recipe");

    let diagnostic = error
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "ECM003" && diagnostic.subject.contains("balance"))
        .expect("missing producer diagnostic names the incomplete field");
    assert_eq!(diagnostic.trace, vec!["UnproducedBalance.balance"]);
    assert!(
        diagnostic
            .location
            .as_deref()
            .is_some_and(|location| location.contains("model_checker_failures_test.rs"))
    );
}
