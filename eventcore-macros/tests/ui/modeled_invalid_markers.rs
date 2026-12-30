use eventcore::{ModelCommand, ModelEvent, ModelInput, ModelOutput, ModelState, StreamId};

#[derive(ModelCommand)]
struct Transfer {
    #[stream]
    from: StreamId,
    #[stream(required)]
    to: StreamId,
}

#[derive(ModelCommand)]
struct DuplicateStream {
    #[stream]
    #[stream]
    id: StreamId,
}

#[derive(ModelState)]
struct Balance {
    #[model(default)]
    #[model(assumption = "native")]
    amount: u64,
}

#[derive(ModelState)]
struct ConflictingRecipes {
    #[model(default, constant)]
    count: u64,
}

#[derive(ModelState)]
struct NonOptional {
    #[model(absence)]
    count: u64,
}

#[derive(ModelInput)]
struct UnknownOrigin {
    #[model(origin = made_up)]
    id: u64,
}

#[derive(ModelInput)]
struct AmbiguousInput {
    #[model(origin, assumption = "native")]
    id: u64,
}

#[derive(ModelInput)]
struct MisplacedStream {
    #[stream]
    id: StreamId,
}

#[derive(ModelOutput)]
struct MisplacedOrigin {
    #[model(origin)]
    id: u64,
}

#[derive(ModelOutput)]
struct Typo {
    #[model(assumptoin = "native")]
    id: u64,
}

#[derive(ModelOutput)]
struct BlankBoundary {
    #[model(assumption = " ")]
    id: u64,
}

#[derive(ModelEvent)]
enum Event {
    Created(#[model(default)] u64),
}

#[derive(ModelOutput)]
struct BadBoundary {
    #[model(assumption = native)]
    id: u64,
}

#[derive(ModelOutput)]
struct RepeatedBoundary {
    #[model(assumption = "first")]
    #[model(assumption = "second")]
    id: u64,
}

#[derive(ModelInput)]
#[model(origin)]
struct MisplacedMarker {
    id: u64,
}

fn main() {}
