#!/bin/sh
# Random-query differential fuzzer: stock Postgres vs ferrogres (P0-9).
# Usage: scripts/qfuzz.sh [seeds] [count] [stock_target ferro_target]
#   seeds: one seed or a quoted list ("1 2 3"), default 1; count per seed, default 1000.
#   Targets (/socket/dir:port or host:port) use running servers; without them both
#   servers are started on free ports and stopped afterwards.
# Repros (original + minimized) go to build/qfuzz/<seed>-<n>.sql. Extra qfuzz
# options via QFUZZ_OPTS (e.g. "--no-gucs -v").
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
seeds=${1:-1}; count=${2:-1000}
cargo build -q --release -p difftest -p server --features server/test-libs --manifest-path "$root/Cargo.toml"
locks=; spid=; fpid=
cleanup() {
  [ -n "$fpid" ] && { kill -INT "$fpid" 2>/dev/null; wait "$fpid" 2>/dev/null; }
  [ -n "$spid" ] && "$root/scripts/stock-server.sh" stop "$sport" 2>/dev/null
  for l in $locks; do rmdir "$l"; done
  true
}
trap cleanup EXIT
# A port no other run has locked (the lock dir is removed on exit).
free_port() {
  p=$1
  until mkdir "$build/flock-$p" 2>/dev/null; do p=$((p + 1)); done
  echo "$p"
}
if [ -n "${4:-}" ]; then
  a=$3; b=$4
else
  mkdir -p "$build"
  base=$((56000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 800))
  sport=$(free_port "$base"); locks="$locks $build/flock-$sport"
  fport=$(free_port $((sport + 1))); locks="$locks $build/flock-$fport"
  "$root/scripts/stock-server.sh" start "$sport" >/dev/null; spid=1
  data="$build/qfuzz-ferro-$fport"; sock="$build/fsock-$fport"
  rm -rf "$data" "$sock/.s.PGSQL.$fport" && mkdir -p "$sock"
  # Same encoding and locale as the stock server, so text sorts alike.
  "$build/pg-install/bin/initdb" -D "$data" -U postgres -A trust -E UTF8 --locale=C --no-instructions > "$data.initdb.log" 2>&1 || { cat "$data.initdb.log"; exit 1; }
  "$root/target/release/ferrogres" -D "$data" -c ferrogres.allow_classical_crypto=on -p "$fport" -k "$sock" > "$data.log" 2>&1 &
  fpid=$!
  i=0; until [ -S "$sock/.s.PGSQL.$fport" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; cat "$data.log"; exit 1; }; sleep 0.1; done
  a="$build/sock:$sport"; b="$sock:$fport"
fi
status=0; load=--load
for s in $seeds; do
  # shellcheck disable=SC2086
  "$root/target/release/qfuzz" --a "$a" --b "$b" --seed "$s" --count "$count" $load \
    --out "$root/build/qfuzz" ${QFUZZ_OPTS:-} || status=$?
  load=
done
exit $status
