#!/bin/sh
# Profile the ferrogres server with perf under a workload (run in the Linux container:
#   scripts/linux-check.sh profile            # FERRO_PROFILE=select-only:32 (default)
#   FERRO_PROFILE=tpch:18 FERRO_PROFILE_SECS=30 scripts/linux-check.sh profile
# Workloads: select-only:CLIENTS | tpcb:CLIENTS (pgbench scale 100, db bench) | tpch:Q[:serial] (SF1, db tpch; the
# query is repeated for the whole sampling window; ":serial" sets max_parallel_workers_per_gather=0).
# Needs the perf step's docker flags (linux-check.sh adds --cap-add SYS_ADMIN/PERFMON, seccomp=unconfined);
# the VM has no hardware counters, so samples are cpu-clock (on-CPU time only: lock waits do not show,
# see the futex count printed at the end). Builds `--profile profiling` (release + debug=1) with frame
# pointers into target/profiling, runs it on port 54393 (data build/ferro-bench-54393, reused between runs),
# records the server process (all its threads) with --call-graph fp, prints the top self costs, the top
# inclusive costs, and writes the full report to build/scratch/profile-<workload>.txt (perf.data next to it).
# tpch data: load it first with `scripts/linux-bench.sh tpch` (build/tpch/dbgen and sf1 in the volume).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
bin="$build/pg-install/bin"; port=54393
w=${FERRO_PROFILE:-select-only:32}; secs=${FERRO_PROFILE_SECS:-20}
kind=${w%%:*}; arg=${w#*:}
out="$build/scratch/profile-$(echo "$w" | tr : -)"; mkdir -p "$build/scratch"
RUSTFLAGS="-Cforce-frame-pointers=yes" cargo build -q --profile profiling -p server
export FERRO_BIN="$root/target/profiling/ferrogres"
"$root/scripts/ferro-server.sh" start $port > /dev/null
pid=$(cat "$build/ferro-bench-$port.pid")
trap '"$root/scripts/ferro-server.sh" stop $port' EXIT
psql() { "$bin/psql" -X -q -h "$build/sock" -p $port -U postgres "$@"; }
case $kind in
  select-only|tpcb)
    if ! psql -d bench -Atc "select 1 from pgbench_accounts limit 1" >/dev/null 2>&1; then
      psql -d postgres -c "drop database if exists bench" -c "create database bench"
      "$bin/pgbench" -q -i -s 100 -h "$build/sock" -p $port -U postgres bench > /dev/null 2>&1
    fi
    flag=; [ $kind = select-only ] && flag=-S
    # shellcheck disable=SC2086
    "$bin/pgbench" $flag -c "$arg" -j "$arg" -T $((secs + 8)) -h "$build/sock" -p $port -U postgres bench > "$out.workload" 2>&1 & ;;
  tpch)
    q=${arg%%:*}; opts=; [ "$arg" != "$q" ] && opts="-c max_parallel_workers_per_gather=0"
    if [ "$(psql -d postgres -Atc "select count(*) from pg_database where datname='tpch'")" = 0 ]; then
      TPCH_LOAD_ONLY=1 "$root/scripts/bench-tpch.sh" $port "$build/sock" 1
    fi
    (cd "$build/tpch/dbgen" && DSS_QUERY=queries ./qgen -d "$q" | sed -e 's/day (3)/day/' \
      | perl -0pe 's/;\s*where rownum <= -1;/;/; s/;\s*where rownum <= (\d+);/\nlimit $1;/') > "$out.sql"
    (end=$(( $(date +%s) + secs + 8 )); while [ "$(date +%s)" -lt $end ]; do
       PGOPTIONS="$opts" "$bin/psql" -X -q -A -t -h "$build/sock" -p $port -U postgres -d tpch -f "$out.sql" > /dev/null; done) & ;;
  *) echo "unknown workload $w" >&2; exit 2 ;;
esac
wl=$!
sleep 5   # warm up
perf record -q -e cpu-clock -F 499 --call-graph fp -p $pid -o "$out.data" -- sleep "$secs" 2>&1 | grep -v schedstat || true
wait $wl || true
{ echo "# $w, ${secs}s, $(nproc) cpus visible"
  echo "## self"; perf report -i "$out.data" --no-children --stdio -g none --percent-limit 0.3 2>/dev/null | grep -v '^#' | grep .
  echo "## inclusive (children)"; perf report -i "$out.data" --children --stdio -g none --percent-limit 1 2>/dev/null | grep -v '^#' | grep .
  echo "## threads"; perf report -i "$out.data" --no-children --stdio -g none --sort comm 2>/dev/null | grep -v '^#' | grep . | head -5
} > "$out.txt"
head -60 "$out.txt"; echo "(full report: $out.txt)"
