#!/bin/sh
# Run upstream's full test suite (meson's check-world) on the stock build.
# Usage: scripts/check-world.sh [extra meson test args]
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# build/ lives in the main checkout, shared by all worktrees.
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
export PERL5LIB="$HOME/perl5/lib/perl5${PERL5LIB:+:$PERL5LIB}"
start=$(date +%s)
meson test -C "$build/pg" -q --print-errorlogs --num-processes "$(sysctl -n hw.ncpu)" "$@" \
  > "$build/check-world.log" 2>&1 || true
echo "elapsed: $(( $(date +%s) - start ))s"
# Per-suite pass/fail from meson's JSON log.
python3 - "$build/pg/meson-logs/testlog.json" <<'PY'
import json, sys, collections
c = collections.defaultdict(collections.Counter)
fails = []
for line in open(sys.argv[1]):
    t = json.loads(line)
    suite = t["name"].split(":")[0].strip() if ":" in t["name"] else "?"
    c[suite][t["result"]] += 1
    if t["result"] not in ("OK", "SKIP"):
        fails.append(f'{t["result"]} {t["name"]}')
tot = collections.Counter()
for s in sorted(c):
    tot.update(c[s])
    print(f"{s:30} " + " ".join(f"{k}={v}" for k, v in sorted(c[s].items())))
print("TOTAL " + " ".join(f"{k}={v}" for k, v in sorted(tot.items())))
for f in fails: print(f)
PY
