#!/bin/sh
# TPC-H baseline against a running server: load at scale factor SF, run the 22 queries
# with default substitutions, print each query's time.
# Usage: scripts/bench-tpch.sh [port] [host] [sf]   (defaults 54320, build/sock, 1)
# Env: TPCH_TIMEOUT=secs per-query statement_timeout (prints "timeout"; a failed query prints its error); TPCH_SKIP_LOAD=1 reuses the loaded db; TPCH_LOAD_ONLY=1 stops after the load.
# dbgen/qgen are the official TPC-H kit, under the TPC EULA: kept in build/tpch, never committed.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
port=${1:-54320}; host=${2:-$build/sock}; sf=${3:-1}
bin="$build/pg-install/bin"; kit="$build/tpch/dbgen"; data="$build/tpch/sf$sf"
psql() { "$bin/psql" -X -q -v ON_ERROR_STOP=1 -h "$host" -p "$port" -U postgres "$@"; }
if [ ! -x "$kit/dbgen" ]; then
  git clone -q --depth 1 https://github.com/electrum/tpch-dbgen.git "$kit"
  make -s -C "$kit" >/dev/null 2>&1
fi
if [ ! -f "$data/lineitem.tbl" ]; then
  mkdir -p "$data"
  (cd "$kit" && ./dbgen -q -f -s "$sf" && mv ./*.tbl "$data/")
fi
if [ -z "${TPCH_SKIP_LOAD:-}" ]; then
psql -d postgres -c "drop database if exists tpch" -c "create database tpch"
psql -d tpch -f "$kit/dss.ddl"
start=$(date +%s)
for t in region nation part supplier partsupp customer orders lineitem; do
  sed 's/|$//' "$data/$t.tbl" | psql -d tpch -c "\\copy $t from stdin with (delimiter '|')"
done
sed -e '/^CONNECT TO/d' -e 's/TPCD\.//g' \
    -e 's/ADD FOREIGN KEY \([A-Z0-9_]*\) (/ADD CONSTRAINT \1 FOREIGN KEY (/' \
    -e '/^COMMIT WORK;/d' "$kit/dss.ri" | psql -d tpch
# Indexes on foreign-key columns (allowed by the spec; without them Q17/Q20 run for hours).
psql -d tpch -c "create index on lineitem (l_orderkey)" -c "create index on lineitem (l_partkey, l_suppkey)" \
  -c "create index on orders (o_custkey)" -c "create index on partsupp (ps_suppkey)" \
  -c "create index on customer (c_nationkey)" -c "create index on supplier (s_nationkey)" \
  -c "create index on nation (n_regionkey)"
psql -d tpch -c "vacuum analyze"
echo "load (copy + keys + indexes + vacuum analyze): $(( $(date +%s) - start ))s"
fi
[ -z "${TPCH_LOAD_ONLY:-}" ] || exit 0
psql -d tpch -c "drop view if exists revenue0"  # Q15's view, left behind if it timed out
echo "| query | seconds |"; echo "|---|---|"
total=0
for q in $(seq 1 22); do
  sql=$(cd "$kit" && DSS_QUERY=queries ./qgen -d "$q" \
    | sed -e 's/day (3)/day/' | perl -0pe 's/;\s*where rownum <= -1;/;/; s/;\s*where rownum <= (\d+);/\nlimit $1;/')
  t0=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
  if err=$(echo "$sql" | PGOPTIONS="-c statement_timeout=${TPCH_TIMEOUT:-0}s" psql -d tpch -o /dev/null 2>&1); then
    t1=$(perl -MTime::HiRes=time -e 'printf "%.3f", time')
    s=$(echo "$t1 - $t0" | bc); total=$(echo "$total + $s" | bc)
  else case $err in *"statement timeout"*) s=timeout ;; *) s="error: $(echo "$err" | sed -n 's/.*ERROR: *//p' | head -1)" ;; esac; fi
  echo "| Q$q | $s |"
done
echo "| total | $total |"
