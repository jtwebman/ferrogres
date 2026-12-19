#!/bin/sh
# recreate stock's bench db, then profstock.sh at 1 and 8 clients (container, perf caps). Output in build/scratch/profstock-*.out
set -eu
root=/work/ferrogres; build=$root/build; bin=$build/pg-install/bin; cd $root
scripts/stock-server.sh start 54391 >/dev/null
"$bin/psql" -X -q -h "$build/sock" -p 54391 -U postgres -d postgres -c "drop database if exists bench" -c "create database bench"
"$bin/pgbench" -q -i -s 100 -h "$build/sock" -p 54391 -U postgres bench >/dev/null 2>&1
scripts/stock-server.sh stop 54391 >/dev/null
for c in 1 8; do sh baseline/p570/profstock.sh $c 20 > build/scratch/profstock-$c.out 2>&1; done
