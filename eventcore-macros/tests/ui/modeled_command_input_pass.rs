use eventcore::{Command, CommandStreams, ModelInput, StreamId};

#[derive(Command, ModelInput)]
struct Ping {
    #[stream]
    #[model(origin)]
    id: StreamId,
}

fn main() {
    let id = StreamId::try_new("ping::1".to_owned()).unwrap();
    let input = Ping::model_builder().id(id.clone()).build();
    assert!(input.as_ref().stream_declarations().iter().eq([&id]));
}
