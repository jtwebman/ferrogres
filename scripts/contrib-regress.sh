#!/bin/sh
# Run each contrib module's pg_regress tests against ferrogres (or stock with --stock).
# Usage: scripts/contrib-regress.sh [--check|--save|--stock] [port]
#   --check: fail if the pass count is below tests/$suite-passcount.txt.
#   --save:  write tests/$suite-passcount.txt and tests/$suite-passlist.txt (module/test).
#   --stock: don't start ferrogres; use a stock server already running
#            (scripts/stock-server.sh start; port default 54320, host build/sock).
# The per-module pg_regress command lines come from the stock build's meson test
# introspection (the "<module>-running/regress" tests = upstream's installcheck set),
# so the test lists, --load-extension, --dlpath etc. are upstream's. Modules without
# such a test (NO_INSTALLCHECK / runningcheck: false) are skipped, except those in TEMPCONF below
# (needing --temp-config): each runs its "<module>/regress" test on a server of its own, the
# module's config file appended to its postgresql.conf (not with --stock).
# scripts/modules-regress.sh runs this same script for src/test/modules (SUITE=modules, see there).
# Env: FERRO_CONTRIB_ONLY (regex of modules, e.g. 'dblink|cube'; for dblink/postgres_fdw on stock,
# start the stock server with PGHOST=build/sock PGUSER=postgres), FERRO_CONTRIB_TIMEOUT (seconds per module, default 600), FERRO_TEST_TIMEOUT (per psql, 120).
set -u
suite=${SUITE:-contrib}; suitepath=${SUITE_PATH:-/upstream/contrib/}  # (modules-regress.sh overrides)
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
# modules run on a server of their own with their --temp-config
TEMPCONF=${SUITE_TEMPCONF:-test_decoding pg_stat_statements pg_freespacemap pg_walinspect basic_archive}
pid=; watchdog=; tpid=; dirs=
cleanup() {
  [ -n "$watchdog" ] && kill $watchdog 2>/dev/null
  [ -n "$tpid" ] && { kill -INT $tpid 2>/dev/null; wait $tpid 2>/dev/null; }
  [ -n "$pid" ] && { kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; }
  # data dirs go (each is ~1 GB; hundreds filled the disk once); their logs stay
  [ -n "$dirs" ] && rm -rf $dirs
  [ -n "$lock" ] && rmdir "$lock"; true; }
trap cleanup EXIT

