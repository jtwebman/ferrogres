#!/bin/sh
# Every crate that uses `unsafe` must have a fuzz target fuzz/fuzz_targets/<crate>_*.rs.
root=$(cd "$(dirname "$0")/.." && pwd)
bad=0
for c in "$root"/crates/*/; do
  name=$(basename "$c")
  if grep -rhE '\bunsafe[[:space:]]*(\{|fn|impl|trait|extern)' "$c/src" | grep -qvE '^[[:space:]]*//' 2>/dev/null; then
    ls "$root"/fuzz/fuzz_targets/"$name"_*.rs >/dev/null 2>&1 || { echo "crate '$name' uses unsafe but has no fuzz/fuzz_targets/${name}_*.rs"; bad=1; }
  fi
done
exit $bad
