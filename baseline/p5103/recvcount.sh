#!/bin/sh
# P5-103: recv/EAGAIN/epoll_wait counts per statement for the stock backend, no strace (recvshim.c).
#   FERRO_LINUX_CMD="sh /src/baseline/p5103/recvcount.sh" scripts/linux-check.sh cmd
set -eu
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; out=$build/scratch/recv; mkdir -p "$out"; rm -f "$out"/cnt.*
cd $root
gcc -O1 -shared -fPIC -o "$out/shim.so" baseline/p5103/recvshim.c -ldl
"$bin/pg_ctl" -D "$build/stock-54391" -l "$build/stock-54391.recv.log" -w -o "-p 54391 -k $build/sock" stop >/dev/null 2>&1 || true
CNT_LOG=$out/cnt LD_PRELOAD=$out/shim.so "$bin/pg_ctl" -D "$build/stock-54391" -l "$build/stock-54391.recv.log" -w -o "-p 54391 -k $build/sock" start >/dev/null
trap '"$bin/pg_ctl" -D "$build/stock-54391" -w stop >/dev/null' EXIT
{ for i in $(seq 100); do echo "create table ddl_t$i (a int primary key, b text); drop table ddl_t$i;"; done; } > "$out/ddl.sql"
for w in "ddl:200:$bin/psql -X -q -h $build/sock -p 54391 -U postgres -d bench -f $out/ddl.sql" \
         "select:20000:$bin/pgbench -n -S -c 1 -j 1 -t 20000 -h $build/sock -p 54391 -U postgres bench" \
         "tpcb:7000:$bin/pgbench -n -c 1 -j 1 -t 1000 -h $build/sock -p 54391 -U postgres bench"; do
  name=${w%%:*}; r=${w#*:}; n=${r%%:*}; cmd=${r#*:}
  rm -f "$out"/cnt.*; $cmd >/dev/null 2>&1; sleep 0.5
  echo "stock $name per statement: $(cat "$out"/cnt.* | sort -t' ' -k2 -n | tail -1 | awk -v n=$n '{printf "recv %.2f eagain %.2f epoll_wait %.2f", $2/n, $4/n, $6/n}')"
done
