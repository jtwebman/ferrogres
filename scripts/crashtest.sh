#!/bin/sh
# Crash/soak harness (P2-20): ferrogres under a concurrent workload, kill -9
# at a random moment, crash recovery, invariant checks on ferrogres and on
# stock postgres (plus pg_amcheck) on the recovered folder. See
# crates/crashtest/src/main.rs.
# Usage: scripts/crashtest.sh [-n 50] [--seed S] [--max-run-ms 8000]
#        scripts/crashtest.sh --soak [--minutes 30] [--shared-buffers 16MB]
# Failures stay in build/crashtest/fail-<seed>/ (data, ferro.log, stock.log,
# tally.txt, failure.txt); passing iterations are deleted.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
cargo build -q --release -p server -p crashtest --features server/test-libs --manifest-path "$root/Cargo.toml"
mkdir -p "$build/crashtest"
exec "$root/target/release/crashtest" --ferrogres "$root/target/release/ferrogres" \
  --pg-bin "$build/pg-install/bin" --dir "$build/crashtest" "$@"
