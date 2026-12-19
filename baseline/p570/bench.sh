#!/bin/sh
# P5-70: tpcb CPU per transaction, stock / base / branch taking turns (rotating order), one data dir for base+branch.
# CPU: stock = postmaster cutime+cstime (exited backends) + live children's utime+stime; ours = process utime+stime.
# Needs build/ferro-base (base binary) in the volume; branch = target/release/ferrogres built here.
# Usage (container): sh /src/baseline/p570/bench.sh [rounds] [secs] [modes]   (env BENCH_ARGS: extra pgbench args, e.g. -S)
set -eu
rounds=${1:-5}; secs=${2:-10}; modes=${3:-"1 8"}
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin
cd $root
cargo build -q --release -p server
tck=$(getconf CLK_TCK)
scripts/stock-server.sh start 54391 >/dev/null
trap 'scripts/stock-server.sh stop 54391' EXIT
startours() { FERRO_BIN=$1 scripts/ferro-server.sh start 54392 >/dev/null; "$bin/pgbench" -n -c "$2" -j "$2" -T 3 -h "$build/sock" -p 54392 -U postgres bench >/dev/null 2>&1; }
stopours() { scripts/ferro-server.sh stop 54392; }
cpu() {
  if [ "$1" = stock ]; then pm=$(head -1 "$build/stock-54391/postmaster.pid")
    { cat /proc/$pm/stat; for c in $(pgrep -P "$pm"); do cat /proc/$c/stat 2>/dev/null | awk '{print "C", $14, $15}'; done; } |
      awk -v t="$tck" '$1=="C" {s+=$2+$3; next} {s+=$16+$17} END {print s*1000000/t}'
  else awk -v t="$tck" '{print ($14+$15)*1000000/t}' "/proc/$(cat "$build/ferro-bench-54392.pid")/stat"; fi; }
run() {  # run who port clients -> "tps us/xact"
  c0=$(cpu "$1"); out=$("$bin/pgbench" -n ${BENCH_ARGS:-} -c "$3" -j "$3" -T "$secs" -h "$build/sock" -p "$2" -U postgres bench 2>/dev/null); sleep 1; c1=$(cpu "$1")
  n=$(echo "$out" | sed -n 's/^number of transactions actually processed: //p')
  echo "$(echo "$out" | sed -n 's/^tps = \([0-9.]*\).*/\1/p' | cut -d. -f1) $(echo "$c0 $c1 $n" | awk '{printf "%.0f", ($2-$1)/$3}')"; }
for c in $modes; do
  for r in $(seq "$rounds"); do
    case $((r % 3)) in 1) order="stock base branch";; 2) order="base branch stock";; 0) order="branch stock base";; esac
    line="c=$c round $r:"
    for who in $order; do
      case $who in
        stock) res=$(run stock 54391 "$c");;
        base) startours "$build/ferro-base" "$c"; res=$(run ours 54392 "$c"); stopours;;
        branch) startours "$root/target/release/ferrogres" "$c"; res=$(run ours 54392 "$c"); stopours;;
      esac
      line="$line $who $res;"
    done
    echo "$line load $(cut -d' ' -f1 /proc/loadavg)"
  done
done
