use eventcore::{Command, CommandStreams, StreamId};

// Compile-time coverage for #[derive(Command)] lives in tests/trybuild.rs via the
// trybuild harness (https://docs.rs/trybuild). Those UI fixtures deliberately
// include code that fails to compile, so we keep them centralized and leave this
// file focused on a runtime sanity check.
#[derive(Command)]
struct TransferFundsCommand {
    #[stream]
    from: StreamId,

    #[stream]
    to: StreamId,
}

#[test]
fn generic_commands_preserve_lifetimes_bounds_and_const_parameters() {
    // Given a generic command whose tag is neither Clone nor Copy
    #[derive(Command)]
    struct Tagged<'a, T, const N: usize = 2>
    where
        T: AsRef<str>,
    {
        #[stream]
        account: StreamId,
        tag: &'a T,
        data: [u8; N],
    }
    struct Tag;
    impl AsRef<str> for Tag {
        fn as_ref(&self) -> &str {
            "debit"
        }
    }
    let command = Tagged {
        account: StreamId::try_new("checking").unwrap(),
        tag: &Tag,
        data: [1, 2],
    };

    // When a generic instance reports its streams
    let streams = command.stream_declarations();

    // Then only the marked field is used and the other fields are untouched.
    assert_eq!(
        streams,
        eventcore::StreamDeclarations::single(command.account)
    );
    assert_eq!(command.tag.as_ref(), "debit");
    assert_eq!(command.data, [1, 2]);
}

#[test]
fn command_macro_multi_stream_declares_both_streams() {
    let command = TransferFundsCommand {
        from: StreamId::try_new("from".to_owned()).expect("valid stream id"),
        to: StreamId::try_new("to".to_owned()).expect("valid stream id"),
    };

    let declared: Vec<_> = command.stream_declarations().iter().cloned().collect();

    assert_eq!(declared, vec![command.from, command.to]);
}
