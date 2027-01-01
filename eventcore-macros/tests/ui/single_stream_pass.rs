// trybuild pass fixture: minimal single-stream command should compile via #[derive(Command)].
// Exercised via tests/trybuild.rs.
extern crate eventcore;

use eventcore::{Command, StreamId};

#[derive(Command)]
struct PingCommand {
    #[stream]
    stream: StreamId,
}

// The caller's identifier and the generated method receiver have distinct hygiene.
macro_rules! declare_command {
    ($field:ident) => {
        #[derive(Command)]
        struct GeneratedCommand {
            #[stream]
            $field: StreamId,
        }
    };
}
declare_command!(account);

fn main() {
    use eventcore::CommandStreams;
    let command = GeneratedCommand {
        account: StreamId::try_new("account-1").unwrap(),
    };
    assert_eq!(command.stream_declarations().len(), 1);
}
