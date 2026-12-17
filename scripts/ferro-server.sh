#!/bin/sh
# Start/stop a ferrogres server (release build) for benchmarks, the counterpart of stock-server.sh.
# Usage: scripts/ferro-server.sh start|stop [port] [-c name=value ...]   (default port 54330)
# Data: build/ferro-bench-<port> (stock initdb, same postgresql.conf as stock), socket dir: build/sock.
# Env: FERRO_ALLOC=jemalloc|mimalloc runs ours with that allocator via LD_PRELOAD (Linux container, distro packages).
# Env: FERRO_BIN=path overrides the binary (e.g. target/profiling/ferrogres). Build first: cargo build --release -p server (uses this checkout's target/release/ferrogres).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
cmd=${1:-}; port=${2:-54330}; [ $# -ge 2 ] && shift 2 || shift $#
data="$build/ferro-bench-$port"
mkdir -p "$build/sock"
case "$cmd" in
  start)
    [ -d "$data" ] || "$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust --no-instructions -E UTF8 --locale=C >/dev/null
    pre=; case "${FERRO_ALLOC:-}" in
      jemalloc) pre=$(ls /usr/lib/*/libjemalloc.so.2) ;; mimalloc) pre=$(ls /usr/lib/*/libmimalloc.so.3) ;; esac
    LD_PRELOAD=$pre "${FERRO_BIN:-$root/target/release/ferrogres}" -D "$data" -p "$port" -k "$build/sock" -h localhost "$@" >> "$data.log" 2>&1 &
    echo $! > "$data.pid"
    i=0; until [ -S "$build/sock/.s.PGSQL.$port" ]; do
      i=$((i+1)); [ $i -gt 300 ] && { echo "ferrogres did not start"; tail "$data.log"; exit 1; }; sleep 0.1; done
    echo "ferrogres on port $port (host $build/sock, pid $(cat "$data.pid"))" ;;
  stop)
    pid=$(cat "$data.pid"); kill -INT "$pid"
    while kill -0 "$pid" 2>/dev/null; do sleep 0.1; done; rm -f "$data.pid" ;;
  *) echo "usage: $0 start|stop [port] [-c name=value ...]" >&2; exit 2 ;;
esac
