#!/bin/sh
# P5-103: syscalls and CPU per statement, stock / base / branch. Container (needs SYS_PTRACE for strace):
#   git diff main -- crates > build/scratch/base.diff
#   FERRO_LINUX_ARGS="--cap-add SYS_PTRACE" FERRO_LINUX_CMD="sh /src/baseline/p5103/measure.sh [steps]" scripts/linux-check.sh cmd
# steps: build (base = tree minus /src/build/scratch/base.diff -> build/ferro-base, branch -> build/p5103-branch),
#        strace (syscalls per statement on the busiest server thread: ddl, select-only, tpcb, c=1), cpu (ddl session CPU).
set -eu
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; out=$build/scratch/p5103; mkdir -p "$out"
cd $root
steps=${*:-build strace cpu}
case " $steps " in *" build "*)
  patch -s -R -p1 < /src/build/scratch/base.diff
  cargo build -q --release -p server && cp target/release/ferrogres build/ferro-base
  patch -s -p1 < /src/build/scratch/base.diff
  cargo build -q --release -p server && cp target/release/ferrogres build/p5103-branch ;;
esac
psql() { "$bin/psql" -X -q -h "$build/sock" -U postgres "$@"; }
{ for i in $(seq 100); do echo "create table ddl_t$i (a int primary key, b text); drop table ddl_t$i;"; done; } > "$out/ddl.sql"
start() {  # who -> port; sets $pid (the process to trace / measure)
  if [ "$1" = stock ]; then scripts/stock-server.sh start 54391 >/dev/null; port=54391; pid=$(head -1 "$build/stock-54391/postmaster.pid")
  else FERRO_BIN=$build/$( [ "$1" = base ] && echo ferro-base || echo p5103-branch) scripts/ferro-server.sh start 54392 >/dev/null
    port=54392; pid=$(cat "$build/ferro-bench-54392.pid"); fi
  if ! psql -p $port -d bench -Atc "select 1 from pgbench_accounts limit 1" >/dev/null 2>&1; then
    psql -p $port -d postgres -c "drop database if exists bench" -c "create database bench"
    "$bin/pgbench" -q -i -s 10 -h "$build/sock" -p $port -U postgres bench > /dev/null 2>&1; fi
  psql -p $port -d bench -f "$out/ddl.sql" >/dev/null; }
stop() { if [ "$1" = stock ]; then scripts/stock-server.sh stop 54391; else scripts/ferro-server.sh stop 54392; fi; }
work() {  # name port
  case $1 in
    ddl) psql -p "$2" -d bench -f "$out/ddl.sql" >/dev/null; echo 200 ;;
    select) "$bin/pgbench" -n -S -c 1 -j 1 -t 2000 -h "$build/sock" -p "$2" -U postgres bench >/dev/null 2>&1; echo 2000 ;;
    tpcb) "$bin/pgbench" -n -c 1 -j 1 -t 500 -h "$build/sock" -p "$2" -U postgres bench >/dev/null 2>&1; echo 3500 ;;
  esac; }
case " $steps " in *" strace "*)
  for who in stock base branch; do
    start $who
    for w in ddl select tpcb; do
      strace -f -qq -o "$out/$who.$w" -p "$pid" & st=$!; sleep 1
      n=$(work $w $port); sleep 0.5; kill -INT $st; wait $st || true
      tid=$(awk '{print $1}' "$out/$who.$w" | sort | uniq -c | sort -rn | head -1 | awk '{print $2}')
      echo "== $who $w (per statement, thread $tid): $(awk -v t="$tid" -v n="$n" '$1==t {s=$2; sub(/\(.*/, "", s); if (s ~ /^[a-z_0-9]+$/) c[s]++} END {for (k in c) if (c[k]/n >= 0.05) printf "%s %.2f  ", k, c[k]/n}' "$out/$who.$w")"
    done
    stop $who
  done ;;
esac
case " $steps " in *" cpu "*)
  # ddl: server CPU (process utime+stime: exited session threads count) per create/drop pair over 1000 pairs,
  # base/branch alternating, 9 rounds each
  for i in $(seq 10); do cat "$out/ddl.sql"; done > "$out/ddl1000.sql"
  tck=$(getconf CLK_TCK)
  for r in $(seq 9); do
    for who in $( [ $((r % 2)) = 1 ] && echo "base branch" || echo "branch base"); do
      start $who
      c0=$(awk '{print $14+$15}' /proc/$pid/stat)
      psql -p $port -d bench -f "$out/ddl1000.sql" >/dev/null; sleep 0.2
      c1=$(awk '{print $14+$15}' /proc/$pid/stat)
      echo "cpu $who $(( (c1 - c0) * 1000000 / tck / 1000 ))"; stop $who
    done
  done | awk '{v[$2]=v[$2] " " $3} END {for (k in v) print "ddl cpu us/pair", k ":" v[k]}' ;;
esac
