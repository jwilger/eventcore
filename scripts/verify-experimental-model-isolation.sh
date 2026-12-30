#!/usr/bin/env bash
set -euo pipefail

# The checker dependency is deliberately absent from normal and runtime-only
# builds. Cargo.lock may still mention it; this verifies the resolved normal
# dependency graph instead of treating the lockfile as a deployed artifact.
tree=$(cargo tree -p eventcore --no-default-features -e normal)
if grep -q 'inventory v' <<< "$tree"; then
  echo "inventory leaked into the feature-disabled eventcore dependency graph" >&2
  exit 1
fi

tree=$(cargo tree -p eventcore --features experimental-modeling -e normal)
if grep -q 'inventory v' <<< "$tree"; then
  echo "inventory leaked into the runtime-only modeled dependency graph" >&2
  exit 1
fi

tree=$(cargo tree -p eventcore --features experimental-model-check -e normal)
if ! grep -q 'inventory v' <<< "$tree"; then
  echo "inventory is missing from the checker-enabled dependency graph" >&2
  exit 1
fi

# The companion is a development tool, not a runtime feature. Even its own
# application probes must work without the optional TEML reader.
tree=$(cargo tree -p eventcore --all-features -e normal)
if grep -Eq '(eventcore-check|serde-saphyr) v' <<< "$tree"; then
  echo "offline scenario checking leaked into the eventcore runtime" >&2
  exit 1
fi

tree=$(cargo tree -p eventcore-check -e normal)
if [[ "$tree" == *$'\n'* ]]; then
  echo "the disabled application checker pulled in runtime dependencies" >&2
  exit 1
fi

tree=$(cargo tree -p eventcore-check --features experimental-check -e normal)
if grep -q 'serde-saphyr v' <<< "$tree"; then
  echo "TEML parsing leaked into the Rust-only application checker" >&2
  exit 1
fi

# Check compiled artifacts as well as Cargo's resolved graph. Fresh target
# directories prevent feature-enabled artifacts from satisfying negative
# controls. The runtime marker is retained only when experimental-modeling is
# compiled; `ECM001` is checker-only.
isolation_target=$(mktemp -d)
trap 'rm -rf "$isolation_target"' EXIT

assert_artifact_marker() {
  local marker=$1
  local expected=$2
  local description=$3
  # Cargo may place intermediates in a separate build directory. Inspect
  # the final --lib output, not the internal release/deps layout.
  local artifact="$isolation_target/release/libeventcore.rlib"

  if [ ! -f "$artifact" ]; then
    echo "eventcore release artifact was not produced" >&2
    exit 1
  fi

  if grep --binary-files=text --quiet "$marker" "$artifact"; then
    actual=present
  else
    actual=absent
  fi

  if [ "$actual" != "$expected" ]; then
    echo "$description marker is $actual; expected $expected" >&2
    exit 1
  fi
}

CARGO_TARGET_DIR="$isolation_target" cargo build -p eventcore --lib --release --no-default-features
assert_artifact_marker EVENTCORE_EXPERIMENTAL_MODELING_RUNTIME absent "modeled runtime"
assert_artifact_marker ECM001 absent checker

rm -rf "$isolation_target"
isolation_target=$(mktemp -d)
CARGO_TARGET_DIR="$isolation_target" cargo build -p eventcore --lib --release --no-default-features --features experimental-modeling
assert_artifact_marker EVENTCORE_EXPERIMENTAL_MODELING_RUNTIME present "modeled runtime"
assert_artifact_marker ECM001 absent checker

rm -rf "$isolation_target"
isolation_target=$(mktemp -d)
CARGO_TARGET_DIR="$isolation_target" cargo build -p eventcore --lib --release --no-default-features --features experimental-model-check
assert_artifact_marker EVENTCORE_EXPERIMENTAL_MODELING_RUNTIME present "modeled runtime"
assert_artifact_marker ECM001 present checker

# A consumer cannot reach the model module without opting in, while a
# runtime-only consumer can. This checks the public feature boundary rather
# than relying on Cargo.lock, which legitimately retains test dependencies.
consumer_dir=$(mktemp -d)
trap 'rm -rf "$isolation_target" "$consumer_dir"' EXIT
workspace_root=$(pwd)
mkdir "$consumer_dir/src"
cat > "$consumer_dir/Cargo.toml" <<EOF
[package]
name = "eventcore-feature-boundary-check"
version = "0.0.0"
edition = "2024"

[dependencies]
eventcore = { path = "$workspace_root/eventcore", default-features = false }
EOF
cat > "$consumer_dir/src/main.rs" <<'EOF'
fn main() {
    let _ = core::marker::PhantomData::<eventcore::model::Modeled<()>>;
}
EOF

if CARGO_TARGET_DIR="$isolation_target" cargo check --manifest-path "$consumer_dir/Cargo.toml" --quiet; then
  echo "eventcore::model is available without experimental-modeling" >&2
  exit 1
fi

sed -i 's/default-features = false/default-features = false, features = ["experimental-modeling"]/' "$consumer_dir/Cargo.toml"
cat > "$consumer_dir/src/main.rs" <<'EOF'
use eventcore::{ModelInput, ModelOutput, mapping};

#[derive(ModelInput)]
struct Input {
    #[model(origin)]
    value: u64,
}

#[derive(ModelOutput)]
struct Output {
    value: u64,
}

mapping! { CopyValue: Input.value => Output.value using copy; }

fn main() {
    let input = Input::model_builder().value(42).build();
    let output = Output::model_builder().value(CopyValue::apply(input.as_ref())).build();
    assert_eq!(output.as_ref().value, 42);
}
EOF
CARGO_TARGET_DIR="$isolation_target" cargo check --manifest-path "$consumer_dir/Cargo.toml" --quiet

cat >> "$consumer_dir/src/main.rs" <<'EOF'
fn checker_probe() {
    let _ = eventcore::model::check();
}
EOF
if CARGO_TARGET_DIR="$isolation_target" cargo check --manifest-path "$consumer_dir/Cargo.toml" --quiet 2> "$consumer_dir/check.err"; then
  echo "eventcore::model::check is available without experimental-model-check" >&2
  exit 1
fi
grep -Fq 'cannot find function `check` in module `eventcore::model`' "$consumer_dir/check.err" || {
  cat "$consumer_dir/check.err" >&2
  exit 1
}
