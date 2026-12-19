#!/bin/sh
# Profile the ferrogres server with perf under a workload (run in the Linux container:
#   scripts/linux-check.sh profile            # FERRO_PROFILE=select-only:32 (default)
#   FERRO_PROFILE=tpch:18 FERRO_PROFILE_SECS=30 scripts/linux-check.sh profile
# Workloads: copy:plain|idx | ddl (see below) | select-only:CLIENTS | tpcb:CLIENTS (pgbench scale 100, db bench) | tpch:Q[:serial] (SF1, db tpch; the
# query is repeated for the whole sampling window; ":serial" sets max_parallel_workers_per_gather=0).
# Needs the perf step's docker flags (linux-check.sh adds --cap-add SYS_ADMIN/PERFMON, seccomp=unconfined);
# the VM has no hardware counters, so samples are cpu-clock (on-CPU time only: lock waits do not show,
# see the futex count printed at the end). Builds `--profile profiling` (release + debug=1) with frame
# pointers into target/profiling, runs it on port 54393 (data build/ferro-bench-54393, reused between runs),
# records the server process (all its threads) with --call-graph fp, prints the top self costs, the top
# inclusive costs, and writes the full report to build/scratch/profile-<workload>.txt (perf.data next to it).
# tpch data: load it first with `scripts/linux-bench.sh tpch` (build/tpch/dbgen and sf1 in the volume).
# FERRO_PROFILE_MODE=offcpu: off-CPU time instead (P5-38): `perf record -e context-switches -c 1 --switch-events
# --call-graph fp` (no tracefs in the VM), then each switch-out of a server thread is charged the time until that thread runs again, summed per stack
# (syscall + top user frames; futex = a mutex/condvar wait, recvfrom = waiting on the client); preemptions are
# listed as [preempted]. On linuxkit 7.0 the switch events have no stacks (all "?", the report says so):
# use FERRO_PROFILE_MODE=threads, per-thread on-CPU vs off-CPU wall time from the switch events alone (P5-94 method). FERRO_PROFILE_MODE=waits: sample pg_stat_activity wait_event_type/wait_event every
# 10 ms instead (no perf); with FERRO_PROFILE_SERVER=stock it runs against stock (port 54391) for comparison.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
bin="$build/pg-install/bin"; port=54393
w=${FERRO_PROFILE:-select-only:32}; secs=${FERRO_PROFILE_SECS:-20}
kind=${w%%:*}; arg=${w#*:}
out="$build/scratch/profile-$(echo "$w" | tr : -)"; mkdir -p "$build/scratch"
mode=${FERRO_PROFILE_MODE:-cpu}
if [ "${FERRO_PROFILE_SERVER:-ours}" = stock ]; then
  port=54391; out="$out-stock"
  "$root/scripts/stock-server.sh" start $port > /dev/null
  trap '"$root/scripts/stock-server.sh" stop $port' EXIT
  pid=$(head -1 "$build/stock-$port/postmaster.pid")   # perf follows backends forked after attach; pgbench's are set below
else
  # RUSTFLAGS replaces .cargo/config.toml rustflags, so repeat +lse here (else every atomic is an outlined call
  # and profiles overstate atomics; benchmark builds already get +lse from the config)
  # (FERRO_PROFILE_BIN: an already built binary instead, e.g. a base build to compare with)
  if [ -n "${FERRO_PROFILE_BIN:-}" ]; then export FERRO_BIN="$FERRO_PROFILE_BIN"; else
    RUSTFLAGS="-Cforce-frame-pointers=yes -Ctarget-feature=+lse" cargo build -q --profile profiling -p server
    export FERRO_BIN="$root/target/profiling/ferrogres"; fi
  "$root/scripts/ferro-server.sh" start $port > /dev/null
  pid=$(cat "$build/ferro-bench-$port.pid")
  trap '"$root/scripts/ferro-server.sh" stop $port' EXIT
fi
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
  copy|ddl)   # copy:plain | copy:idx (btree on l_orderkey) | ddl: SF1 lineitem COPY / create+drop table, repeated (needs build/tpch/sf1/lineitem.csv from `linux-bench.sh ddl`)
    psql -d postgres -c "drop database if exists prof" -c "create database prof"
    psql -d prof -c "create table li (l_orderkey int, l_partkey int, l_suppkey int, l_linenumber int, l_quantity numeric, l_extendedprice numeric, l_discount numeric, l_tax numeric, l_returnflag text, l_linestatus text, l_shipdate date, l_commitdate date, l_receiptdate date, l_shipinstruct text, l_shipmode text, l_comment text)"
    [ "$arg" != idx ] || psql -d prof -c "create index li_ok on li (l_orderkey)"
    (end=$(( $(date +%s) + secs + 8 )); while [ "$(date +%s)" -lt $end ]; do
       if [ $kind = ddl ]; then for i in $(seq 100); do echo "create table ddl_t$i (a int primary key, b text); drop table ddl_t$i;"; done | psql -d prof > /dev/null
       else psql -d prof -c "truncate li" -c "\\copy li from '$build/tpch/sf1/lineitem.csv' with (format csv, delimiter '|')" > /dev/null; fi; done) & ;;
  *) echo "unknown workload $w" >&2; exit 2 ;;
