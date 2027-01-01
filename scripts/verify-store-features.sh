#!/usr/bin/env bash
set -euo pipefail

# Check a downstream application, not a workspace test: eventcore's own
# dev-dependencies include eventcore-memory even without the memory feature.
root=$(pwd)
consumer=$(mktemp -d)
trap 'rm -rf "$consumer"' EXIT
mkdir "$consumer/src"
cp Cargo.lock "$consumer/"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"
cd "$consumer"
cat > Cargo.toml <<EOF
[package]
name = "store-consumer"
version = "0.0.0"
edition = "2024"

[dependencies]
eventcore = { path = "$root/eventcore", default-features = false }

[features]
default = ["eventcore/default"]
memory = ["eventcore/memory"]
fs = ["eventcore/fs"]
postgres = ["eventcore/postgres"]
sqlite = ["eventcore/sqlite"]
EOF
cat > src/main.rs <<'EOF'
fn main() {
    #[cfg(any(feature = "memory", feature = "fs", feature = "postgres", feature = "sqlite"))]
    fn store<T: eventcore::EventStore>() {}
    #[cfg(feature = "memory")]
    store::<eventcore::memory::InMemoryEventStore>();
    #[cfg(feature = "fs")]
    store::<eventcore::fs::FileEventStore>();
    #[cfg(feature = "postgres")]
    store::<eventcore::postgres::PostgresEventStore>();
    #[cfg(feature = "sqlite")]
    store::<eventcore::sqlite::SqliteEventStore>();
}
EOF

for features in '' default memory fs postgres sqlite default,memory,fs,postgres,sqlite; do
  args=(--no-default-features --features "$features")
  cargo check --quiet "${args[@]}"
  tree=$(cargo tree -e normal --prefix none "${args[@]}")
  for store in memory fs postgres sqlite; do
    if [[ ",$features," != *",$store,"* ]] && grep -q "^eventcore-$store v" <<< "$tree"; then
      echo "Unselected store eventcore-$store in graph for features: $features" >&2
      exit 1
    fi
  done
done
