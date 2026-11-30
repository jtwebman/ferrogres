#!/bin/sh
# Everything that must pass before a task lands on main.
set -eu
cd "$(dirname "$0")/.."
cargo fmt --check
cargo clippy -q --all-targets -- -D warnings
cargo test -q
scripts/check-unsafe-fuzz.sh
scripts/ferro-regress.sh --check
echo "check: ok"
