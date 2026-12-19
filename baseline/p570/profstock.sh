#!/bin/sh
# perf profile of stock's postgres processes under tpcb (container, perf caps). Usage: profstock.sh CLIENTS [secs]
set -eu
c=${1:-1}; secs=${2:-20}
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; out=$build/scratch/profile-stock-tpcb-$c
cd $root
scripts/stock-server.sh start 54391 >/dev/null
trap 'scripts/stock-server.sh stop 54391' EXIT
"$bin/pgbench" -n -c "$c" -j "$c" -T $((secs + 8)) -h "$build/sock" -p 54391 -U postgres bench > "$out.workload" 2>&1 &
wl=$!
sleep 5
pm=$(head -1 "$build/stock-54391/postmaster.pid")
perf record -q -e cpu-clock -F 499 --call-graph fp -p "$(pgrep -d, -P "$pm")" -o "$out.data" -- sleep "$secs" 2>&1 | grep -v schedstat || true
wait $wl || true
grep tps "$out.workload"
perf report -i "$out.data" --no-children --stdio -g none --percent-limit 0.5 --sort sym 2>/dev/null | grep -v '^#' | grep . | head -50
echo "## inclusive"
perf report -i "$out.data" --children --no-inline --stdio -g none --percent-limit 0.8 --sort sym 2>/dev/null | grep -v '^#' | grep . | head -150 | cut -c1-160
