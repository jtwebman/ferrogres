#!/bin/sh
# Build ferrogres, start it on a scratch data dir, run the regression suite
# against it, stop it. Usage: scripts/ferro-regress.sh [--check|--save] [port]
# FERRO_INITDB=ours: the data dir comes from stock initdb driving ferrogres (--boot/--single);
# FERRO_INITDB=ownbin: from our own initdb (crates/initdb, target/release/initdb).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
# Default port is derived from the checkout path so parallel worktrees don't collide.
mode=${1:-}; port=${2:-$((55000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900))}
# default port: the worktree's, or the next free one (worktrees share build/,
# so two runs on one port wipe each other); the lock dir is removed on exit
lock=
if [ -z "${2:-}" ]; then
  mkdir -p "$build"
  until mkdir "$build/flock-$port" 2>/dev/null; do port=$((port + 1)); done
  lock="$build/flock-$port"
fi
cargo build -q --release -p server --features test-libs --manifest-path "$root/Cargo.toml"
[ "${FERRO_INITDB:-}" = ownbin ] && cargo build -q --release -p initdb --manifest-path "$root/Cargo.toml"
data="$build/ferro-$port"; sock="$build/fsock-$port"
# A stock initdb data folder: ferrogres reads its postgresql.conf (and later its catalogs).
rm -rf "$data" "$sock/.s.PGSQL.$port" && mkdir -p "$sock"
initdb="$build/pg-install/bin/initdb"
# FERRO_INITDB=ours: stock initdb runs ferrogres for --boot/--single (an
# install whose `postgres` is a wrapper; initdb execs the one next to it)
if [ "${FERRO_INITDB:-}" = ours ]; then
  inst="$build/initdb-inst-$port"
  rm -rf "$inst" && mkdir -p "$inst/bin"
  ln -s "$build/pg-install/share" "$inst/share" && ln -s "$build/pg-install/lib" "$inst/lib"
  cp "$build/pg-install/bin/initdb" "$inst/bin/initdb"
  cat > "$inst/bin/postgres" <<W
#!/bin/sh
exec "$root/target/release/ferrogres" "\$@"
W
  chmod +x "$inst/bin/postgres"
  initdb="$inst/bin/initdb"
fi
[ "${FERRO_INITDB:-}" = ownbin ] && initdb="$root/target/release/initdb"
"$initdb" -D "$data" -U postgres -A trust --no-instructions > "$data.initdb.log" 2>&1 || { cat "$data.initdb.log"; exit 1; }
"$root/target/release/ferrogres" -D "$data" -c ferrogres.allow_classical_crypto=on -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
pid=$!
trap 'kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; [ -n "$lock" ] && rmdir "$lock"; true' EXIT
i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$data.log"; exit 1; }; sleep 0.1; done
# Optional per-statement timeout (off by default: psql_pipeline SHOWs statement_timeout;
# the watchdog below catches hangs). pg_regress appends its own -c options.
export PGOPTIONS="${PGOPTIONS:-} -c statement_timeout=${FERRO_STATEMENT_TIMEOUT:-0}"
# Watchdog: a protocol deadlock (e.g. psql pipeline mode) isn't stopped by statement_timeout.
# Kill any psql talking to this socket that has run longer than FERRO_TEST_TIMEOUT seconds.
limit=${FERRO_TEST_TIMEOUT:-120}
( while kill -0 $pid 2>/dev/null; do
    # etime is [[dd-]hh:]mm:ss (macOS ps has no etimes)
    ps -eo pid=,etime=,command= | awk -v s="$sock" -v l="$limit" '
      $3 ~ /psql$/ && index($0, s) {
        n = split($2, a, /[-:]/); t = 0; m = (n == 4) ? 86400 : 3600
        if (n == 4) t = a[1]*86400 + a[2]*3600 + a[3]*60 + a[4]
        else if (n == 3) t = a[1]*3600 + a[2]*60 + a[3]
        else t = a[1]*60 + a[2]
        if (t > l) print $1 }' | xargs kill 2>/dev/null
    sleep 10
  done ) &
watchdog=$!
trap 'kill $watchdog 2>/dev/null; kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null; [ -n "$lock" ] && rmdir "$lock"; true' EXIT
"$root/scripts/regress.sh" $mode "$port" "$sock"
