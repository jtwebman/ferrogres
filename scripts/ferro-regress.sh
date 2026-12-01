#!/bin/sh
# Build ferrogres, start it on a scratch data dir, run the regression suite
# against it, stop it. Usage: scripts/ferro-regress.sh [--check|--save] [port]
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
# Default port is derived from the checkout path so parallel worktrees don't collide.
mode=${1:-}; port=${2:-$((55000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900))}
cargo build -q --release -p server --manifest-path "$root/Cargo.toml"
data="$build/ferro-$port"; sock="$build/fsock-$port"
# A stock initdb data folder: ferrogres reads its postgresql.conf (and later its catalogs).
rm -rf "$data" && mkdir -p "$sock"
"$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust --no-instructions > "$data.initdb.log" 2>&1 || { cat "$data.initdb.log"; exit 1; }
"$root/target/release/ferrogres" -D "$data" -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
pid=$!
trap 'kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null || true' EXIT
i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$data.log"; exit 1; }; sleep 0.1; done
# Our executor is slow on some catalog joins (P1-26); a per-statement timeout keeps
# one such query from stalling the whole run. pg_regress appends its own -c options.
export PGOPTIONS="${PGOPTIONS:-} -c statement_timeout=${FERRO_STATEMENT_TIMEOUT:-5s}"
"$root/scripts/regress.sh" $mode "$port" "$sock"
