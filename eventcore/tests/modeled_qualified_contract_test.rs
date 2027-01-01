//! Qualified public contracts retain runtime behavior and strict provenance.

#![cfg(feature = "experimental-model-check")]

use eventcore::{ModelInput, ModelOutput, mapping, model::CheckStatus};
use eventcore_model_contract_fixture as contracts;

#[derive(ModelInput)]
#[expect(
    clippy::needless_pub_self,
    reason = "exercise explicit self-relative owner visibility"
)]
pub(self) struct Request {
    #[model(origin)]
    amount: u64,
}

#[derive(ModelOutput)]
pub(crate) struct Response {
    amount: u64,
}

mod aliases {
    pub(crate) use eventcore_model_contract_fixture::RecordedAmount as AcceptedAmount;
}

#[derive(Debug, PartialEq, thiserror::Error)]
#[error("amount must be nonzero")]
struct ZeroAmount;

fn require_nonzero(amount: &u64) -> Result<u64, ZeroAmount> {
    if *amount == 0 {
        return Err(ZeroAmount);
    }
    Ok(*amount)
}

mapping! {
    AcceptAmount: Request.amount => contracts::RecordedAmount.amount
        using try require_nonzero, error = ZeroAmount;
}
mapping! { Respond: aliases::AcceptedAmount.amount => Response.amount using copy; }
use contracts::AuditEvent as ImportedEvent;

mapping! { Audit: contracts::RecordedAmount.amount => ImportedEvent.Recorded using copy; }

mod imported {
    use eventcore::mapping;
    use eventcore_model_contract_fixture::RecordedAmount;

    use super::{Request, ZeroAmount, require_nonzero};

    mapping! {
        pub(super) CheckedAmount: Request.amount => RecordedAmount.amount
            using try require_nonzero, error = ZeroAmount;
    }
}

mod restricted {
    #[derive(eventcore::ModelOutput)]
    pub(super) struct Receipt {
        pub(super) amount: u64,
    }

    #[derive(eventcore::ModelEffect)]
    pub(super) enum Notice {
        Sent(u64),
    }
}

mapping! { ReceiptAmount: Request.amount => restricted::Receipt.amount using copy; }
mapping! { NoticeAmount: Request.amount => restricted::Notice.Sent using copy; }

#[test]
fn parent_can_target_fields_and_variants_of_restricted_owners() {
    // Given an input visible to the parent module.
    let request = Request::model_builder().amount(9).build();
    // When the parent maps into two owners restricted to its scope.
    let receipt = restricted::Receipt::model_builder()
        .amount(ReceiptAmount::apply(request.as_ref()))
        .build();
    let notice = restricted::Notice::model_variant_sent(NoticeAmount::apply(request.as_ref()));
    // Then both builders accept the tagged values in that scope.
    assert_eq!(receipt.as_ref().amount, 9);
    assert!(matches!(notice.as_ref(), restricted::Notice::Sent(9)));
}

type LocalAlias = contracts::RecordedAmount;
mapping! { pub(crate) ViaAlias: Request.amount => LocalAlias.amount using copy; }

#[test]
fn qualified_contracts_preserve_values_errors_and_strict_provenance() {
    // Given an input and public event contracts defined in another crate.
    let request = Request::model_builder().amount(7).build();

    // When qualified mappings construct the event, response, and enum payload.
    let recorded = contracts::RecordedAmount::model_builder()
        .amount(AcceptAmount::apply(request.as_ref()).expect("positive input"))
        .build();
    let response = Response::model_builder()
        .amount(Respond::apply(recorded.as_ref()))
        .build();
    let audit = contracts::AuditEvent::model_variant_recorded(Audit::apply(recorded.as_ref()));
    let from_import = contracts::RecordedAmount::model_builder()
        .amount(imported::CheckedAmount::apply(request.as_ref()).expect("positive input"))
        .build();
    let from_alias = LocalAlias::model_builder()
        .amount(ViaAlias::apply(request.as_ref()))
        .build();

    // Then executable values and typed rejection match the strictly verified model.
    assert_eq!(response.as_ref().amount, 7);
    assert_eq!(from_import.as_ref().amount, 7);
    assert_eq!(from_alias.as_ref().amount, 7);
    assert_eq!(
        contracts::PublishAmount::apply(recorded.as_ref()).into_inner(),
        7
    );
    assert!(matches!(audit.as_ref(), contracts::AuditEvent::Recorded(7)));
    let invalid = Request::model_builder().amount(0).build();
    assert!(matches!(
        AcceptAmount::apply(invalid.as_ref()),
        Err(ZeroAmount)
    ));
    let report = eventcore::model::check().expect("complete model");
    assert_eq!(report.status, CheckStatus::Verified);
    let warning = report
        .warnings
        .iter()
        .find(|warning| warning.code == "ECM103" && warning.subject == "AuditEvent.Recorded")
        .expect("enum payloads are target-only");
    assert!(warning.help.contains("enum payload"));
}
