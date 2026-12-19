#!/bin/sh
# inclusive shares without inlined frames, for the given perf.data files (container)
cd /work/ferrogres/build/scratch
for f in "$@"; do
  echo "=== $f"
  perf report -i "$f" --children --no-inline --stdio -g none --percent-limit 0.4 --sort sym 2>/dev/null | grep -v '^#' | grep . |
    grep -v 'drop_glue\|Box<dyn\|call_once\|thread_start\|spawn_unchecked\|__rust_begin\|libc.so\|size_of_val\|for_value_raw' | head -${N:-150} | cut -c1-200
done
