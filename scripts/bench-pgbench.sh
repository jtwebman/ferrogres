#!/bin/sh
# pgbench baseline against a running server.
# Usage: scripts/bench-pgbench.sh [port] [host] [seconds]   (defaults 54320, build/sock, 60)
# Run on an idle machine; numbers from a busy one are not comparable.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
port=${1:-54320}; host=${2:-$build/sock}; secs=${3:-60}
bin="$build/pg-install/bin"
"$bin/psql" -X -q -h "$host" -p "$port" -U postgres -d postgres -c "drop database if exists bench" -c "create database bench"
"$bin/pgbench" -q -i -s 100 -h "$host" -p "$port" -U postgres bench > /dev/null 2>&1
echo "| mode | clients | tps | avg latency ms |"
echo "|---|---|---|---|"
for mode in tpcb select-only; do
  flag=""; [ $mode = select-only ] && flag="-S"
  for c in 1 8 32; do
    out=$("$bin/pgbench" $flag -c $c -j $c -T "$secs" -h "$host" -p "$port" -U postgres bench 2>/dev/null)
    tps=$(echo "$out" | sed -n 's/^tps = \([0-9.]*\).*/\1/p')
    lat=$(echo "$out" | sed -n 's/^latency average = \([0-9.]*\) ms/\1/p')
    echo "| $mode | $c | $tps | $lat |"
  done
done
