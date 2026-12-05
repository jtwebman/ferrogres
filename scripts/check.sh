#!/bin/sh
# Everything that must pass before a task lands on main.
# `--regress` also runs the pg_regress pass-count check (~15 min); the lead runs
# that once per batch of merges, agents don't.
# `--isolation` runs the isolation-suite pass-count check (scripts/isolation.sh).
set -eu
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy -q --all-targets -- -D warnings
# Server stock tests start many stock+ferrogres server pairs; unbounded parallelism
# exhausts macOS shared memory (initdb: "No space left on device").
RUST_TEST_THREADS=${RUST_TEST_THREADS:-4} cargo test -q
scripts/check-unsafe-fuzz.sh
for a in "$@"; do
  [ "$a" = --regress ] && scripts/ferro-regress.sh --check
  [ "$a" = --isolation ] && scripts/isolation.sh --check
done
echo "check: ok"
