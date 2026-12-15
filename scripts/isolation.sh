#!/bin/sh
# Run upstream's isolation suite (src/test/isolation) against ferrogres.
# Usage: scripts/isolation.sh [--check|--save] [port]
#   ISOLATION_MODULE=<m> runs src/test/modules/<m> instead: its specs/ and its sql/ regress
#   files (pg_regress), with its extra.conf and our extension files (crates/contrib/share);
#   pass counts in tests/isolation-<m>-passcount.txt / -passlist.txt.
#   ISOLATION_MODULE=contrib/<m> runs upstream/contrib/<m>'s specs/ (isolation only, no sql/) with
#   --load-extension=<m>; its counts are in tests/isolation-<m>-passcount.txt too.
#   Starts a release ferrogres on a scratch stock-initdb data dir, runs pg_isolation_regress
#   with a per-spec watchdog, stops it. Results/diffs: build/isolation/<port>/.
#   --check: fail if the pass count is below tests/isolation-passcount.txt.
#   --save:  write tests/isolation-passcount.txt and tests/isolation-passlist.txt.
# Env: ISOLATION_STOCK=1  run against a stock server (pg-install) instead, to validate the harness.
#      ISOLATION_TIMEOUT  seconds before a hung isolationtester is killed (default 240).
#      ISOLATION_SPECS    space-separated spec names to run instead of the whole schedule.
#      TEMP_CONFIG        extra file appended to postgresql.conf (like upstream's make TEMP_CONFIG / --temp-config).
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=
case "${1:-}" in --check|--save) mode=$1; shift ;; esac
# default port: the worktree's, or the next free one (the socket dir is the
# lock: worktrees share build/, so two runs on one port wipe each other)
if [ -n "${1:-}" ]; then
  port=$1; rm -rf "$build/isock-$port"; mkdir -p "$build/isock-$port"
else
  port=$((56000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900)); mkdir -p "$build"
  until mkdir "$build/isock-$port" 2>/dev/null; do port=$((port + 1)); done
