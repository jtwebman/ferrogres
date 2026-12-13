#!/bin/sh
# Everything that must pass before a task lands on main.
# `--regress` also runs the pg_regress pass-count check (~15 min); the lead runs
# that once per batch of merges, agents don't.
# `--qfuzz-long` fuzzes ~10x more queries (several minutes).
# `--isolation` runs the isolation-suite pass-count check (scripts/isolation.sh).
set -eu
# stock-dependent tests fail instead of skipping when the stock build is missing
export FERRO_STRICT=1
cd "$(dirname "$0")/.."
# crates/types/tests/*_diff.rs compare against a stock server on port 54320 (FERRO_STRICT makes
# them fail without one): start it if nobody runs one, and stop only a server started here.
build=$(cd "$(git rev-parse --git-common-dir)/.." && pwd)/build
if ! "$build/pg-install/bin/pg_isready" -q -h localhost -p 54320; then
  scripts/stock-server.sh start
  trap 'scripts/stock-server.sh stop' EXIT
fi
cargo fmt --check
cargo clippy -q --all-targets -- -D warnings
# Server stock tests start many stock+ferrogres server pairs; unbounded parallelism
# exhausts macOS shared memory (initdb: "No space left on device").
RUST_TEST_THREADS=${RUST_TEST_THREADS:-4} cargo test -q
# Crash tests that kill the server at injection points (P2-77): test-only feature.
cargo test -q -p server --features injection-points --test stock -- --test-threads=4 \
  crash_in_mapped panic_restarts crash_restart_with disk_full
scripts/check-unsafe-fuzz.sh
# Differential query fuzz vs stock on fixed seeds (default ~200 queries);
# `--qfuzz-long` runs many more (batch runs). Seeds were clean when picked
# (P0-10); a mismatch is a real bug or a generator bug, repros in build/qfuzz/.
qfuzz_seeds="1 2 3 4 5 10"; qfuzz_count=40
for a in "$@"; do
  [ "$a" = --qfuzz-long ] && { qfuzz_seeds="1 2 3 4 5 6 11 12 13 14"; qfuzz_count=200; }
done
scripts/qfuzz.sh "$qfuzz_seeds" "$qfuzz_count" || { echo "check: qfuzz mismatch, repros in build/qfuzz/" >&2; exit 1; }
for a in "$@"; do
  if [ "$a" = --regress ]; then
    scripts/ferro-regress.sh --check
    scripts/contrib-regress.sh --check
    scripts/modules-regress.sh --check
    scripts/ecpg-regress.sh --check
  fi
  [ "$a" = --isolation ] && scripts/isolation.sh --check
done
echo "check: ok"
