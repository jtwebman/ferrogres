#!/bin/sh
# Ours with our allocator (crates/alloc, P5-51) vs glibc malloc vs LD_PRELOAD mimalloc (P5-47). Run in the Linux container:
#   FERRO_LINUX_CMD='scripts/alloc-bench.sh pgbench [secs] [rounds]' scripts/linux-check.sh cmd
#   FERRO_LINUX_CMD='scripts/alloc-bench.sh tpch [rounds]' scripts/linux-check.sh cmd   (needs SF1 loaded by linux-bench.sh tpch)
# Variants alternate each round (order rotates); ALLOC_VARIANTS picks them (default "ours glibc mimalloc", also jemalloc).
# ours = default build; the others = a build without the `alloc` feature (system malloc, LD_PRELOAD for jemalloc/mimalloc).
# Prints one line per run: variant, workload, tps, server CPU us/xact, VmHWM MB.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
bin="$build/pg-install/bin"; port=54392; data="$build/ferro-bench-$port"
what=${1:-pgbench}; shift || true
cargo build -q --release -p server --no-default-features --features xml,contrib,tls
cp "$root/target/release/ferrogres" "$root/target/release/ferrogres-sysalloc"
cargo build -q --release -p server
variants=${ALLOC_VARIANTS:-ours glibc mimalloc}; nvar=$(echo $variants | wc -w)
cpu() { awk '{print ($14+$15)*1000000/'"$(getconf CLK_TCK)"'}' "/proc/$1/stat"; }  # us
hwm() { awk '/VmHWM/{printf "%d", $2/1024}' "/proc/$1/status"; }
start() {
  case $1 in ours) a=; b="$root/target/release/ferrogres" ;; glibc) a=; b="$root/target/release/ferrogres-sysalloc" ;;
    *) a=$1; b="$root/target/release/ferrogres-sysalloc" ;; esac
  FERRO_ALLOC=$a FERRO_BIN=$b "$root/scripts/ferro-server.sh" start $port >/dev/null; pid=$(cat "$data.pid"); }
stop() { "$root/scripts/ferro-server.sh" stop $port; }
trap 'stop 2>/dev/null || true' EXIT
psql() { "$bin/psql" -X -q -h "$build/sock" -p $port -U postgres "$@"; }
rot() { n=$1; set -- $variants; i=0; while [ $i -lt $((n % nvar)) ]; do set -- "$@" "$1"; shift; i=$((i+1)); done; echo "$@"; }
if [ $what = pgbench ]; then
  secs=${1:-20}; rounds=${2:-3}
  start ours
  [ "$(psql -d postgres -Atc "select count(*) from pg_database where datname='bench'")" = 1 ] || {
    psql -d postgres -c "create database bench"; "$bin/pgbench" -q -i -s 100 -h "$build/sock" -p $port -U postgres bench >/dev/null 2>&1; }
  stop
  for r in $(seq "$rounds"); do
    for v in $(rot $((r-1))); do
      for m in "-S:1" "-S:8" ":1" ":8"; do
        flag=${m%%:*}; c=${m#*:}
        start "$v"; c0=$(cpu "$pid")
        out=$("$bin/pgbench" $flag -c "$c" -j "$c" -T "$secs" -h "$build/sock" -p $port -U postgres bench 2>/dev/null)
        c1=$(cpu "$pid"); n=$(echo "$out" | sed -n 's/^number of transactions actually processed: //p')
        tps=$(echo "$out" | sed -n 's/^tps = \([0-9.]*\).*/\1/p')
        echo "$v ${flag:-tpcb} c=$c tps=$tps cpu_us_per_xact=$(echo "$c0 $c1 $n" | awk '{printf "%.0f", ($2-$1)/$3}') rss_mb=$(hwm "$pid") load=$(cut -d' ' -f1 /proc/loadavg)"
        stop
      done
    done
  done
else
  rounds=${1:-2}; qdir="$build/tpch/queries"
  for r in $(seq "$rounds"); do
    for v in $(rot $((r-1))); do
      start "$v"; tot=0
      for q in $(seq 1 22); do
        t0=$(date +%s.%N)
        PGOPTIONS="-c max_parallel_workers_per_gather=0 -c statement_timeout=300s" psql -A -t -d tpch -f "$qdir/q$q.sql" >/dev/null
        tot=$(echo "$t0 $(date +%s.%N) $tot" | awk '{print $3+$2-$1}')
      done
      echo "$v tpch-serial-all22 total_s=$tot rss_mb=$(hwm "$pid") load=$(cut -d' ' -f1 /proc/loadavg)"
      stop
    done
  done
fi
