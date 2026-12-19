#!/bin/sh
# ours vs stock on one machine (run inside the Linux container: scripts/linux-check.sh bench).
# Usage: scripts/linux-bench.sh pgbench [seconds] [scale]   (defaults 30, 100)
#        scripts/linux-bench.sh tpch [reps] [query numbers...]   (defaults 3, all 22; SF1 data in build/tpch/sf1)
#        (no argument = pgbench; a leading number is taken as pgbench seconds)
# Both servers (stock 54391, ours 54392, stock initdb data dirs, default config) run side by side;
# runs alternate stock/ours so load on the host hits both. Prints markdown rows with the best of each
# and ours/stock (pgbench: tps ratio, higher is better; tpch: time ratio, lower is better).
# tpch needs the official TPC-H kit (never committed) at build/tpch/dbgen (compiled there) and the
# SF1 .tbl files in build/tpch/sf1; each server gets one `tpch` database (~2 GB); the data dirs
# build/stock-54391 and build/ferro-bench-54392 stay for the next run (delete them when done).
# tpch also compares the md5 of every query's output between the two servers.
# Env: FERRO_BENCH_MODES (pgbench rows, e.g. "tpcb::1 tpcb::8"), FERRO_BENCH_ROUNDS (default 2; set = print each round).
# FERRO_OURS_OPTS: extra options for ours (e.g. "-c io_method=sync"; pass it with
# FERRO_LINUX_ARGS="-e FERRO_OURS_OPTS=..." through linux-check.sh).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
bin="$build/pg-install/bin"
what=pgbench
case "${1:-}" in pgbench|tpch|ddl) what=$1; shift ;; esac
cargo build -q --release -p server
"$root/scripts/stock-server.sh" start 54391 > /dev/null
# shellcheck disable=SC2086
"$root/scripts/ferro-server.sh" start 54392 ${FERRO_OURS_OPTS:-} > /dev/null
trap '"$root/scripts/ferro-server.sh" stop 54392; "$root/scripts/stock-server.sh" stop 54391' EXIT
psql() { "$bin/psql" -X -q -h "$build/sock" -U postgres "$@"; }

