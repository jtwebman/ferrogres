# Ferrogres — agent guide

Read `plan.md` (goals, decisions) and `BACKLOG.md` (tasks) first. `BACKLOG.md` is the
source of truth for what is done, in progress, and next. If you get shut down, the next
agent picks up from it, so keep it current. Finished tasks are moved to
`docs/backlog-done.md` (grep it by task ID for an old task's notes); the lead archives them
in batches.

## Working on a task

1. Pick the top `todo` task in `BACKLOG.md` whose `deps` are all `done` and whose `owns`
   paths don't overlap a task that is `doing`.
2. Claim it on `main`: set `status: doing (<agent/branch name>)` and commit
   `Backlog: claim <ID>`. (When a lead agent is coordinating, it claims for you.)
3. Work on a branch / worktree named after the task ID (e.g. `p1-wire`). A fresh worktree has an empty `upstream/`
   (submodule): run `git submodule update --init upstream` there, never symlink it (breaks worktree removal). Only touch the
   paths your task `owns`, plus `Cargo.lock`. Need a change elsewhere? Add a backlog
   task, or keep it tiny and say why in the commit.
4. Done = the task's `done when` holds and `scripts/check.sh` passes. Merge to `main`
   (rebase first), push to origin, set `status: done`,
   add a one-line note on what landed and anything the next task must know.
5. Found new work? Append tasks to the backlog (next free ID in that phase; an agent on a branch while a lead
   coordinates names it `P5-NEW-<branch>` instead, and the lead gives it the next free ID at merge: parallel agents
   picked the same ID twice on 2026-12-19). Split big
   tasks instead of half-finishing them. Blocked on a human decision? Put it under
   `## Questions` in `BACKLOG.md` and move on to something else.

At most two agents work at once. An agent working a task must not start sub-agents of its own.

## Code rules

- Upstream C (`upstream/`) is a reference to read, not to translate line by line.
  Cite the file you matched (e.g. `// matches src/backend/utils/adt/int.c int4in`).
- Workspace: one crate per area under `crates/`, picked up by the `crates/*` glob.
  Crate names are short and plain (`wire`, `parser`, `storage`), no `ferrogres-` prefix.
  Every crate's Cargo.toml has `[lints] workspace = true`.
- Errors: use the `errors` crate. Message strings are the **exact upstream msgid**
  (printf style, `%s`), so upstream `.po` translations apply:
  `error!(sqlstate::SYNTAX_ERROR, "syntax error at or near \"%s\"", tok).position(p)`.
  Never `format!` a user-facing message.
- No global mutable state. Per-connection state lives in a session struct, shared state
  behind `Arc`. Connections are threads (blocking I/O, no async runtime). This is what
  makes threads, the embedded library, and WASM possible later.
- File I/O for relations goes through the storage crate's smgr module only (WASM swaps it).
- New stock test? Register its fn next to a related test in `crates/server/tests/stock.rs`, not at the
  end of the file (every task appending there makes every merge conflict).
- `unsafe` is allowed, but a crate containing it must have a fuzz target under
  `fuzz/fuzz_targets/<crate>_*.rs`; `scripts/check.sh` checks this. Only exception: a
  tiny file of plain OS calls with no input data, marked `// unsafe-ffi-only: <reason>`
  (e.g. `crates/server/src/signals.rs`). Prefer that over adding a crate like `libc`.
- Few dependencies. Ask (via `## Questions`) before adding a big one.
- Output must match upstream byte for byte unless listed in `DEVIATIONS.md` with a
  patched expected file under `tests/overrides/`.

## Commands

- `scripts/build-upstream.sh` — build stock Postgres into `build/pg-install` of the main checkout (shared by worktrees; reference
  server, `initdb`, `psql`, `pg_regress`). Bins: `build/pg-install/bin`.
- `scripts/check.sh` — fmt, clippy, tests, unsafe-needs-fuzz (~4 min); `--regress` adds the
  pg_regress pass-count check (~15 min). Only the lead runs it, about every 10 merges
  (parallel full runs melt the CPU). Agents run clippy on their crates, their crates' tests
  and their own stock test instead; nobody else runs the suites (`ferro-regress.sh`,
  `ferro-direct.sh`).
  There is no GitHub CI on purpose (CPU credits); checks run locally.
- `scripts/stock-server.sh start [port]` — stock reference server (default port 54320,
  socket dir `build/sock`, user `postgres`, trust auth).
- `scripts/regress.sh [--check|--save] [port]` — upstream regression suite against a
  running server; prints `passed/total`. Stock passes 243/243.
- `scripts/ferro-direct.sh [--save]` — secondary metric: each regression file run directly
  through psql against ferrogres vs upstream's expected output (full matches + leading lines).
- `scripts/tap.sh [--check|--save|--stock]` — upstream TAP suites (recovery, authentication, subscription, bin/*, contrib, modules) via PostgreSQL::Test::Cluster; `FERRO_TAP_ONLY=regex` filters files; needs IPC::Run (~/perl5); count in `tests/tap-passcount.txt`.
- Linux container (`scripts/linux-check.sh`, `linux-bench.sh`): one shared Docker volume (`ferro-linux-work`), so only one
  agent uses it at a time; the lead's brief says which agent may (2026-12-19: two agents' syncs and stock servers collided
  and both lost their numbers). Others measure on macOS; the lead re-baselines Linux after a batch.
- Other agents run servers and regress suites at the same time: stop only PIDs you started,
  never `pkill`/`killall` by pattern. Agents keep scratch files in their own worktree
  (e.g. `build/scratch/`), not the session scratchpad, which all agents share.

## After a shutdown or rate limit

Tasks marked `doing` may have unmerged work in `.claude/worktrees/agent-*` (branch
`worktree-agent-*` or a task-named branch). Check `git -C <worktree> status` and
`git log main..<branch>` before restarting a task from scratch; resume from that branch.

## Running the project as lead (keeps token use down)

The lead session coordinates; agents do the tasks in git worktrees.

- **Picking tasks:** by regression impact, not phase label. After a regress run, group the
  failing files by their main error in `regression.diffs`, map the groups to backlog tasks,
  and brief the ones that fix the most files. Correctness bugs (data loss, crash safety) go first.

- Up to 2 agents at once, each in its own worktree (`isolation: worktree`). Agents never
  start sub-agents.
- **Model per task:** Sonnet for well-specified work (type ports, built-in functions,
  wiring tasks with a recipe in the backlog, test/infra fixes). Opus for design-heavy work
  (planner/cost model, PL/pgSQL, WAL/recovery, buffer manager, locking, btree).
- **Task size:** give each agent about an hour of work: the lead slices big backlog tasks
  into hour-sized pieces when writing the brief (no time-box instruction to the agent).
- **Agent briefs:** read upstream C in targeted ranges (grep first, then `sed -n`), not
  whole files; at the end run only clippy on the changed crates, their tests and the
  task's own stock test (or a few related ones by name), in the **foreground**; never the whole stock binary; the lead's batch run uses `-- --test-threads=4`
  (macOS allows 32 SysV shm segments machine-wide; two default-parallel runs exhaust it) — never `check.sh` or the suites, never
  background runs with sleep/Monitor polling loops (they wake the agent and the lead every
  few seconds); commit after each working piece; reply with a short summary (branch, what
  landed, metrics, gaps).
- Before committing a merge, read `git diff --cached --stat` for files that should not be there (build output, data dirs; 198 MB of `fuzz/target` once went in). Commit a merge only after its checks pass; never chain `git commit` after the checks with `;`
  (a conflicted merge once got committed with markers that way). Never chain `git rebase`/`git merge` through a pipe
  (`| tail`) with `&&`: the pipe hides the failure and the next command runs anyway.
- After each merge: `cargo fmt --check && cargo clippy -q --all-targets -- -D warnings`
  (merges without conflicts still break the build) plus the merged task's own stock test;
  update `BACKLOG.md` (status, Done-log line); push. Then clean up the merged task: stop processes it started
  (`ps -axo pid,command | grep -F <worktree-name>`, kill those PIDs only), `git worktree remove --force <path>`,
  `git branch -d <branch>`, and `rm -rf build/tap-install-<worktree-name> build/tap/ferro-<worktree-name>`. No whole-stock-binary
  run per task or merge, not even for planner/executor tasks (owner 2026-12-19: 20-30 min of tests after a 5-line change
  is too slow); the ~10-merge batch check catches breakage, the lead fixes it then and carries on. One full test run on
  the machine at a time.
- About every 10 merges: `scripts/check.sh --regress` in the background (wait for its single
  completion notice, no polling), then `scripts/ferro-regress.sh --save` if the count rose.
- Restart the lead session when its context gets long: everything it needs is in
  `BACKLOG.md` and this file.
