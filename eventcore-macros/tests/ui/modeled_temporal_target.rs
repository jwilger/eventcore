use eventcore::mapping;

mapping! { Update: Input.value => previous(State.value) using copy; }

fn main() {}