fi
module=${ISOLATION_MODULE:-}
ldext=
case "$module" in
  contrib/*) iso="$root/upstream/$module"; ldext=${module#contrib/}; module=$ldext ;;
  *) iso="$root/upstream/src/test/${module:+modules/}${module:-isolation}" ;;
esac
counts="$root/tests/isolation${module:+-$module}"
out="$build/isolation/$port"
rm -rf "$out" && mkdir -p "$out/expected"
data="$build/iso-$port"; sock="$build/isock-$port"
rm -rf "$data"
"$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust --no-instructions -E UTF8 --locale=C > "$out/initdb.log" 2>&1 || { cat "$out/initdb.log"; exit 1; }
# Upstream runs prepared-transactions{,-cic} (check-prepared-txns) with a temp config enabling 2PC; its CI
# appends src/tools/ci/pg_ci_base.conf (max_prepared_transactions = 10) to every test cluster. Do the same.
echo "max_prepared_transactions = 10" >> "$data/postgresql.conf"
[ -n "${TEMP_CONFIG:-}" ] && cat "$TEMP_CONFIG" >> "$data/postgresql.conf"
if [ -n "$module" ]; then
  [ -f "$iso/extra.conf" ] && cat "$iso/extra.conf" >> "$data/postgresql.conf"
  # a contrib module's --temp-config (its *.conf)
  [ -n "$ldext" ] && cat "$iso"/*.conf >> "$data/postgresql.conf"
  echo "extension_control_path = '\$system:$root/crates/contrib/share'" >> "$data/postgresql.conf"
fi
if [ -n "${ISOLATION_STOCK:-}" ]; then
  "$build/pg-install/bin/pg_ctl" -D "$data" -l "$out/server.log" -w -o "-p $port -k $sock -c listen_addresses=" start > /dev/null || exit 1
  stop() { "$build/pg-install/bin/pg_ctl" -D "$data" -m fast -w stop > /dev/null 2>&1; }
else
  cargo build -q --release -p server --features test-libs --manifest-path "$root/Cargo.toml" || exit 1
  "$root/target/release/ferrogres" -D "$data" -c ferrogres.allow_classical_crypto=on -p "$port" -k "$sock" -h localhost > "$out/server.log" 2>&1 &
  pid=$!
  stop() { kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; }
fi
watchdog=
cleanup() { [ -n "$watchdog" ] && { kill $watchdog; wait $watchdog; } 2>/dev/null; stop; rm -rf "$data" "$sock"; }
trap cleanup EXIT
i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "server did not start"; cat "$out/server.log"; exit 1; }; sleep 0.1; done
# Watchdog: kill an isolationtester started by this run (a descendant of this script; never other runs') once it has
# run longer than the limit; the spec then fails (connection lost) and the run continues. etime is [[dd-]hh:]mm:ss.
limit=${ISOLATION_TIMEOUT:-240}
me=$$
( while :; do
    ps -eo pid=,ppid=,etime=,command= | awk -v l="$limit" -v root="$me" '
      { pid[NR] = $1; ppid[$1] = $2; et[$1] = $3; cmd[$1] = $4 }
      END {
        for (i = 1; i <= NR; i++) {
          p = pid[i]
          if (cmd[p] !~ /isolationtester$/) continue
          q = ppid[p]; mine = 0
          for (d = 0; d < 20 && q > 1; d++) { if (q == root) { mine = 1; break }; q = ppid[q] }
          if (!mine) continue
          n = split(et[p], a, /[-:]/)
          if (n == 4) t = a[1]*86400 + a[2]*3600 + a[3]*60 + a[4]
          else if (n == 3) t = a[1]*3600 + a[2]*60 + a[3]
          else t = a[1]*60 + a[2]
          if (t > l) print p
        }
      }' | xargs kill 2>/dev/null
    sleep 5
  done ) &
watchdog=$!
cp "$iso"/expected/*.out "$out/expected/"
total=0; : > "$out/run.log"; : > "$out/all.diffs"
# a module's regress files first (pg_regress, like its REGRESS list; a spec failing half way
# can leave injection points attached); cwd = the module's dir
if [ -n "$module" ] && [ -d "$iso/sql" ] && [ -z "${ISOLATION_SPECS:-}" ]; then
  names=$(cd "$iso/sql" && ls ./*.sql | sed 's|^./||;s/\.sql$//')
  total=$((total + $(echo $names | wc -w)))
  mkdir -p "$out/regress"
  # shellcheck disable=SC2086
  ( cd "$iso" && "$build/pg/src/test/regress/pg_regress" --host="$sock" --port="$port" --user=postgres \
    --bindir="$build/pg-install/bin" --dlpath="$build/pg/src/test/regress" --inputdir="$iso" \
    --outputdir="$out/regress" --dbname=contrib_regression $names ) > "$out/regress/run.log" 2>&1
  # (pg_regress's forked children can repeat its buffered lines)
  grep -E '^(not )?ok ' "$out/regress/run.log" | awk '!seen[$0]++' >> "$out/run.log"
  [ -f "$out/regress/regression.diffs" ] && cat "$out/regress/regression.diffs" >> "$out/all.diffs"
fi
# One pg_isolation_regress run per spec on a fresh database, so a spec that dies half way
# (leaving tables behind) can't cascade "already exists" failures into the later ones.
# pg_isolation_regress finds isolationtester next to itself; specs are read from inputdir/specs.
if [ -n "$module" ]; then schedule=$(cd "$iso/specs" && ls ./*.spec | sed 's|^./||;s/\.spec$//')
else schedule=$(grep -E '^test:' "$iso/isolation_schedule" | sed 's/^test://'); fi
for t in ${ISOLATION_SPECS:-$schedule}; do
  total=$((total+1))
  "$build/pg-install/bin/dropdb" -h "$sock" -p "$port" -U postgres --force --if-exists isolation_regression > /dev/null 2>&1
  "$build/pg-install/bin/createdb" -h "$sock" -p "$port" -U postgres isolation_regression || exit 1
  # (--use-existing skips pg_regress's --load-extension)
  [ -n "$ldext" ] && ! grep -q "CREATE EXTENSION" "$iso/specs/$t.spec" && { "$build/pg-install/bin/psql" -qX -h "$sock" -p "$port" -U postgres -d isolation_regression -c "CREATE EXTENSION $ldext" || exit 1; }
  "$build/pg/src/test/isolation/pg_isolation_regress" --host="$sock" --port="$port" --user=postgres \
    --use-existing --bindir="$build/pg-install/bin" \
    --inputdir="$iso" --expecteddir="$out" --outputdir="$out" "$t" 2>&1 | grep -E '^(not )?ok ' >> "$out/run.log"
  [ -f "$out/regression.diffs" ] && cat "$out/regression.diffs" >> "$out/all.diffs"
done
mv "$out/all.diffs" "$out/regression.diffs"
passed=$(grep -cE '^ok ' "$out/run.log")
echo "isolation${module:+ $module}: $passed/$total passed (log: $out/run.log, diffs: $out/regression.diffs)"
sed -nE 's/^ok +[0-9]+ +[-+] +([^ ]+).*/\1/p' "$out/run.log" | LC_ALL=C sort > "$out/passed.txt"
if [ "$mode" = --check ]; then
  want=$(cut -d/ -f1 "$counts-passcount.txt" 2>/dev/null || echo 0)
  [ -f "$counts-passlist.txt" ] && LC_ALL=C comm -23 "$counts-passlist.txt" "$out/passed.txt" | sed 's/^/isolation: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "isolation: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && echo "$passed/$total" > "$counts-passcount.txt"
  cp "$out/passed.txt" "$counts-passlist.txt"
fi
