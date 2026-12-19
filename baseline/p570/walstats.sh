#!/bin/sh
# WAL record stats for N tpcb transactions at c=C, stock vs ours (container). Usage: walstats.sh [N per client] [C] [bin]
set -eu
n=${1:-1000}; c=${2:-8}; ours=${3:-/work/ferrogres/target/release/ferrogres}
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin
cd $root
cargo build -q --release -p server
scripts/stock-server.sh start 54391 >/dev/null
FERRO_BIN=$ours scripts/ferro-server.sh start 54392 >/dev/null
trap 'scripts/ferro-server.sh stop 54392; scripts/stock-server.sh stop 54391' EXIT
psql() { "$bin/psql" -X -q -h "$build/sock" -U postgres "$@"; }
for p in 54391 54392; do
  "$bin/pgbench" -n -c "$c" -j "$c" -T 3 -h "$build/sock" -p $p -U postgres bench >/dev/null 2>&1
  psql -p $p -d bench -c checkpoint
  l0=$(psql -p $p -d bench -Atc "select pg_current_wal_insert_lsn()")
  "$bin/pgbench" -n -c "$c" -j "$c" -t "$n" -h "$build/sock" -p $p -U postgres bench 2>&1 | grep -E "^(tps|number of transactions actually)"
  l1=$(psql -p $p -d bench -Atc "select pg_current_wal_insert_lsn()")
  dd=$build/stock-54391; [ $p = 54391 ] || dd=$build/ferro-bench-54392
  echo "== port $p: $l0 .. $l1"
  "$bin/pg_waldump" -p "$dd/pg_wal" -s "$l0" -e "$l1" --stats=record 2>&1 | awk '$2+0 > 0 || /Total/' | cut -c1-120
done
