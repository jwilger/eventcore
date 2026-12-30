use eventcore::mapping;

mapping! { Update: previous(previous(State.value)) => State.value using copy; }

fn main() {}