esac
wl=$!
sleep 5   # warm up
if [ "${FERRO_PROFILE_SERVER:-ours}" = stock ] && [ "$mode" != waits ]; then
  # stock = one process per backend. pgbench's connections predate the perf attach, so attach to them directly
  # (`perf -a` is blocked in the container); other workloads fork a backend per psql, which perf follows from the postmaster.
  case $kind in select-only|tpcb)
    pid=$(psql -d postgres -Atc "select string_agg(pid::text, ',') from pg_stat_activity where backend_type = 'client backend' and application_name = 'pgbench'") ;;
  esac
  [ -n "$pid" ] || { echo "no stock backend pid found" >&2; exit 1; }
fi
if [ "$mode" = waits ]; then
  printf '%s\n\\watch interval=0.01 count=%d\n' "select coalesce(wait_event_type, 'CPU') || ' ' || coalesce(wait_event, '')
    from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid() and state <> 'idle'" \
    $((secs * 100)) | psql -d postgres -At \
    | grep . | sort | uniq -c | sort -rn > "$out.waits"
  wait $wl || true
  { echo "# $w, ${secs}s, pg_stat_activity samples of active client backends"; cat "$out.waits"; } > "$out-waits.txt"
  head -40 "$out-waits.txt"; exit
fi
if [ "$mode" = threads ]; then
  # per-thread on/off-CPU wall split from switch events alone (works without stacks; the P5-94 method)
  perf record -q -e context-switches -c 1 --switch-events -p $pid -o "$out-threads.data" -- sleep "$secs" 2>&1 | grep -v schedstat || true
  wait $wl || true
  perf script -i "$out-threads.data" -F comm,tid,time --show-switch-events 2>/dev/null | perl -e '
    my (%last, %on, %off, %n, %comm, $t0, $t1);
    while (<STDIN>) { next unless /^\s*(\S.*?)\s+(\d+)\s+(\d+\.\d+):\s*PERF_RECORD_SWITCH (IN|OUT)/;
      my ($c, $tid, $t, $d) = ($1, $2, $3, $4); $comm{$tid} = $c; $t0 //= $t; $t1 = $t;
      if ($d eq "OUT") { $on{$tid} += $t - $last{$tid} if defined $last{$tid}; $n{$tid}++; } elsif (defined $last{$tid}) { $off{$tid} += $t - $last{$tid}; }
      $last{$tid} = $t; }
    printf "window %.1f s; per thread (first-to-last switch): tid comm on-CPU ms, off-CPU ms, on%%, switch-outs\n", $t1 - $t0;
    printf "%8s %-16s %9.0f %9.0f %5.1f%% %7d\n", $_, $comm{$_}, 1000 * ($on{$_} // 0), 1000 * ($off{$_} // 0),
      100 * ($on{$_} // 0) / (($on{$_} // 0) + ($off{$_} // 0) || 1), $n{$_}
      for sort { ($on{$b} // 0) <=> ($on{$a} // 0) } keys %comm;
  ' > "$out-threads.txt"
  head -45 "$out-threads.txt"; echo "(full report: $out-threads.txt)"; exit
fi
if [ "$mode" = offcpu ]; then
  perf record -q -e context-switches -c 1 --switch-events --call-graph fp -p $pid -o "$out-offcpu.data" -- sleep "$secs" \
    2>&1 | grep -v schedstat || true
  wait $wl || true
  perf script -i "$out-offcpu.data" -F tid,time,ip,sym --show-switch-events 2>/dev/null | perl -e '
    my $total = 0; my (%out, %stk, %ms, $cur, @fr);
    sub flush { return unless defined $cur;
      my @u = grep { !/^(__|el0|do_|invoke_|futex_|schedule|ret_|arch_|wait_woken|sk_wait|inet_|tcp_|unix_|sock_|_raw|preempt|\[unknown\]|syscall$|<?(std|core|alloc)::|<(std|core|alloc)|<<)/ } @fr;
      my ($sys) = map { /^__arm64_sys_(\w+)/ ? $1 : () } @fr; $sys //= "?";
      $stk{$cur} = join(" < ", $sys, grep { defined } @u[0..9]); @fr = (); undef $cur; }
    while (<STDIN>) {
      if (/^\s*(\d+)\s+(\d+\.\d+):\s*PERF_RECORD_SWITCH (IN|OUT)\s*(\S*)/) { flush(); my ($tid, $t) = ($1, $2);
        if ($3 eq "OUT") { $out{$tid} = [$t, $4 eq "preempt" ? "[preempted]" : $stk{$tid} // "?"]; }
        elsif ($out{$tid}) { my $d = ($t - $out{$tid}[0]) * 1000; $ms{$out{$tid}[1]} += $d; $total += $d; delete $out{$tid}; }
      } elsif (/^\s*(\d+)\s+(\d+\.\d+):/) { flush(); $cur = $1; }
      elsif (defined $cur && /^\s+[0-9a-f]+\s+(\S+)/) { my $f = $1; $f =~ s/::h[0-9a-f]{16}$//; push @fr, $f; }
    }
    flush(); printf "total off-CPU %.0f ms over all server threads\n", $total;
    printf "%9.1f ms %5.1f%%  %s\n", $ms{$_}, 100 * $ms{$_} / $total, $_ for grep { defined } (sort { $ms{$b} <=> $ms{$a} } keys %ms)[0..59];
  ' > "$out-offcpu.txt"
  # linuxkit 7.0 (no tracefs, no BPF --off-cpu): switch events carry no stacks, so everything lands in "?"
  [ "$(awk 'NR==2 {print $4}' "$out-offcpu.txt")" != "?" ] ||
    echo "NOTE: no call stacks in switch events on this kernel; use FERRO_PROFILE_MODE=threads for the per-thread on/off-CPU split" >> "$out-offcpu.txt"
  head -45 "$out-offcpu.txt"; echo "(full report: $out-offcpu.txt)"; exit
fi
perf record -q -e cpu-clock -F 499 --call-graph fp -p $pid -o "$out.data" -- sleep "$secs" 2>&1 | grep -v schedstat || true
wait $wl || true
{ echo "# $w, ${secs}s, $(nproc) cpus visible"
  echo "## self"; perf report -i "$out.data" --no-children --stdio -g none --percent-limit 0.3 2>/dev/null | grep -v '^#' | grep .
  echo "## inclusive (children)"; perf report -i "$out.data" --children --stdio -g none --percent-limit 1 2>/dev/null | grep -v '^#' | grep .
  echo "## threads"; perf report -i "$out.data" --no-children --stdio -g none --sort comm 2>/dev/null | grep -v '^#' | grep . | head -5
} > "$out.txt"
head -60 "$out.txt"; echo "(full report: $out.txt)"