# start_server DATA PORT [CONF]: a fresh cluster in DATA (CONF appended to its
# postgresql.conf) serving on $sock; sets $started to its pid
start_server() {
  rm -rf "$1" "$sock/.s.PGSQL.$2" && mkdir -p "$sock"
  dirs="$dirs $1"
  "$build/pg-install/bin/initdb" -D "$1" -U postgres -A trust --no-instructions > "$1.initdb.log" 2>&1 || { cat "$1.initdb.log"; exit 1; }
  # modules stock doesn't build (uuid-ossp) ship their extension files in crates/contrib/share
  # (src/test/modules: the stock build's tmp_install has their SQL-only extensions' files)
  ecp="$root/crates/contrib/share"
  [ "$suite" = modules ] && ecp="$ecp:$build/pg/tmp_install$build/pg-install/share/postgresql"
  echo "extension_control_path = '\$system:$ecp'" >> "$1/postgresql.conf"
  # (as pg_regress --temp-instance: its max_prepared_transactions, then the --temp-config)
  [ -n "${3:-}" ] && { echo "max_prepared_transactions = 2"; cat "$3"; } >> "$1/postgresql.conf"
  "$root/target/release/ferrogres" -D "$1" -c ferrogres.allow_classical_crypto=on -p "$2" -k "$sock" -h localhost > "$1.log" 2>&1 &
  started=$!
  i=0; until [ -S "$sock/.s.PGSQL.$2" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$1.log"; exit 1; }; sleep 0.1; done
}

if [ -z "$stock" ]; then
  cargo build -q --release -p server --features test-libs --manifest-path "$root/Cargo.toml" || exit 1
  data="$build/cferro-$port"; sock="$build/csock-$port"
  export PGHOST="$sock" PGUSER=postgres  # dblink/postgres_fdw connect back via libpq defaults
  start_server "$data" "$port"; pid=$started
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

out="$build/$suite/$port"
rm -rf "$out" && mkdir -p "$out"
# lines: "SKIP<TAB>module" or "module<TAB>tests<TAB>pg_regress args"
python3 -I - "$build/pg/meson-info/intro-tests.json" "$([ -z "$stock" ] && echo "$TEMPCONF")" "$root" "$stock" "$suitepath" "${SUITE_SKIP:-}" > "$out/modules.tsv" <<'PY'
import json, os, sys
run, norun = {}, set()
def tests(c, i):  # meson lists them after --tests, or (modules) as the trailing args or --schedule-less names
    return c[c.index("--tests") + 1:i] if "--tests" in c else []
tempconf = set(sys.argv[2].split())
for t in json.load(open(sys.argv[1])):
    n, c = t["name"], t["cmd"]
    if not n.endswith("/regress"): continue
    srcdir = c[c.index("--srcdir") + 1] if "--srcdir" in c else c[c.index("--inputdir") + 1]
    if sys.argv[5] not in srcdir + "/": continue
    m = n[:-len("/regress")]
    if m.endswith("-running"):
        i = c.index("--")
        a, args, j = c[i + 2:], [], 0  # skip "--" and the pg_regress path
        while j < len(a):
            if a[j] in ("--bindir", "--outputdir"): j += 2; continue
            args.append(a[j]); j += 1
        run[m[:-len("-running")]] = (args, c[c.index("--tests") + 1:i])
    elif m in tempconf:
        i = c.index("--")
        a, args, j = c[i + 2:], [], 0
        while j < len(a):
            if a[j] in ("--bindir", "--outputdir", "--temp-instance", "--port"): j += 2; continue
            args.append(a[j]); j += 1
        # no --temp-config in the test's command: the module's own <module>.conf, if any (commit_ts)
        conf = srcdir + "/" + m + ".conf"
        if "--temp-config" not in args and os.path.exists(conf): args += ["--temp-config", conf]
        run[m] = (args, tests(c, i))
    else: norun.add(m)
# PL/Perl and PL/Python are not shipped (DEVIATIONS.md): their transform modules aren't run
notshipped = {m for m in run if m.endswith(("_plperl", "_plpython"))}
for m in sorted(notshipped): print("NOTSHIPPED\t" + m)
skipc = set(sys.argv[6].split())  # C-internals-only modules (DEVIATIONS.md)
for m in sorted(skipc & set(run)): print("CSKIP\t" + m); del run[m]
for m in sorted(norun - set(run) - skipc): print("SKIP\t" + m)
for m in sorted(set(run) - notshipped): print(m + "\t" + " ".join(run[m][1]) + "\t" + " ".join(run[m][0]))
# uuid-ossp: stock is built without a UUID library, so it has no test; ours is run against
# upstream's expected files (uuid_ossp.out is the OSSP library's output)
if not sys.argv[4] and sys.argv[5] == "/upstream/contrib/":
    d = sys.argv[3] + "/upstream/contrib/uuid-ossp"
    print("uuid-ossp\tuuid_ossp\t--inputdir " + d + " --expecteddir " + d + " --dbname regression_uuid_ossp")
PY
grep '^SKIP' "$out/modules.tsv" | cut -f2 | tr '\n' ' ' | sed "s/^/$suite: skipped (no installcheck): /;s/\$/\n/"
grep '^CSKIP' "$out/modules.tsv" | cut -f2 | tr '\n' ' ' | sed "s/^/$suite: skipped (C internals only, DEVIATIONS.md): /;s/\$/\n/"
grep '^NOTSHIPPED' "$out/modules.tsv" | cut -f2 | tr '\n' ' ' | sed "s/^/$suite: not shipped (DEVIATIONS.md): /;s/\$/\n/"
mtimeout=${FERRO_CONTRIB_TIMEOUT:-600}
: > "$out/passed.txt"
grep -E "^(${FERRO_CONTRIB_ONLY:-[a-z_0-9-]+})	" "$out/modules.tsv" | while IFS="	" read -r mod names args; do
  d="$out/$mod"; mkdir -p "$d"
  # upstream's own --inputdir/--expecteddir/--dlpath/--load-extension; output goes under $d
  # cwd = the module's source dir (tests \copy 'data/..' relative to it, as upstream's runner does)
  srcdir=$(echo $args | tr ' ' '\n' | grep -A1 '^--inputdir$' | tail -1)
  mport=$port
  conf=$(echo $args | tr ' ' '\n' | grep -A1 '^--temp-config$' | tail -1)
  if [ -n "$conf" ]; then
    # (the config is the server's: pg_regress gets no --temp-config without --temp-instance)
    args=$(echo $args | sed -E 's/--temp-config [^ ]+//')
    mport=$((port + 1000)); start_server "$data-$mod" "$mport" "$conf"; tpid=$started
  fi
  # shellcheck disable=SC2086
  ( cd "$srcdir" && exec "$build/pg/src/test/regress/pg_regress" --host="$sock" --port="$mport" --user=postgres \
    --bindir="$build/pg-install/bin" --outputdir="$d" $args $names ) > "$d/run.log" 2>&1 &
  rp=$!
  # (stdout closed: an orphaned sleep must not hold the tee pipe open)
  ( sleep "$mtimeout"; kill $rp 2>/dev/null ) >/dev/null 2>&1 & tp=$!
  wait $rp; kill $tp 2>/dev/null
  [ -n "$tpid" ] && { kill -INT $tpid 2>/dev/null; wait $tpid 2>/dev/null; tpid=; rm -rf "$data-$mod"; }
  n=$(echo $names | wc -w | tr -d ' ')
  sed -nE 's/^ok +[0-9]+ +[-+] +([^ ]+).*/\1/p' "$d/run.log" | sed "s|^|$mod/|" >> "$out/passed.txt"
  echo "$mod $(grep -cE '^ok ' "$d/run.log")/$n"
done | tee "$out/summary.txt"
total=$(grep -E "^(${FERRO_CONTRIB_ONLY:-[a-z_0-9-]+})	" "$out/modules.tsv" | awk -F'\t' '{n += split($2, a, " ")} END {print n+0}')
LC_ALL=C sort -o "$out/passed.txt" "$out/passed.txt"
passed=$(wc -l < "$out/passed.txt" | tr -d ' ')
echo "$suite: $passed/$total passed (logs: $out/<module>/run.log, diffs: regression.diffs)"
if [ "$mode" = --check ]; then
  want=$(cut -d/ -f1 "$root/tests/$suite-passcount.txt" 2>/dev/null || echo 0)
  [ -f "$root/tests/$suite-passlist.txt" ] && LC_ALL=C comm -23 "$root/tests/$suite-passlist.txt" "$out/passed.txt" | sed 's/^/$suite: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "$suite: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && echo "$passed/$total" > "$root/tests/$suite-passcount.txt"
  cp "$out/passed.txt" "$root/tests/$suite-passlist.txt"
fi
