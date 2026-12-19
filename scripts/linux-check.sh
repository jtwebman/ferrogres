#!/bin/sh
# Build the Linux image (docker/Dockerfile) and run commands in it (P9-10a).
# Usage: scripts/linux-check.sh [step...]    steps: cmd | shell | sync | build | stock | check | regress | isolation | contrib | modules | ecpg | bench | profile
#   (default: build stock check regress isolation contrib). `check` = check.sh (fmt, clippy, tests, qfuzz);
#   the suites are separate steps because check.sh --regress --isolation runs them in one go (~25 min).
# The source is rsynced into the named volume ferro-linux-work (/work/ferrogres), so target/, the stock
# build (build/) and every data dir live on the container's own filesystem; the Mac's target/ is untouched.
# bench = linux-bench.sh (pgbench vs stock; `FERRO_BENCH=tpch` for TPC-H); profile = linux-profile.sh (perf on ours, see its header).
# Env: FERRO_LINUX_CPUS (default 6), FERRO_LINUX_ARGS (extra docker run args), FERRO_LINUX_CMD (cmd and shell steps).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
# the rsync --delete below would wipe the volume's upstream/ copy from a worktree without the submodule
[ -n "$(ls -A "$root/upstream" 2>/dev/null)" ] || { echo "upstream/ is empty: run 'git submodule update --init upstream' first" >&2; exit 1; }
img=ferro-linux; vol=ferro-linux-work
docker build -q -t "$img" "$root/docker" > /dev/null
[ $# -gt 0 ] || set -- build stock check regress isolation contrib
run() {  # run SCRIPT: sync the source, then run SCRIPT as dev in a throwaway container
  # (--shm-size: SysV shm is per-container; --init reaps stray postmasters)
  # shellcheck disable=SC2086
  docker run --rm --init --name "ferro-linux-$$" --cpus "${FERRO_LINUX_CPUS:-6}" --shm-size 2g \
    -v "$vol:/work/ferrogres" -v "$root:/src:ro" ${FERRO_LINUX_ARGS:-} "$img" sh -c "
    set -eu
    # -rlpD --checksum, not -a: a file whose content changed gets a fresh mtime (no -t), so cargo
    # rebuilds it even when the synced tree is older than the last build (switching branch -> main).
    rsync -rlpD --checksum --delete --exclude /target --exclude /build --exclude /.git --exclude .git /src/ /work/ferrogres/
    [ -d .git ] || git init -q .
    $1"
}
for step in "$@"; do
  case "$step" in
    sync) run true ;;
    cmd) run "$FERRO_LINUX_CMD" ;;
    shell) FERRO_LINUX_ARGS="-it ${FERRO_LINUX_ARGS:-}" run "${FERRO_LINUX_CMD:-bash}" ;;
    build) run 'cargo build --release -p server --features test-libs' ;;
    stock) run 'scripts/build-upstream.sh' ;;
    check) run 'scripts/check.sh' ;;
    regress) run 'scripts/ferro-regress.sh --check' ;;
    isolation) run 'scripts/isolation.sh --check' ;;
    contrib) run 'scripts/contrib-regress.sh --check' ;;
    modules) run '[ -d build/pg/tmp_install ] || meson test -C build/pg --suite setup -q >/dev/null; scripts/modules-regress.sh --check' ;;
    ecpg) run 'ninja -C build/pg testprep >/dev/null; scripts/ecpg-regress.sh --check' ;;
    bench) run "scripts/linux-bench.sh ${FERRO_BENCH:-pgbench}" ;;
    profile) FERRO_LINUX_ARGS="--cap-add SYS_ADMIN --cap-add PERFMON --security-opt seccomp=unconfined -e FERRO_PROFILE=${FERRO_PROFILE:-select-only:32} -e FERRO_PROFILE_SECS=${FERRO_PROFILE_SECS:-20} -e FERRO_PROFILE_MODE=${FERRO_PROFILE_MODE:-cpu} -e FERRO_PROFILE_SERVER=${FERRO_PROFILE_SERVER:-ours} ${FERRO_LINUX_ARGS:-}" run 'scripts/linux-profile.sh' ;;
    *) echo "unknown step $step" >&2; exit 2 ;;
  esac
done
