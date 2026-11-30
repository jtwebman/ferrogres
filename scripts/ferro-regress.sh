#!/bin/sh
# Build ferrogres, start it on a scratch data dir, run the regression suite
# against it, stop it. Usage: scripts/ferro-regress.sh [--check|--save] [port]
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=${1:-}; port=${2:-55432}
cargo build -q --release -p server --manifest-path "$root/Cargo.toml"
data="$build/ferro-$port"; sock="$build/fsock-$port"
rm -rf "$data" && mkdir -p "$data" "$sock"
"$root/target/release/ferrogres" -D "$data" -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
pid=$!
trap 'kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null || true' EXIT
sleep 0.5
"$root/scripts/regress.sh" $mode "$port" "$sock"
