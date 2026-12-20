#!/bin/sh
# P5-103: where the session thread's futex calls come from. Container:
#   FERRO_LINUX_CMD="sh /src/baseline/p5103/futex.sh" scripts/linux-check.sh cmd
# Profiling build with futexshim.c preloaded; ddl loop, pgbench -S and tpcb c=1; prints the top stacks per workload.
set -eu
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; out=$build/scratch/futex; port=54398
mkdir -p "$out"; rm -f "$out"/*
cd $root
cargo build -q --profile profiling -p server
gcc -O1 -shared -fPIC -o "$out/shim.so" baseline/p5103/futexshim.c -ldl
data=$build/ferro-futex-$port; rm -rf "$data"
"$bin/initdb" -D "$data" -U postgres -A trust --no-instructions -E UTF8 --locale=C >/dev/null
FUTEX_LOG=$out/log FUTEX_LOG_ON=$out/on LD_PRELOAD=$out/shim.so target/profiling/ferrogres -D "$data" -p $port -k "$build/sock" -h localhost >> "$data.log" 2>&1 &
pid=$!; trap 'kill -INT $pid; wait $pid || true' EXIT
until [ -S "$build/sock/.s.PGSQL.$port" ]; do sleep 0.1; done
psql() { "$bin/psql" -X -q -h "$build/sock" -p $port -U postgres "$@"; }
psql -d postgres -c "create database bench"
"$bin/pgbench" -q -i -s 10 -h "$build/sock" -p $port -U postgres bench >/dev/null 2>&1
{ for i in $(seq 100); do echo "create table ddl_t$i (a int primary key, b text); drop table ddl_t$i;"; done; } > "$out/ddl.sql"
psql -d bench -f "$out/ddl.sql" >/dev/null   # warm
sym() {  # aggregate the log since mark $1 into $2
  tail -c +$(( $1 + 1 )) "$out/log.$pid" > "$out/$2.raw"
  awk '{print $2}' "$out/$2.raw" | sort | uniq -c | sort -rn | head -5 > "$out/$2.tids"
  cut -d' ' -f3- "$out/$2.raw" | sort | uniq -c | sort -rn | head -12 > "$out/$2.top"
  echo "=== $2: futex calls $(wc -l < "$out/$2.raw") by tid:"; cat "$out/$2.tids"
  while read -r cnt op rest; do
    echo "-- $cnt $op"
    for a in $rest; do [ "$a" = "?" ] && continue; echo "$a"; done | addr2line -f -C -i -e target/profiling/ferrogres |
      awk 'NR%2==1' | grep -v -e '^std::sys' -e '^core::' -e '^alloc::' | head -6 | sed 's/^/     /'
  done < "$out/$2.top"
}
run() {  # name, command
  m=$(stat -c %s "$out/log.$pid"); touch "$out/on"; sh -c "$2" >/dev/null 2>&1; rm -f "$out/on"; sym "$m" "$1"; }
run ddl "$bin/psql -X -q -h $build/sock -p $port -U postgres -d bench -f $out/ddl.sql"
run select "$bin/pgbench -n -S -c 1 -j 1 -t 2000 -h $build/sock -p $port -U postgres bench"
run tpcb "$bin/pgbench -n -c 1 -j 1 -t 1000 -h $build/sock -p $port -U postgres bench"
