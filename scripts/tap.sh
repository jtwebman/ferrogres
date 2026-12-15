#!/bin/sh
# Run upstream's TAP suites (src/test/recovery, authentication, subscription, src/bin/*/t,
# contrib/*/t, src/test/modules/*/t ...) against ferrogres, or stock with --stock.
# Usage: scripts/tap.sh [--check|--save|--stock]
#   --check: fail if the pass count is below tests/tap-passcount.txt (lists regressions).
#   --save:  write tests/tap-passcount.txt and tests/tap-passlist.txt (suite/file#N name).
#   --stock: run against stock Postgres (proves the runner); results are not checked/saved.
# How: the test list and per-test env come from the stock meson build's introspection
# (protocol tap, perl-driven), like contrib-regress.sh. PostgreSQL::Test::Cluster finds
# initdb/pg_ctl/postgres on PATH, so ferrogres mode copies the stock install into
# build/tap-install (copies, not symlinks: pg_ctl finds `postgres` next to its resolved
# path) and replaces `postgres` with a wrapper that execs ferrogres with
# `-c ferrogres.allow_classical_crypto=on`; everything (-V, --check, -C, --boot, --single) is answered by ferrogres; `initdb` is ours too.
# tests/overrides/<suite>/<dir>/ files replace upstream's <dir>/ files for that suite (a patched copy
# of the suite's source dir is used; ssl: v3 certs, see DEVIATIONS.md).
# Needs IPC::Run (found in ~/perl5/lib/perl5 if not installed system-wide) and the stock
# build's tmp_install (meson test -C build/pg --suite setup).
# Env: FERRO_TAP_ONLY (regex on "suite/file", e.g. 'recovery/00[12]|authentication'),
# FERRO_TAP_TIMEOUT (seconds per test file, default 300), PG_TEST_EXTRA (passed through).
# Output: build/tap/<stock|ferro-<checkout>>/{summary.tsv,passed.txt,<suite>/<file>/{tap,stderr}};
# summary.tsv: "suite/file<TAB>passed/total<TAB>status<TAB>first error".
set -u
root=$(cd "$(dirname "$0")/.." && pwd)
build=$(cd "$(git -C "$root" rev-parse --git-common-dir)/.." && pwd)/build
mode=; stock=
case "${1:-}" in --check|--save) mode=$1 ;; --stock) stock=1 ;; esac
tmpi="$build/pg/tmp_install$build/pg-install"
[ -x "$tmpi/bin/initdb" ] || { echo "tap: no $tmpi (run: meson test -C build/pg --suite setup)"; exit 1; }
if [ -n "$stock" ]; then inst=$tmpi; name=stock; else
  # per checkout: the wrapper points at this checkout's binary, and runs from
  # several worktrees at once must not share (or delete) each other's dirs
  name=ferro-$(basename "$root"); inst="$build/tap-install-$(basename "$root")"
  cargo build -q --release -p server --features test-libs -p initdb --manifest-path "$root/Cargo.toml" || exit 1
  rm -rf "$inst" && mkdir -p "$inst" && cp -R "$tmpi/." "$inst/"
  # extensions stock doesn't build (injection_points: overridden tests use it)
  cp -n "$root"/crates/contrib/share/extension/* "$inst/share/postgresql/extension/"
  rm "$inst/bin/postgres"
  # our initdb (finds the `postgres` wrapper below next to itself, the share dir in ../share/postgresql)
  cp "$root/target/release/initdb" "$inst/bin/initdb"
  # the server next to the wrapper: it finds its share dir (test modules' extensions) from its own path, like stock
  cp "$root/target/release/ferrogres" "$inst/bin/ferrogres"
  cat > "$inst/bin/postgres" <<W
#!/bin/sh
case "\${1:-}" in
-V|--version|-\?|--help|--check|--describe-config|--boot|--single) exec "$inst/bin/ferrogres" "\$@" ;;
esac
exec "$inst/bin/ferrogres" -c ferrogres.allow_classical_crypto=on "\$@"
W
  chmod +x "$inst/bin/postgres"
fi
out="$build/tap/$name"
rm -rf "$out" && mkdir -p "$out"
PERL5LIB="$HOME/perl5/lib/perl5${PERL5LIB:+:$PERL5LIB}"; export PERL5LIB
perl -MIPC::Run -e1 2>/dev/null || { echo "tap: perl module IPC::Run missing (cpanm -l ~/perl5 IPC::Run)"; exit 1; }

python3 -I - "$root" "$build/pg/meson-info/intro-tests.json" "$tmpi" "$inst" "$out" \
  "${FERRO_TAP_ONLY:-.}" "${FERRO_TAP_TIMEOUT:-300}" <<'PY' || exit 1
import json, os, re, signal, subprocess, sys, time
root, intro, tmpi, inst, out, only, tmo = sys.argv[1:7] + [int(sys.argv[7])]
only = re.compile(only)
tests = [t for t in json.load(open(intro)) if t["protocol"] == "tap"
         and "testwrap" in t["cmd"][1] and "--" in t["cmd"] and t["cmd"][t["cmd"].index("--") + 1].endswith("perl")]
# external services / not shipped: kerberos, ldap_password_func (C hook module), libpq-oauth (client side),
# selinux, ecpg (C preprocessor); ldap runs with PG_TEST_EXTRA=ldap (needs slapd)
skip = re.compile(r"^(kerberos|ldap_password_func|libpq-oauth|sepgsql|ecpg)/")
tests = [t for t in tests if not skip.match(t["name"]) and only.search(t["name"])]
pat = re.compile(r"(FATAL|ERROR|error:|died|Bail out|Can't locate|could not|unrecognized|syntax|not supported|timed out|Failed test)", re.I)

def run(t):
    c = t["cmd"]; a = lambda k: c[c.index(k) + 1]
    d = f"{out}/{t['name']}"; os.makedirs(d)
    env = {**os.environ, **{k: v.replace("tmp_install//", "tmp_install/").replace(tmpi, inst) for k, v in t["env"].items()},
           "TESTDATADIR": d + "/data", "TESTLOGDIR": d + "/log"}
    env["PATH"] += ":" + os.environ["PATH"]
    # stock's build has no injection points (these tests skip there); ours has, and these pass
    if inst != tmpi and t["name"] in ("test_slru/001_multixact",): env["enable_injection_points"] = "yes"
    if "PG_TEST_EXTRA" not in os.environ and a("--pg-test-extra"): env["PG_TEST_EXTRA"] = a("--pg-test-extra")
    status = "ok"
    srcdir = a("--srcdir")
    ov = f"{root}/tests/overrides/{t['name'].split('/')[0]}"
    if os.path.isdir(ov):  # patched copy of the suite's dir (tests/overrides/<suite>/<subdir>/ overlays <subdir>/)
        subprocess.run(["cp", "-R", srcdir, d + "/srcdir"], check=True)
        for sub in os.listdir(ov):
            if os.path.isdir(f"{ov}/{sub}"):
                for e in os.listdir(f"{ov}/{sub}"):
                    subprocess.run(["rm", "-rf", f"{d}/srcdir/{sub}/{e}"], check=True)
                    subprocess.run(["cp", "-R", f"{ov}/{sub}/{e}", f"{d}/srcdir/{sub}/{e}"], check=True)
        # the test script and -I paths name the copy (an overridden t/*.pl runs)
        orig, srcdir = srcdir, d + "/srcdir"
        c = [srcdir + x[len(orig):] if x == orig or x.startswith(orig + "/") else x for x in c]
    p = subprocess.Popen(c[c.index("--") + 1:], cwd=srcdir, env=env, stdout=open(d + "/tap", "w"),
                         stderr=open(d + "/stderr", "w"), start_new_session=True)
    try: rc = p.wait(tmo)
    except subprocess.TimeoutExpired:
        os.killpg(p.pid, signal.SIGKILL); p.wait(); status = "timeout"
    else:
        if rc: status = f"exit{rc}"
    # clusters left behind (timeout/crash): kill by the PID in their postmaster.pid
    for pf in subprocess.run(["find", d, "-name", "postmaster.pid"], capture_output=True, text=True).stdout.split():
        try: os.kill(int(open(pf).readline()), signal.SIGKILL)
        except Exception: pass
    tap = open(d + "/tap", errors="replace").read().splitlines()
    err = open(d + "/stderr", errors="replace").read().splitlines()
    pts = []
    for l in tap:
        m = re.match(r"(not ok|ok) +(\d+)(?: +- +(.*))?", l)
        if m: pts.append((m.group(1) == "ok" or "# TODO" in l, int(m.group(2)), m.group(3) or ""))
    plan = next((int(m.group(1)) for l in tap if (m := re.match(r"1\.\.(\d+)", l))), 0)
    passed = [f"{t['name']}#{n} {nm}" for ok, n, nm in pts if ok]
    total = max(plan, len(pts))
    if any(re.match(r"1\.\.0 +# +skip", l, re.I) for l in tap): status, total = "skipped", 0
    elif not plan: total += 1  # died before its plan: count the file as one failure
    elif status == "ok" and len(pts) < plan: status = "short"
    cand = [l for l in err + [x for x in tap if x.startswith("Bail out")] if not l.startswith(("# Running:", "# Initializing"))]
    first = next((l.strip()[:160] for l in cand if pat.search(l)), cand[-1].strip()[:160] if cand else "")
    return passed, total, status, first if status != "ok" or len(passed) < total else ""

res, allp = {}, []
for t in tests:
    passed, total, status, first = run(t)
    s = res.setdefault(t["name"].split("/")[0], [0, 0]); s[0] += len(passed); s[1] += total
    allp += passed
    print(f"{t['name']}\t{len(passed)}/{total}\t{status}\t{first}", file=open(out + "/summary.tsv", "a"))
    print(f"{t['name']} {len(passed)}/{total} {status}", flush=True)
open(out + "/passed.txt", "w").write("\n".join(sorted(allp)) + ("\n" if allp else ""))
for s, (p, n) in sorted(res.items()): print(f"tap: {s} {p}/{n}")
print(f"tap: {sum(p for p, _ in res.values())}/{sum(n for _, n in res.values())} passed (logs: {out}/<suite>/<file>/{{tap,stderr}}, summary.tsv)")
open(out + "/total.txt", "w").write(f"{sum(p for p, _ in res.values())}/{sum(n for _, n in res.values())}\n")
PY
[ -n "$stock" ] && exit 0
if [ "$mode" = --check ]; then
  passed=$(wc -l < "$out/passed.txt" | tr -d ' ')
  want=$(cut -d/ -f1 "$root/tests/tap-passcount.txt" 2>/dev/null || echo 0)
  [ -f "$root/tests/tap-passlist.txt" ] && LC_ALL=C sort "$root/tests/tap-passlist.txt" | LC_ALL=C comm -23 - "$out/passed.txt" | sed 's/^/tap: no longer passes: /'
  [ "$passed" -ge "$want" ] || { echo "tap: pass count dropped: $passed < $want"; exit 1; }
elif [ "$mode" = --save ]; then
  mkdir -p "$root/tests" && cp "$out/total.txt" "$root/tests/tap-passcount.txt"
  cp "$out/passed.txt" "$root/tests/tap-passlist.txt"
fi
