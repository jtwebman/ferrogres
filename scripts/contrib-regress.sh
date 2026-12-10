#!/bin/sh
# Run each contrib module's pg_regress tests against ferrogres (or stock with --stock).
# Usage: scripts/contrib-regress.sh [--check|--save|--stock] [port]
#   --check: fail if the pass count is below tests/contrib-passcount.txt.
#   --save:  write tests/contrib-passcount.txt and tests/contrib-passlist.txt (module/test).
#   --stock: don't start ferrogres; use a stock server already running
#            (scripts/stock-server.sh start; port default 54320, host build/sock).
# The per-module pg_regress command lines come from the stock build's meson test
# introspection (the "<module>-running/regress" tests = upstream's installcheck set),
# so the test lists, --load-extension, --dlpath etc. are upstream's. Modules without
# such a test (NO_INSTALLCHECK / runningcheck: false, e.g. needing --temp-config) are skipped.
# Env: FERRO_CONTRIB_ONLY (regex of modules, e.g. 'dblink|cube'; for dblink/postgres_fdw on stock,
# start the stock server with PGHOST=build/sock PGUSER=postgres), FERRO_CONTRIB_TIMEOUT (seconds per module, default 600), FERRO_TEST_TIMEOUT (per psql, 120).
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=; stock=
case "${1:-}" in --check|--save) mode=$1; shift ;; --stock) stock=1; shift ;; esac
explicit=${1:-}
if [ -n "$stock" ]; then port=${1:-54320}; sock="$build/sock"
else port=${1:-$((57000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900))}; fi
# default port: the worktree's, or the next free one; the lock dir is removed on exit
lock=
if [ -z "$explicit" ] && [ -z "$stock" ]; then
  mkdir -p "$build"
  until mkdir "$build/clock-$port" 2>/dev/null; do port=$((port + 1)); done
  lock="$build/clock-$port"
fi
pid=; watchdog=
cleanup() {
  [ -n "$watchdog" ] && kill $watchdog 2>/dev/null
  [ -n "$pid" ] && { kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; }
  [ -n "$lock" ] && rmdir "$lock"; true; }
trap cleanup EXIT

if [ -z "$stock" ]; then
  # with XML support, as stock is built (--with-libxml): xml2 needs it, no other module's tests touch XML
  cargo build -q --release -p server --features xml --manifest-path "$root/Cargo.toml" || exit 1
  data="$build/cferro-$port"; sock="$build/csock-$port"
  export PGHOST="$sock" PGUSER=postgres  # dblink/postgres_fdw connect back via libpq defaults
  rm -rf "$data" "$sock/.s.PGSQL.$port" && mkdir -p "$sock"
  "$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust --no-instructions > "$data.initdb.log" 2>&1 || { cat "$data.initdb.log"; exit 1; }
  "$root/target/release/ferrogres" -D "$data" -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
  pid=$!
  i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$data.log"; exit 1; }; sleep 0.1; done
  # kill psqls on this socket that ran longer than the limit (protocol deadlocks)
  limit=${FERRO_TEST_TIMEOUT:-120}
  ( while kill -0 $pid 2>/dev/null; do
      ps -eo pid=,etime=,command= | awk -v s="$sock" -v l="$limit" '
        $3 ~ /psql$/ && index($0, s) {
          n = split($2, a, /[-:]/)
          if (n == 4) t = a[1]*86400 + a[2]*3600 + a[3]*60 + a[4]
          else if (n == 3) t = a[1]*3600 + a[2]*60 + a[3]
          else t = a[1]*60 + a[2]
          if (t > l) print $1 }' | xargs kill 2>/dev/null
      sleep 10
    done ) &
  watchdog=$!
fi
export PGOPTIONS="${PGOPTIONS:-} -c statement_timeout=${FERRO_STATEMENT_TIMEOUT:-0}"