if [ $what = pgbench ]; then
  secs=${1:-30}; scale=${2:-100}
  for p in 54391 54392; do
    psql -p $p -d postgres -c "drop database if exists bench" -c "create database bench"
    "$bin/pgbench" -q -i -s "$scale" -h "$build/sock" -p $p -U postgres bench > /dev/null 2>&1
  done
  # server CPU (us): stock = postmaster's exited children + its live children (as baseline/p570/bench.sh), ours = all threads
  cpu() { if [ "$1" = 54391 ]; then pm=$(head -1 "$build/stock-54391/postmaster.pid")
      { cat /proc/$pm/stat; for c in $(pgrep -P "$pm"); do awk '{print "C", $14, $15}' /proc/$c/stat 2>/dev/null; done; } |
        awk -v t="$(getconf CLK_TCK)" '$1=="C" {s+=$2+$3; next} {s+=$16+$17} END {print s*1000000/t}'
    else awk '{print ($14+$15)*1000000/'"$(getconf CLK_TCK)"'}' "/proc/$(cat "$build/ferro-bench-54392.pid")/stat"; fi; }
  # prints "tps cpu_us_per_xact"
  tps() { c0=$(cpu "$3"); out=$("$bin/pgbench" $1 -c "$2" -j "$2" -T "$secs" -h "$build/sock" -p "$3" -U postgres bench 2>/dev/null); sleep 1; c1=$(cpu "$3")
    n=$(echo "$out" | sed -n 's/^number of transactions actually processed: //p')
    echo "$(echo "$out" | sed -n 's/^tps = \([0-9.]*\).*/\1/p') $(echo "$c0 $c1 $n" | awk '{printf "%.0f", ($2-$1)/$3}')"; }
  echo "| mode | clients | stock tps | ours tps | ours/stock | stock cpu us/xact | ours cpu us/xact |"
  echo "|---|---|---|---|---|---|---|"
  # name:flags:clients (flags without spaces ok: -S, "-S -M prepared" written with commas)
  for m in ${FERRO_BENCH_MODES:-tpcb::1 tpcb::8 tpcb::32 select-only:-S:1 select-only-prepared:-S,-M,prepared:1 select-only:-S:8 select-only:-S:32}; do
    mode=${m%%:*}; rest=${m#*:}; flag=$(echo "${rest%%:*}" | tr , ' '); c=${rest#*:}
    sb=0; ob=0; sc=999999; oc=999999
    for round in $(seq "${FERRO_BENCH_ROUNDS:-2}"); do
      if [ $((round % 2)) = 1 ]; then s=$(tps "$flag" "$c" 54391); o=$(tps "$flag" "$c" 54392)
      else o=$(tps "$flag" "$c" 54392); s=$(tps "$flag" "$c" 54391); fi
      [ -z "${FERRO_BENCH_ROUNDS:-}" ] || echo "  round $round $mode c=$c: stock $s ours $o load $(cut -d' ' -f1 /proc/loadavg)" >&2
      sb=$(echo "${s% *} $sb" | awk '{print ($1>$2)?$1:$2}'); ob=$(echo "${o% *} $ob" | awk '{print ($1>$2)?$1:$2}')
      sc=$(echo "${s#* } $sc" | awk '{print ($1<$2)?$1:$2}'); oc=$(echo "${o#* } $oc" | awk '{print ($1<$2)?$1:$2}')
    done
    echo "| $mode | $c | $sb | $ob | $(echo "$ob $sb" | awk '{printf "%.2f", $1/$2}') | $sc | $oc |"
  done
elif [ $what = ddl ]; then
  # 100x create/drop table loop and a COPY of SF1 lineitem (needs build/tpch/sf1/lineitem.tbl), best of $1 rounds
  reps=${1:-3}
  { for i in $(seq 100); do echo "create table ddl_t$i (a int primary key, b text); drop table ddl_t$i;"; done; } > "$build/ddl.sql"
  tms() { date +%s.%N; }
  for p in 54391 54392; do
    psql -p $p -d postgres -c "drop database if exists ddlb" -c "create database ddlb"
    psql -p $p -d ddlb -c "create table li (l_orderkey int, l_partkey int, l_suppkey int, l_linenumber int, l_quantity numeric, l_extendedprice numeric, l_discount numeric, l_tax numeric, l_returnflag text, l_linestatus text, l_shipdate date, l_commitdate date, l_receiptdate date, l_shipinstruct text, l_shipmode text, l_comment text)"
  done
  [ -f "$build/tpch/sf1/lineitem.csv" ] || sed 's/|$//' "$build/tpch/sf1/lineitem.tbl" > "$build/tpch/sf1/lineitem.csv"
  echo "| test | stock s | ours s | ours/stock |"; echo "|---|---|---|---|"
  for t in ddl copy copyidx; do   # copyidx = copy with a btree on l_orderkey
    sb=9999; ob=9999
    [ $t != copyidx ] || for p in 54391 54392; do psql -p $p -d ddlb -c "create index li_ok on li (l_orderkey)"; done
    for r in $(seq "$reps"); do
      for p in 54391 54392; do
        t0=$(tms)
        if [ $t = ddl ]; then psql -p $p -d ddlb -f "$build/ddl.sql" >/dev/null
        else psql -p $p -d ddlb -c "truncate li" -c "\\copy li from '$build/tpch/sf1/lineitem.csv' with (format csv, delimiter '|')" >/dev/null; fi
        d=$(echo "$t0 $(tms)" | awk '{printf "%.3f", $2-$1}')
        if [ $p = 54391 ]; then sb=$(echo "$d $sb" | awk '{print ($1<$2)?$1:$2}'); else ob=$(echo "$d $ob" | awk '{print ($1<$2)?$1:$2}'); fi
      done
    done
    echo "| $t | $sb | $ob | $(echo "$ob $sb" | awk '{printf "%.2f", $1/$2}') |"
  done
else
  reps=${1:-3}; [ $# -eq 0 ] || shift
  queries=${*:-$(seq 1 22)}
  kit="$build/tpch/dbgen"; qdir="$build/tpch/queries"
  [ -x "$kit/qgen" ] || { echo "build the kit first: make -C $kit" >&2; exit 1; }
  mkdir -p "$qdir"
  for q in $(seq 1 22); do   # same translation as bench-tpch.sh
    (cd "$kit" && DSS_QUERY=queries ./qgen -d "$q" | sed -e 's/day (3)/day/' \
      | perl -0pe 's/;\s*where rownum <= -1;/;/; s/;\s*where rownum <= (\d+);/\nlimit $1;/') > "$qdir/q$q.sql"
  done
  for p in 54391 54392; do
    if [ "$(psql -p $p -d postgres -Atc "select count(*) from pg_database where datname='tpch'")" = 0 ]; then
      echo "loading tpch into port $p" >&2
      TPCH_LOAD_ONLY=1 "$root/scripts/bench-tpch.sh" $p "$build/sock" 1 >&2
    fi
  done
  now() { date +%s.%N; }
  # run PORT QUERY MODE -> seconds (stdout), output md5 in $build/tpch/out.md5
  run() {
    t0=$(now)
    if PGOPTIONS="-c statement_timeout=300s $3" "$bin/psql" -X -q -A -t -h "$build/sock" -p "$1" -U postgres -d tpch -f "$qdir/q$2.sql" > "$build/tpch/out.$1" 2>"$build/tpch/err.$1"; then
      echo "$(now) $t0" | awk '{printf "%.3f", $1-$2}'
    else echo err; fi
    md5sum < "$build/tpch/out.$1" | cut -c1-8 > "$build/tpch/out.md5.$1"
  }
  for mode in "serial:-c max_parallel_workers_per_gather=0" "default:"; do
    echo; echo "### ${mode%%:*}"; echo "| query | stock s | ours s | ours/stock | same output |"; echo "|---|---|---|---|---|"
    st=0; ot=0
    for q in $queries; do
      sb=9999; ob=9999
      for r in $(seq 1 "$reps"); do
        s=$(run 54391 "$q" "${mode#*:}"); sm=$(cat "$build/tpch/out.md5.54391")
        o=$(run 54392 "$q" "${mode#*:}"); om=$(cat "$build/tpch/out.md5.54392")
        [ "$s" = err ] || sb=$(echo "$s $sb" | awk '{print ($1<$2)?$1:$2}')
        [ "$o" = err ] || ob=$(echo "$o $ob" | awk '{print ($1<$2)?$1:$2}')
      done
      same=yes; [ "$sm" = "$om" ] || same=NO
      [ "$ob" != 9999 ] || same="NO (ours failed: $(sed -n 's/.*ERROR: *//p' "$build/tpch/err.54392" | head -1))"
      st=$(echo "$st $sb" | awk '{print $1+$2}'); ot=$(echo "$ot $ob" | awk '{print $1+$2}')
      echo "| Q$q | $sb | $ob | $(echo "$ob $sb" | awk '{printf "%.2f", $1/$2}') | $same |"
    done
    echo "| total | $st | $ot | $(echo "$ot $st" | awk '{printf "%.2f", $1/$2}') | |"
  done
fi
