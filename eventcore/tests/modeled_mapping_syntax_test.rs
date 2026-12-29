#![cfg(feature = "experimental-modeling")]

use eventcore::{ModelInput, ModelOutput, mapping};

#[derive(ModelInput)]
struct Input {
    #[model(origin)]
    value: u64,
}

#[derive(ModelOutput)]
struct Output {
    copied: u64,
    cloned: u64,
}

mod domain {
    pub(super) fn copy(value: &u64) -> u64 {
        value + 1
    }

    pub(super) fn clone(value: &u64) -> u64 {
        value + 2
    }
}

mapping! { CopyValue: Input.value => Output.copied using domain::copy; }
mapping! { CloneValue: Input.value => Output.cloned using domain::clone; }

#[test]
fn qualified_copy_and_clone_call_the_domain_functions() {
    // Given one input for both transformations.
    let input = Input::model_builder().value(10).build();
    // When the builder uses the qualified mappings.
    let output = Output::model_builder()
        .copied(CopyValue::apply(input.as_ref()))
        .cloned(CloneValue::apply(input.as_ref()))
        .build();
    // Then neither transformation was replaced by a built-in.
    assert_eq!(output.as_ref().copied, 11);
    assert_eq!(output.as_ref().cloned, 12);
}

#[cfg(feature = "experimental-model-check")]
#[test]
fn linked_previous_mapping_requires_an_independent_seed() {
    // Given a recurrence with no initial value.
    #[derive(ModelOutput)]
    struct State {
        value: u64,
    }
    mapping! { Update: previous(State.value) => State.value using copy; }

    let previous = State { value: 42 };
    let next = State::model_builder()
        .value(Update::apply(&previous))
        .build();
    assert_eq!(next.as_ref().value, previous.value);

    // When checking the linked registry.
    let error = eventcore::model::check().unwrap_err();
    // Then the mapping needs a seed, not a same-step cycle fix.
    assert_eq!(error.diagnostics.len(), 1);
    assert_eq!(error.diagnostics[0].code, "ECM007");
    assert_eq!(error.diagnostics[0].subject, "Update");
}
