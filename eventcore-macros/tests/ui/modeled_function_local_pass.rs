use eventcore::{ModelEvent, ModelInput, ModelOutput, mapping};

fn main() {
    #[derive(Clone, Copy)]
    struct Local(u8);

    #[derive(ModelInput)]
    struct Form {
        #[model(origin)]
        value: Local,
    }

    #[derive(ModelOutput)]
    struct Output {
        result: Local,
    }

    #[derive(ModelEvent)]
    enum Recorded {
        Empty,
        Submitted(Local),
    }

    mapping! { Display: Form.value => Output.result using copy; }
    mapping! { Submit: Form.value => Recorded.Submitted using copy; }
    let form = Form::model_builder().value(Local(42)).build();
    let output = Output::model_builder().result(Display::apply(form.as_ref())).build();
    assert_eq!(output.as_ref().result.0, 42);
    let event = Recorded::model_variant_submitted(Submit::apply(form.as_ref()));
    assert!(matches!(event.as_ref(), Recorded::Submitted(Local(42))));
    let _ = Recorded::model_variant_empty();
}
