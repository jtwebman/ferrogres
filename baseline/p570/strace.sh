#!/bin/sh
# P5-70: syscalls per tpcb transaction (c=1), stock vs ours, plus WAL record list and a sequential trace.
# Run in the container: FERRO_LINUX_ARGS="--cap-add SYS_PTRACE" FERRO_LINUX_CMD="sh /src/baseline/p570/strace.sh TAG" scripts/linux-check.sh cmd
set -eu
tag=${1:-x}; N=${N:-4000}
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin
out=$build/scratch/strace-$tag; mkdir -p "$out"
cd $root
cargo build -q --release -p server
scripts/stock-server.sh start 54391 >/dev/null
scripts/ferro-server.sh start 54392 >/dev/null
trap 'scripts/ferro-server.sh stop 54392; scripts/stock-server.sh stop 54391' EXIT
psql() { "$bin/psql" -X -q -h "$build/sock" -U postgres "$@"; }
for p in 54391 54392; do
  if ! psql -p $p -d bench -Atc "select 1 from pgbench_accounts limit 1" >/dev/null 2>&1; then
    psql -p $p -d postgres -c "drop database if exists bench" -c "create database bench"
    "$bin/pgbench" -q -i -s 100 -h "$build/sock" -p $p -U postgres bench > /dev/null 2>&1
  fi
done
pg() { "$bin/pgbench" -n -c 1 -j 1 -t "$2" -h "$build/sock" -p "$1" -U postgres bench > /dev/null 2>&1; }
for p in 54391 54392; do
  if [ $p = 54391 ]; then pm=$(head -1 "$build/stock-54391/postmaster.pid"); pids="$pm $(pgrep -P "$pm" | tr '\n' ' ')"; name=stock
  else pids=$(cat "$build/ferro-bench-54392.pid"); name=ours; fi
  pg $p 2000   # warm
  args=; for x in $pids; do args="$args -p $x"; done
  # shellcheck disable=SC2086
  strace -f -c -o "$out/$name.c" $args 2>/dev/null & st=$!
  sleep 1; pg $p "$N"; sleep 1; kill -INT $st; wait $st || true
  # per-thread sequential trace of 3 transactions
  # shellcheck disable=SC2086
  strace -f -tt -o "$out/$name.seq" $args 2>/dev/null & st=$!
  sleep 1; pg $p 3; sleep 1; kill -INT $st; wait $st || true
  # WAL records of 3 transactions
  l0=$(psql -p $p -d bench -Atc "select pg_current_wal_insert_lsn()")
  pg $p 3
  l1=$(psql -p $p -d bench -Atc "select pg_current_wal_insert_lsn()")
  dd=$build/stock-54391; [ $p = 54391 ] || dd=$build/ferro-bench-54392
  "$bin/pg_waldump" -p "$dd/pg_wal" -s "$l0" -e "$l1" > "$out/$name.wal" 2>&1 || true
  echo "== $name (N=$N)"; awk -v n="$N" 'NR>2 && $NF !~ /total|syscall/ && $4+0>0 {printf "%-16s %7.2f\n", $NF, $4/n} /total/ {printf "%-16s %7.2f\n", "total", $4/n}' "$out/$name.c" | sort -k2 -rn
done
echo "outputs in $out"
