#!/bin/sh
# Run upstream's main regression suite against an already running server.
# Usage: scripts/regress.sh [--check|--save] [port] [host]
#   port defaults to 54320, host to build/sock.
#   --check: fail if the pass count is below tests/passcount.txt.
#   --save:  write the pass count to tests/passcount.txt (do this only for ferrogres).
# Expected files: upstream's, overlaid by tests/overrides/expected/ (see DEVIATIONS.md).
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
# build/ lives in the main checkout, shared by all worktrees.
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=
case "${1:-}" in --check|--save) mode=$1; shift ;; esac
port=${1:-54320}
host=${2:-$build/sock}
regress="$root/upstream/src/test/regress"
schedule=${FERRO_SCHEDULE:-$regress/parallel_schedule}
out="$build/regress/$port"
rm -rf "$out" && mkdir -p "$out/expected"
cp "$regress"/expected/*.out "$out/expected/"
[ -d "$root/tests/overrides/expected" ] && cp "$root"/tests/overrides/expected/*.out "$out/expected/" 2>/dev/null
total=$(grep -E '^test:' "$schedule" | sed 's/^test://' | wc -w | tr -d ' ')
"$build/pg/src/test/regress/pg_regress" --host="$host" --port="$port" --user=postgres \
  --bindir="$build/pg-install/bin" --dlpath="$build/pg/src/test/regress" \
  --inputdir="$regress" --expecteddir="$out" --outputdir="$out" \
  --schedule="$schedule" --max-connections=20 > "$out/run.log" 2>&1
passed=$(grep -cE '^ok ' "$out/run.log")
echo "regress: $passed/$total passed (log: $out/run.log, diffs: $out/regression.diffs)"
# Names of passing files, so a drop names the files that stopped passing.
sed -nE 's/^ok +[0-9]+ +[-+] +([^ ]+).*/\1/p' "$out/run.log" | LC_ALL=C sort > "$out/passed.txt"
if [ "$mode" = --check ]; then
  want=$(cut -d/ -f1 "$root/tests/passcount.txt" 2>/dev/null || echo 0)
  [ -f "$root/tests/passlist.txt" ] && LC_ALL=C comm -23 "$root/tests/passlist.txt" "$out/passed.txt" | sed 's/^/regress: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "regress: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && echo "$passed/$total" > "$root/tests/passcount.txt"
  cp "$out/passed.txt" "$root/tests/passlist.txt"
fi
