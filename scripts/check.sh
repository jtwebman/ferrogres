#!/bin/sh
# Everything that must pass before a task lands on main.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy -q --all-targets -- -D warnings
# Server stock tests start many stock+ferrogres server pairs; unbounded parallelism
# exhausts macOS shared memory (initdb: "No space left on device").
RUST_TEST_THREADS=${RUST_TEST_THREADS:-4} cargo test -q
scripts/check-unsafe-fuzz.sh
scripts/ferro-regress.sh --check
echo "check: ok"