out="$build/contrib/$port"
rm -rf "$out" && mkdir -p "$out"
# lines: "SKIP<TAB>module" or "module<TAB>tests<TAB>pg_regress args"
python3 -I - "$build/pg/meson-info/intro-tests.json" > "$out/modules.tsv" <<'PY'
import json, sys
run, norun = {}, set()
for t in json.load(open(sys.argv[1])):
    n, c = t["name"], t["cmd"]
    if not n.endswith("/regress"): continue
    if "/upstream/contrib/" not in c[c.index("--srcdir") + 1] + "/": continue
    m = n[:-len("/regress")]
    if m.endswith("-running"):
        i = c.index("--")
        a, args, j = c[i + 2:], [], 0  # skip "--" and the pg_regress path
        while j < len(a):
            if a[j] in ("--bindir", "--outputdir"): j += 2; continue
            args.append(a[j]); j += 1
        run[m[:-len("-running")]] = (args, c[c.index("--tests") + 1:i])
    else: norun.add(m)
# PL/Perl and PL/Python are not shipped (DEVIATIONS.md): their transform modules aren't run
notshipped = {m for m in run if m.endswith(("_plperl", "_plpython"))}
for m in sorted(notshipped): print("NOTSHIPPED\t" + m)
for m in sorted(norun - set(run)): print("SKIP\t" + m)
for m in sorted(set(run) - notshipped): print(m + "\t" + " ".join(run[m][1]) + "\t" + " ".join(run[m][0]))
PY
grep '^SKIP' "$out/modules.tsv" | cut -f2 | tr '\n' ' ' | sed 's/^/contrib: skipped (no installcheck): /;s/$/\n/'
grep '^NOTSHIPPED' "$out/modules.tsv" | cut -f2 | tr '\n' ' ' | sed 's/^/contrib: not shipped (DEVIATIONS.md): /;s/$/\n/'
mtimeout=${FERRO_CONTRIB_TIMEOUT:-600}
: > "$out/passed.txt"
grep -E "^(${FERRO_CONTRIB_ONLY:-[a-z_0-9]+})	" "$out/modules.tsv" | while IFS="	" read -r mod names args; do
  d="$out/$mod"; mkdir -p "$d"
  # upstream's own --inputdir/--expecteddir/--dlpath/--load-extension; output goes under $d
  # cwd = the module's source dir (tests \copy 'data/..' relative to it, as upstream's runner does)
  srcdir=$(echo $args | tr ' ' '\n' | grep -A1 '^--inputdir$' | tail -1)
  # shellcheck disable=SC2086
  ( cd "$srcdir" && exec "$build/pg/src/test/regress/pg_regress" --host="$sock" --port="$port" --user=postgres \
    --bindir="$build/pg-install/bin" --outputdir="$d" $args $names ) > "$d/run.log" 2>&1 &
  rp=$!
  # (stdout closed: an orphaned sleep must not hold the tee pipe open)
  ( sleep "$mtimeout"; kill $rp 2>/dev/null ) >/dev/null 2>&1 & tp=$!
  wait $rp; kill $tp 2>/dev/null
  n=$(echo $names | wc -w | tr -d ' ')
  sed -nE 's/^ok +[0-9]+ +[-+] +([^ ]+).*/\1/p' "$d/run.log" | sed "s|^|$mod/|" >> "$out/passed.txt"
  echo "$mod $(grep -cE '^ok ' "$d/run.log")/$n"
done | tee "$out/summary.txt"
total=$(grep -E "^(${FERRO_CONTRIB_ONLY:-[a-z_0-9]+})	" "$out/modules.tsv" | awk -F'\t' '{n += split($2, a, " ")} END {print n+0}')
sort -o "$out/passed.txt" "$out/passed.txt"
passed=$(wc -l < "$out/passed.txt" | tr -d ' ')
echo "contrib: $passed/$total passed (logs: $out/<module>/run.log, diffs: regression.diffs)"
if [ "$mode" = --check ]; then
  want=$(cut -d/ -f1 "$root/tests/contrib-passcount.txt" 2>/dev/null || echo 0)
  [ -f "$root/tests/contrib-passlist.txt" ] && comm -23 "$root/tests/contrib-passlist.txt" "$out/passed.txt" | sed 's/^/contrib: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "contrib: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && echo "$passed/$total" > "$root/tests/contrib-passcount.txt"
  cp "$out/passed.txt" "$root/tests/contrib-passlist.txt"
fi
