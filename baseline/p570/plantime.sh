#!/bin/sh
# P5-96/P5-100: Planning Time (ms) of TPC-H queries, stock vs ours: cold = min of 5 fresh psql sessions, warm = min of 9 repeats in one session
# (after one warm-up). Needs the tpch db on both servers (linux-bench.sh tpch). Usage (container): sh /src/baseline/p570/plantime.sh "8 5 9"
set -eu
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; cd $root
scripts/stock-server.sh start 54391 >/dev/null
scripts/ferro-server.sh start 54392 >/dev/null
trap 'scripts/ferro-server.sh stop 54392; scripts/stock-server.sh stop 54391' EXIT
for q in ${1:-8 5 9}; do
  sql=$(sed -e '/^--/d' -e 's/;[[:space:]]*$//' "$build/tpch/queries/q$q.sql" | sed '/^[[:space:]]*limit/d' | tr '\n' ' ')
  for p in 54391 54392; do
    cold=999; for i in 1 2 3 4 5; do
      t=$("$bin/psql" -X -q -A -t -h "$build/sock" -U postgres -d tpch -p $p -c "explain (summary) $sql" | sed -n 's/^Planning Time: \([0-9.]*\) ms/\1/p')
      cold=$(echo "$t $cold" | awk '{print ($1<$2)?$1:$2}'); done
    { echo "explain (summary) $sql;"; for i in 1 2 3 4 5 6 7 8 9 10; do echo "explain (summary) $sql;"; done; } > $build/scratch/pt.sql
    warm=$("$bin/psql" -X -q -A -t -h "$build/sock" -U postgres -d tpch -p $p -f $build/scratch/pt.sql | sed -n 's/^Planning Time: \([0-9.]*\) ms/\1/p' | sed 1d | sort -n | head -1)
    echo "Q$q port $p ($([ $p = 54391 ] && echo stock || echo ours)): cold $cold warm $warm"
  done
done
