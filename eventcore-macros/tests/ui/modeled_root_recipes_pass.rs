extern crate eventcore;

use eventcore::{ModelInput, ModelState};

#[derive(ModelInput)]
struct Session {
    #[model(origin = actor)]
    actor_id: String,
    #[model(origin = generated)]
    nonce: u64,
    #[model(origin = session)]
    session_id: u64,
    #[model(origin = external)]
    request_id: u64,
}

type LastSeen = Option<u64>;

#[derive(ModelState)]
struct State {
    #[model(absence)]
    last_seen: LastSeen,
    #[model(default)]
    active: bool,
    #[model(constant)]
    attempts: u64,
}

fn main() {
    let session = Session::model_builder()
        .actor_id("a-1".to_owned())
        .nonce(1)
        .session_id(2)
        .request_id(3)
        .build();
    assert_eq!(session.as_ref().actor_id, "a-1");
    let state = <eventcore::model::Modeled<State> as Default>::default();
    assert_eq!(state.as_ref().last_seen, None);
    assert_eq!(state.as_ref().attempts, 0);
    assert!(!state.as_ref().active);
}
