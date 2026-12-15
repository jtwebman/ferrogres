#!/bin/sh
# Run upstream's ECPG regression tests (src/interfaces/ecpg/test: stock ecpg preprocessor,
# programs linked against libecpg/libpq, run by pg_regress_ecpg) against ferrogres.
# Usage: scripts/ecpg-regress.sh [--check|--save|--stock] [port]
#   --check: fail if the pass count is below tests/ecpg-passcount.txt.
#   --save:  write tests/ecpg-passcount.txt and tests/ecpg-passlist.txt.
#   --stock: use the stock server already running (scripts/stock-server.sh start, port 54320).
# The preprocessed test programs and pg_regress_ecpg come from the stock build in build/pg
# (`ninja -C build/pg testprep` builds them; not rebuilt here). Command line and schedule are
# upstream's (meson's `ecpg/ecpg` test), without --temp-instance: ferrogres runs with
# max_prepared_transactions=2, as pg_regress's temp instance does.
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=; stock=
case "${1:-}" in --check|--save) mode=$1; shift ;; --stock) stock=1; shift ;; esac
explicit=${1:-}
if [ -n "$stock" ]; then port=${1:-54320}; sock="$build/sock"
else port=${1:-$((57000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900))}; fi
lock=
if [ -z "$explicit" ] && [ -z "$stock" ]; then
  mkdir -p "$build"
  until mkdir "$build/eclock-$port" 2>/dev/null; do port=$((port + 1)); done
  lock="$build/eclock-$port"
fi
pid=; data=
cleanup() {
  [ -n "$pid" ] && { kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; }
  [ -n "$data" ] && rm -rf "$data"
  [ -n "$lock" ] && rmdir "$lock"; true; }
trap cleanup EXIT

if [ -z "$stock" ]; then
  cargo build -q --release -p server --manifest-path "$root/Cargo.toml" || exit 1
  data="$build/ecferro-$port"; sock="$build/ecsock-$port"
  rm -rf "$data" "$sock" && mkdir -p "$sock"
  "$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust --no-instructions > "$data.initdb.log" 2>&1 \
    || { cat "$data.initdb.log"; exit 1; }
  echo "max_prepared_transactions = 2" >> "$data/postgresql.conf"
  "$root/target/release/ferrogres" -D "$data" -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
  pid=$!
  i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$data.log"; exit 1; }; sleep 0.1; done
fi

t="$build/pg/src/interfaces/ecpg/test"
out="$build/ecpg/$port"
rm -rf "$out" && mkdir -p "$out"
# the programs load libecpg, libpgtypes and libpq of the stock build
libs="$build/pg/src/interfaces/ecpg/compatlib:$build/pg/src/interfaces/libpq:$build/pg/src/interfaces/ecpg/ecpglib:$build/pg/src/interfaces/ecpg/pgtypeslib"
export DYLD_LIBRARY_PATH="$libs${DYLD_LIBRARY_PATH:+:$DYLD_LIBRARY_PATH}" LD_LIBRARY_PATH="$libs${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export PATH="$build/pg-install/bin:$t:$PATH"
export PGHOST="$sock" PGPORT="$port" PGUSER=postgres
mtimeout=${FERRO_ECPG_TIMEOUT:-900}
( cd "$t" && exec "$t/pg_regress_ecpg" --host="$sock" --port="$port" --user=postgres --bindir= \
    --inputdir="$t" --expecteddir="$root/upstream/src/interfaces/ecpg/test" --dlpath="$t" \
    --max-concurrent-tests=20 --dbname=ecpg1_regression,ecpg2_regression \
    --create-role=regress_ecpg_user1,regress_ecpg_user2 --outputdir="$out" \
    --schedule="$root/upstream/src/interfaces/ecpg/test/ecpg_schedule" sql/twophase ) > "$out/run.log" 2>&1 &
rp=$!
( sleep "$mtimeout"; kill $rp 2>/dev/null ) >/dev/null 2>&1 & tp=$!
wait $rp; kill $tp 2>/dev/null
LC_ALL=C sed -nE 's/^ok +[0-9]+ +[-+] +([^ ]+).*/\1/p' "$out/run.log" | LC_ALL=C sort > "$out/passed.txt"
passed=$(wc -l < "$out/passed.txt" | tr -d ' ')
total=$(grep -cE '^(ok|not ok) ' "$out/run.log")
echo "ecpg: $passed/$total passed (log: $out/run.log, diffs: $out/regression.diffs)"
if [ "$mode" = --check ]; then
  want=$(cut -d/ -f1 "$root/tests/ecpg-passcount.txt" 2>/dev/null || echo 0)
  [ -f "$root/tests/ecpg-passlist.txt" ] && LC_ALL=C comm -23 "$root/tests/ecpg-passlist.txt" "$out/passed.txt" | sed 's/^/ecpg: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "ecpg: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && echo "$passed/$total" > "$root/tests/ecpg-passcount.txt"
  cp "$out/passed.txt" "$root/tests/ecpg-passlist.txt"
fi
