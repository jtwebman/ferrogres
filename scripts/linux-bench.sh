#!/bin/sh
# pgbench ours vs stock on one machine (run inside the Linux container: scripts/linux-check.sh bench).
# Usage: scripts/linux-bench.sh [seconds] [scale]   (defaults 30, 100)
# Alternates stock/ours, two rounds, prints the best tps of each and ours/stock (markdown rows).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
secs=${1:-30}; scale=${2:-100}; bin="$build/pg-install/bin"
cargo build -q --release -p server
"$root/scripts/stock-server.sh" start 54391 > /dev/null
"$root/scripts/ferro-server.sh" start 54392 > /dev/null
trap '"$root/scripts/ferro-server.sh" stop 54392; "$root/scripts/stock-server.sh" stop 54391' EXIT
for p in 54391 54392; do
  "$bin/psql" -X -q -h "$build/sock" -p $p -U postgres -d postgres -c "drop database if exists bench" -c "create database bench"
  "$bin/pgbench" -q -i -s "$scale" -h "$build/sock" -p $p -U postgres bench > /dev/null 2>&1
done
tps() { "$bin/pgbench" $1 -c "$2" -j "$2" -T "$secs" -h "$build/sock" -p "$3" -U postgres bench 2>/dev/null | sed -n 's/^tps = \([0-9.]*\).*/\1/p'; }
echo "| mode | clients | stock tps | ours tps | ours/stock |"
echo "|---|---|---|---|---|"
for m in "tpcb:1" "tpcb:8" "select-only:8"; do
  mode=${m%:*}; c=${m#*:}; flag=; [ $mode = select-only ] && flag=-S
  sb=0; ob=0
  for round in 1 2; do
    s=$(tps "$flag" "$c" 54391); o=$(tps "$flag" "$c" 54392)
    sb=$(echo "$s $sb" | awk '{print ($1>$2)?$1:$2}'); ob=$(echo "$o $ob" | awk '{print ($1>$2)?$1:$2}')
  done
  echo "| $mode | $c | $sb | $ob | $(echo "$ob $sb" | awk '{printf "%.2f", $1/$2}') |"
done
