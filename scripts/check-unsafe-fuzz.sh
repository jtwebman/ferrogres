#!/bin/sh
# Every crate that uses `unsafe` must have a fuzz target fuzz/fuzz_targets/<crate>_*.rs.
# Exception: a file marked `// unsafe-ffi-only: <reason>` (plain OS calls, no input
# data to fuzz). Keep such files tiny.
root=$(cd "$(dirname "$0")/.." && pwd)
bad=0
for c in "$root"/crates/*/; do
  name=$(basename "$c")
  files=$(grep -rLE '^// unsafe-ffi-only:' "$c/src" 2>/dev/null)
  [ -n "$files" ] || continue
  # shellcheck disable=SC2086
  if grep -hE '\bunsafe[[:space:]]*(\{|fn|impl|trait|extern)' $files | grep -qvE '^[[:space:]]*//'; then
    ls "$root"/fuzz/fuzz_targets/"$name"_*.rs >/dev/null 2>&1 || { echo "crate '$name' uses unsafe but has no fuzz/fuzz_targets/${name}_*.rs"; bad=1; }
  fi
done
exit $bad
