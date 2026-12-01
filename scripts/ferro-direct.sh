#!/bin/sh
# Secondary metric until pg_regress can run on ferrogres: run each regression .sql file
# directly with psql (database "postgres", fresh stock initdb) and compare with upstream's
# expected output. Prints leading lines that match and files that match fully.
# Usage: scripts/ferro-direct.sh [--save] [port]   (--save writes tests/directcount.txt)
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=; [ "${1:-}" = --save ] && { mode=save; shift; }
port=${1:-$((56000 + $(printf %s "$root" | cksum | cut -d' ' -f1) % 900))}
bin="$build/pg-install/bin"; regress="$root/upstream/src/test/regress"
cargo build -q --release -p server --manifest-path "$root/Cargo.toml"
data="$build/direct-$port"; sock="$build/fsock-$port"; out="$build/direct/$port"
rm -rf "$data" "$out" && mkdir -p "$sock" "$out"
"$bin/initdb" -D "$data" -U postgres --no-instructions -E UTF8 --locale=C >/dev/null 2>&1
"$root/target/release/ferrogres" -D "$data" -p "$port" -k "$sock" -h localhost > "$data.log" 2>&1 &
pid=$!
trap 'kill -INT $pid 2>/dev/null; wait $pid 2>/dev/null || true' EXIT
i=0; until [ -S "$sock/.s.PGSQL.$port" ]; do i=$((i+1)); [ $i -gt 100 ] && { echo "ferrogres did not start"; exit 1; }; sleep 0.1; done
export PG_ABS_SRCDIR="$regress" PG_ABS_BUILDDIR="$out" PG_LIBDIR="$build/pg/src/test/regress" PG_DLSUFFIX=.dylib
export PGTZ=PST8PDT PGDATESTYLE='Postgres, MDY' PGOPTIONS='-c intervalstyle=postgres_verbose'
python3 - "$bin/psql" "$sock" "$port" "$regress" "$out" <<'PY'
import os, subprocess, sys
psql, sock, port, regress, out = sys.argv[1:]
tests = [t for l in open(f"{regress}/parallel_schedule") if l.startswith("test:") for t in l[5:].split()]
lead = total = full = 0
rows = []
for t in tests:
    exp = open(f"{regress}/expected/{t}.out", errors="replace").read().splitlines()
    try:
        r = subprocess.run([psql, "-X", "-a", "-q", "-h", sock, "-p", port, "-U", "postgres", "-d", "postgres",
                            "-f", f"{regress}/sql/{t}.sql"], capture_output=True, text=True, errors="replace", timeout=60)
        got = (r.stdout + r.stderr).splitlines()
    except subprocess.TimeoutExpired:
        got = []
    n = next((i for i, (a, b) in enumerate(zip(exp, got)) if a != b), min(len(exp), len(got)))
    lead += n; total += len(exp)
    if got == exp: full += 1
    rows.append(f"{t} {n}/{len(exp)}{' FULL' if got == exp else ''}")
open(f"{out}/per-file.txt", "w").write("\n".join(rows) + "\n")
print(f"direct: {full}/{len(tests)} files match fully, {lead}/{total} leading lines (per file: {out}/per-file.txt)")
PY
