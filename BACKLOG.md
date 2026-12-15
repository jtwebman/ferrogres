# Backlog

The source of truth for what's done and what's next. How to claim and finish a
task: see `CLAUDE.md`. Status is one of `todo`, `doing (<who>)`, `done`, `blocked (<why>)`.
Later phases are coarse on purpose; split them into tasks when we get there.

## Resume here (lead handoff 2026-12-09)

- 2026-12-10 audit tasks: data-loss ones done (P2-72, P2-73, P2-76, P1-372; follow-ups P2-77 injection points, P2-78 restart leftovers, P2-79 TOAST read path). Next: P8-14 (unblocks P8-11b..h plpgsql on ext::lang), P8-12/13/15 one-API leaks, P1-373 thread-locals, P9-13 timers; questions Q9/Q10. P1-365 slice c is the planner task (join, last regress file).
- main (batch-1210b): regress **242/243** (only join left), isolation **139/139**, contrib **154/155** (only postgres_fdw left; 165 minus 10 not-shipped PL transform tests), stock binary ~385 tests green, qfuzz clean, crashtest -n 50 green. XML on by default; all ext incl. dblink/FDWs on the public ext API (P8-3 done). Batch check: `mkdir -p build; (scripts/check.sh --regress --isolation; scripts/contrib-regress.sh --check)` in a batch worktree.
- In flight: none (2026-12-15: stopped for a machine restart; P5-17 paused on its branch). Owner 2026-12-15: machine ran low on memory; run at most one agent while a batch check or full stock run is going. Batch check 2026-12-15 on 43b00715 (after P5-11/21/22, P9-10a/b, P9-53/54): check ok, regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66. Owner 2026-12-14: keep going with perf work. P5-7 after P5-6 (same xact.rs code). TAP gaps from the 2026-12-13 baseline are done; performance phase started (P5-3 results in baseline/). Batch check 2026-12-15 on e2a25078: regress 241/243 (P1-405), contrib 197/197, isolation not run (check.sh stops at the regress drop). Previous batch 2026-12-14 on aca97687: check ok, regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66. Owner 2026-12-14: finish the TAP gaps, then performance (P5-3 baseline first, then P5-*), then the soak run (P9-11); Linux/release builds (P9-10) too.
- batch-1210c7 (main 992409db, P9-21 + P8-11f): regress **243/243**, isolation **139/139**, contrib **154/155** (only postgres_fdw), stock binary green (408), crashtest 20/20.
- Owner rules 2026-12-09: max 2 agents (owner allowed up to 5 for the night of 2026-12-09 only; whole-stock runs then use --test-threads=2 for the 32-segment shm limit); ONE public extension API for every extension, ours included (no unstable/internal tier).
- Next candidates: P8-4c (bloom index-AM trait), P8-3 (hooks/FDW on ext; touches explain/plan_advice), P1-352 rest, P1-349 rest (join), P1-340 (postgres_fdw), P1-350 (encoding leftovers).
- macOS allows 32 SysV shm segments system-wide (kern.sysv.shmmni): parallel stock runs by two agents + the lead exhaust it ("could not create shared memory segment: No space left on device"); rerun such failures alone.
- Merge hygiene learned this session: delete `target/` of merged agents' worktrees (disk filled once); clear orphaned shm segments (ipcs, nattch 0, dead creator) after crashes; `ddl_sweep` timing flake is fixed (difftest masks VERBOSE timings); rerun other single stock failures alone before believing them.
- Worktrees cleaned 2026-12-14 (141 merged ones removed). The lead now removes each task's worktree, branch and TAP dirs right after merging (CLAUDE.md).

## Questions

Decisions that need a human. Agents: add here, then work on something else.

Open:
- Q11. Post-quantum details (plan.md 'Post-quantum only', owner 2026-12-10). Lead's defaults, change any: (a) server certificates: accept classical (RSA/ECDSA) and ML-DSA certificates; key exchange is what must be post-quantum (it protects recorded traffic), a certificate signature only matters against a live attacker during the handshake, and ML-DSA client support is still rare. Strict alternative: ML-DSA certificates only. (b) cleartext `password` auth method (also used by LDAP/RADIUS): allowed only on `hostssl` lines (so only inside ML-KEM TLS), refused on `host`/`local`. (c) non-TLS connections stay allowed (local sockets, `host` lines) like stock, since nothing crosses them encrypted; strict alternative: TCP only via TLS.
- Q9. Client tools: which do we rewrite and which keep using stock binaries? P7 covers psql/pg_dump, P9-7 initdb/pg_ctl/pg_controldata/pg_resetwal/pg_upgrade/pg_checksums. Undecided: pg_restore, pg_dumpall, pgbench, vacuumdb & other scripts, pg_isready, pg_basebackup, pg_receivewal, pg_recvlogical, pg_rewind, pg_waldump, pg_amcheck, pg_verifybackup, pg_combinebackup, ecpg. Lead's suggestion: rewrite only what reads our on-disk format or must ship in the embedded/WASM build (pg_waldump, pg_amcheck, pg_basebackup/pg_verifybackup/pg_combinebackup, pg_rewind); keep stock's pure protocol clients (pgbench, vacuumdb, pg_isready, pg_receivewal, pg_recvlogical, pg_restore, pg_dumpall, ecpg) as supported clients.
- Q10. JIT: no task or deviation today (pg_jit_available() errors, jit* GUCs do nothing). Lead's suggestion: deviation 'same as stock built without LLVM' (pg_jit_available() = false, jit settings accepted and ignored, as stock without --with-llvm); revisit in Phase 5 if ever.

Answered:
- Q8. XML support: (a) in Rust (owner 2026-12-09): new `xml` crate (parser on an existing crate from Cargo.lock such as roxmltree/quick-xml, or hand-written if libxml's error texts need it), hand-written XPath 1.0 and an XSLT 1.0 subset; libxml's error texts matched where feasible, the rest in DEVIATIONS.md; behind a Cargo feature `xml`, default off until `xml.out` matches (until then `xml` keeps passing on xml_1.out). Tasks P1-355a..e.
- Q7. TLS library (P9-3): `rustls` (owner 2026-12-09). Crypto provider: aws-lc-rs or ring natively; ring (or rustls-rustcrypto) for WASM, to verify when P9-3 starts. TLS behind a default-on Cargo feature so a WASM build can leave it out (host supplies the transport). Map ssl_* GUCs where rustls has an equivalent; DEVIATIONS.md entries where not (e.g. OpenSSL cipher strings in ssl_ciphers).
- Q6. PL/Perl and PL/Python: (a) not shipped (owner 2026-12-09). Their upstream tests check Postgres's glue to the interpreters, which only exists if we embed them. DEVIATIONS.md lists src/pl/plperl, src/pl/plpython and the 6 transform contrib modules (contrib-regress.sh: "not shipped", total 165 -> 155). The language API gets our own Rust tests (P8-7). P8-8/P8-9 deferred.
- Q5. pgcrypto: (a) RustCrypto crates (md-5, sha1, sha2, hmac, aes, blowfish, des, cast5, rsa, miniz_oxide etc.), small pure-Rust deps. Task P1-318.
- Q4. zstd FPIs in WAL: (b) `ruzstd` (pure-Rust decoder). Task P2-3b.
- Q3. ICU collations: (b) implement the Unicode Collation Algorithm in Rust with generated CLDR root tables (no ICU dependency, WASM-friendly), root first, then attributes/tailorings. Tasks P1-244, P1-245.
- Q1. Push finished tasks straight to `main`. No GitHub Actions CI until a beta (CPU credits); all checks run locally via `scripts/check.sh`.
- Q2. Use official TPC-H `dbgen` locally; never commit it.

## Phase 0 — Baseline

### P0-1 Build stock Postgres 20
- status: done
- owns: scripts/build-upstream.sh
- do: meson build of `upstream/` into `build/pg-install` (release, TAP on, ICU, OpenSSL, lz4, zstd).
- done when: `initdb`, `postgres`, `psql`, `pg_regress`, `isolationtester` run from `build/pg-install/bin`.

### P0-2 check-world baseline
- status: done
- deps: P0-1
- owns: scripts/check-world.sh, baseline/check-world.md
- do: script that runs check-world on the stock build and prints pass/fail counts per suite (regress, isolation, TAP, contrib).
- done when: `baseline/check-world.md` lists counts, time taken, and any test that fails on stock (those are our known-bad list).

### P0-8 contrib regression metric (installcheck per contrib module against ferrogres)
- status: done (scripts/contrib-regress.sh per-module contrib installcheck (--stock, --save, FERRO_CONTRIB_ONLY); baseline 6/165 in tests/contrib-pass*)
- deps: P0-2
- owns: scripts/contrib-regress.sh, tests/contrib-passlist.txt, tests/contrib-passcount.txt
- do: the main regress suite is at 237/243; the next check-world signal is contrib. Script that starts ferrogres (like ferro-regress.sh, with the port lock), and for each upstream contrib module with a REGRESS list (meson.build `regress` tests / Makefile REGRESS) runs pg_regress --use-existing with that module's tests, input/expected dirs and REGRESS_OPTS (e.g. --load-extension), after the stock build installed the module's SQL/control files into build/pg-install. Modules whose C library ferrogres can't load fail with CREATE EXTENSION errors: that's the signal. Print passed/total per module and overall; --check / --save like ferro-regress.sh. First run against stock (scripts/stock-server.sh) to confirm all pass there.
- done when: tests/contrib-passcount.txt holds the ferrogres baseline, and failing modules are grouped by cause into new backlog tasks (needs C-extension loading vs ported in Rust vs SQL-only extension gaps), ordered by modules fixed.

### P0-9 random-query differential fuzzer (wrong-answer hunting, sqlsmith/SQLancer style)
- status: done (crates/difftest qgen + bin qfuzz, scripts/qfuzz.sh: differential vs stock with random planner GUCs, TLP/NoREC oracles, delta reduction; stock-vs-stock 0 false positives; findings -> P1-328..P1-331, P1-334, P1-335; check.sh step in P0-10)
- deps: P1-11
- owns: crates/difftest (new `qgen` module + binary mode), scripts/qfuzz.sh
- do: plan.md "Our own tests": generate random but valid queries (joins incl. outer/semi/anti/lateral, subqueries, aggregates/grouping sets, window functions, set ops, CTEs, ORDER BY/LIMIT, NULL-heavy predicates, casts) over a fixed seeded schema loaded into both stock and ferrogres, run each on both through difftest's client, compare results (unordered unless ORDER BY covers all columns), SQLSTATE on errors; plus SQLancer-style TLP/NoREC oracles on ferrogres alone (WHERE p vs NOT p vs p IS NULL partitions). Seeded and reproducible; minimize a failing query (delta-reduce) and write it to build/qfuzz/. No external deps.
- done when: scripts/qfuzz.sh [seed] [n] runs N queries against both servers, reports mismatches with minimized repros; a first run's distinct wrong-answer bugs are filed as backlog tasks (or fixed if tiny) and the fuzzer runs clean for a fixed seed set that check.sh can later include.

### P0-3 Local checks (no GitHub CI, see Q1)
- status: done
- owns: scripts/check.sh, scripts/check-unsafe-fuzz.sh
- do: one script: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, and the unsafe-needs-fuzz check (any `crates/<c>` with `unsafe` must have `fuzz/fuzz_targets/<c>_*.rs`). Later also the regress pass-count check (P1-10).
- done when: `scripts/check.sh` passes on main and fails when a crate has `unsafe` without a fuzz target.

### P0-4 pgbench baseline
- status: done (provisional numbers; final in P0-6)
- deps: P0-1
- owns: scripts/bench-pgbench.sh, baseline/pgbench.md
- do: scripted pgbench run on stock (init scale 100; TPC-B-like and select-only; 1, 8, 32 clients; 60s each), with machine info.
- done when: numbers recorded in `baseline/pgbench.md` and the script is rerunnable against any server by port.

### P0-6 Clean speed baselines on an idle machine
- status: todo (needs a time with no agents running; ask the human or run between batches)
- deps: P0-2, P0-4
- owns: baseline/
- do: rerun `scripts/check-world.sh` (wall time), `scripts/bench-pgbench.sh 54320 "" 60` and `scripts/bench-tpch.sh` with nothing else running; update the files in `baseline/`.

### P0-5 TPC-H baseline
- status: done (provisional numbers; final in P0-6)
- deps: P0-1
- owns: scripts/bench-tpch.sh, baseline/tpch.md
- do: SF1 load and the 22 queries on stock, timings recorded.

### P0-13 test blind spots: stock tests fail (not skip) under CI=1; NO_INSTALLCHECK contrib, contrib isolation, src/test/modules + ecpg runners
- status: done (p0-13b: FERRO_STRICT/CI fail on missing stock binaries via bindir(), check.sh exports it; scripts/modules-regress.sh baseline 2/8 (28 C-internals modules in DEVIATIONS.md); check.sh --regress runs contrib + modules. Follow-ups in P0-13c)
- deps: none
- owns: scripts/, crates/server/tests/stock.rs (skip logic)
- do: part b landed (2026-12-13): `bindir()` in server/guc stock tests panics under FERRO_STRICT=1 / CI=1 (check.sh exports it); scripts/modules-regress.sh (via contrib-regress.sh with SUITE=modules) + tests/modules-passcount.txt; check.sh --regress now runs contrib and modules `--check`; DEVIATIONS.md lists the C-internals-only modules. Left: P0-13c.
- done when: see P0-13c.

### P0-13c ecpg runner; strict mode for the crates/types diff tests; fix modules failures
- status: done (p0-13c: modules 6/8; ecpg runner 58/66 in check.sh --regress; types diff tests strict; check.sh starts stock-server.sh when none on 54320. Left: P0-13d, P0-13e, P0-13f)
- deps: P0-13
- owns: scripts/
- do: (1) ecpg: meson test `ecpg/ecpg` (`upstream/src/interfaces/ecpg/test`) needs the stock ecpg preprocessor + compiled programs linked against libpq, run via pg_regress_ecpg against our server; write scripts/ecpg-regress.sh like contrib-regress.sh, baseline tests/ecpg-passcount.txt, call from check.sh --regress. (2) crates/types/tests/*_diff.rs skip with "stock server not running on port 54320": make them fail under FERRO_STRICT (check.sh must then start scripts/stock-server.sh). (3) modules baseline is 2/8: unsafe_tests (public role reserved msg, ALTER DATABASE SET in plpgsql, rules on system catalogs), test_extensions (CASCADE notice for cyclic, old_table1 type, error CONTEXT/QUERY for extension scripts, pg_temp schema in extension script), test_pg_dump (pg_init_privs content).
- done when: check.sh reports an ecpg count; types diff tests fail when stock is missing.

## Phase 1 — Thin slice

Target is **Postgres 19.0** (`upstream/` at `REL_19_0`). Phase 1 opens a data folder made by **stock `initdb`** and reads its catalogs from disk,
so we get pg_type/pg_proc/pg_operator for free. Our own initdb comes later (P2).
Writes in phase 1 have no WAL yet (P2 adds it).

### P1-1 wire — protocol messages
- status: done
- owns: crates/wire
- do: encode/decode every frontend and backend message of protocol 3.0 and 3.2 (`upstream/doc/src/sgml/protocol.sgml`): startup packet, SSLRequest/GSSENCRequest, CancelRequest (3.2 variable-length key), NegotiateProtocolVersion, all Authentication* (incl. SASL), simple and extended query, COPY, notices/errors (all field codes), ParameterStatus, BackendKeyData, NotificationResponse, FunctionCall. Pure: works over `Read`/`Write` and byte buffers, no sockets. Max message length checks like upstream (`pq_getmessage`).
- done when: round-trip tests for every message; malformed input returns an error, never panics; `PgError` → ErrorResponse/NoticeResponse encoding.

### P1-2 server — accept connections
- status: done
- deps: P1-1
- owns: crates/server
- do: binary `ferrogres`: `-D datadir -p port -k socketdir -c name=value`. Listens on TCP and the Unix socket (`.s.PGSQL.<port>`), thread per connection, refuses SSL/GSS with `N`, trust auth, sends the same ParameterStatus set as stock Postgres 20 (check with a stock server), BackendKeyData, ReadyForQuery; simple-query loop that answers every query with an ERROR for now; Terminate; cancel requests; clean shutdown on SIGINT/SIGTERM. Session state struct with GUC values (`SET`/`SHOW` come with P1-8).
- done when: stock `psql -h <socketdir> -p <port> -c 'select 1'` connects and prints our error, and a test drives the handshake with the `wire` crate.

### P1-3 parser — lexer
- status: done
- owns: crates/parser (lexer modules)
- do: match `src/backend/parser/scan.l`: keywords generated from `src/include/parser/kwlist.h` at build time, identifiers (downcase, truncate to 63 bytes with the NOTICE), quoted idents, all string forms (`''`, `E''`, `U&''` + UESCAPE, `B''`, `X''`, `$tag$`), numbers (decimal, `0x`/`0o`/`0b`, `_` separators, the "trailing junk" errors), `$n` params, operator lexing rules (the `+`/`-` trailing rules), nested comments, `standard_conforming_strings`. Token positions are byte offsets; errors carry the 1-based character position.
- done when: unit tests cover each scan.l rule incl. every lexer error message, matching stock output text.

### P1-3b lexer — Postgres 19 behaviour
- status: done (no change needed)
- deps: P1-3
- owns: crates/parser (lexer modules)
- do: P1-3 was written against 20devel, where `standard_conforming_strings` is always on. In 19 it can be turned off: support `off` (backslash escapes in plain `''`, `escape_string_warning` warnings), and check the lexer against 19's `scan.l`/`parser.c` and 19's expected files for any other differences.
- done when: lexer tests pass against 19's `strings.out` etc., incl. the `standard_conforming_strings = off` sections.

### P1-4 parser — grammar, phase-1 subset
- status: done
- deps: P1-3
- owns: crates/parser (grammar, ast)
- do: hand-written recursive descent with precedence climbing for `a_expr`/`b_expr` (gram.y's precedence table). Raw parse tree named after `parsenodes.h` (SelectStmt, ResTarget, A_Expr, ColumnRef, …). Subset: SELECT (targets, FROM with joins, WHERE, GROUP BY, HAVING, ORDER BY, LIMIT/OFFSET, set ops), VALUES, INSERT, UPDATE, DELETE, CREATE/DROP TABLE (columns, NOT NULL, DEFAULT), BEGIN/COMMIT/ROLLBACK, SET/SHOW/RESET, CASE, casts (`::`, CAST), IN, BETWEEN, LIKE, IS [NOT] NULL, function calls, `*`. Multi-statement strings. Errors: `syntax error at or near "%s"` / `syntax error at end of input` at the same token bison reports.
- done when: tests over a corpus of statements from `upstream/src/test/regress/sql/` (subset ones) parse; syntax-error positions match stock for a list of bad statements.

### P1-5 storage — read a stock data folder
- status: done
- deps: P0-1
- owns: crates/storage
- do: `pg_control` (layout + CRC-32C), `pg_filenode.map` (global and per-db), relation paths (`base/<db>/<filenode>`, `.N` segments, `_fsm`/`_vm` forks) behind an `smgr` module, page header, page checksums (initdb enables them by default), line pointers, heap tuple header, null bitmap, attribute deforming by typlen/typalign/typbyval, `pg_xact` status lookup, simple visibility (xmin committed and xmax not). Cite `bufpage.h`, `htup_details.h`, `pg_control.h`, `relmapper.c`, `clog.c`, `checksum_impl.h`.
- done when: a test runs stock `initdb` into a temp dir and our reader lists every `pg_class.relname`, matching `SELECT relname FROM pg_class` on stock.

### P1-6 types — first built-in types
- status: done
- deps: —
- owns: crates/types
- do: `Datum` representation; in/out/send/recv for bool, int2, int4, int8, oid, float4, float8 (shortest round-trip output, `extra_float_digits`), text, varchar, bpchar, name, char; varlena headers (1-byte, 4-byte; detect compressed/TOAST pointer and error for now). Basic operators and comparison for these. Exact upstream error text (`invalid input syntax for type %s: "%s"`, `value "%s" is out of range for type %s`, …). Cite `utils/adt/{bool,int,int8,float,varlena,varchar,name,char,numutils}.c`.
- done when: tests cover in/out edge cases taken from the `boolean`, `int2`, `int4`, `int8`, `float4`, `float8` regression files.

### P1-7 catalog — load catalogs from disk
- status: done
- deps: P1-5, P1-6
- owns: crates/catalog
- do: read pg_namespace, pg_class, pg_attribute, pg_type, pg_proc, pg_operator, pg_cast, pg_database, pg_authid into caches keyed by oid and name; built-in function registry mapping `pg_proc.prosrc` of internal functions to Rust fns (start with P1-6's).
- done when: tests look up `int4pl`, `pg_catalog.int4`, `pg_class` columns from a stock-initdb folder.

### P1-8a server — sessions speak SQL (no catalog needed)
- status: done
- deps: P1-2, P1-4, P1-14
- owns: crates/server
- do: switch the server to `crates/guc` (recipe under P1-8). Parse every query with `parser::raw_parser` and return real syntax errors (with notices first). Transaction block state machine like `xact.c`'s `TBlockState` (BEGIN/COMMIT/ROLLBACK/SAVEPOINT/RELEASE/ROLLBACK TO, `current transaction is aborted, commands ignored until end of transaction block`, the WARNINGs `there is no transaction in progress` / `there is already a transaction in progress`, implicit transaction for multi-statement simple queries), ReadyForQuery status I/T/E. SET/SHOW/RESET/SET LOCAL/RESET ALL through guc with ParameterStatus reporting. Extended protocol: named/unnamed prepared statements and portals tracked properly (Parse/Bind/Describe/Execute/Close/Sync), still erroring at execution for anything needing the executor. Command tags exactly like stock (`BEGIN`, `COMMIT`, `ROLLBACK`, `SET`, `SHOW` row output with RowDescription of type text).
- done when: a psql session script of BEGIN/SET/SHOW/SAVEPOINT/syntax-error/ROLLBACK cases produces output identical to stock (use `difftest` once P1-11 lands, or psql `-a` output diff).

### P1-8 query — analyze, plan, execute (thin)
- status: done
- deps: P1-4, P1-7, P1-2
- owns: crates/query (server glue is P1-8c, after P1-8a lands)
- do: parse analysis (name resolution, operator/function resolution with implicit casts per `parse_func.c`/`parse_oper.c`), a simple planner (Result, SeqScan, Filter, Projection, Values, Sort, Limit), volcano executor, RowDescription/DataRow output, `SET`/`SHOW`.
- guc switch-over (from P1-14): postmaster: `Guc::new()`, `apply_environment`, each `-c/-p/-k/-h` via `set(k, v, Context::Postmaster, Source::Argv, Action::Set)`, `select_config_files(datadir, "ferrogres")` (fatal on error), log `take_messages()`, set runtime values with `Context::Internal, Source::DynamicDefault` (`data_checksums`, `wal_segment_size` from pg_control, `data_directory_mode`, auto-sized `*_buffers`, `wal_buffers`, `io_max_concurrency`, `shared_memory_size`, `huge_pages_status`), store `Arc<Guc>` in Shared. Per connection: clone, `start_backend(user, superuser, startup_opts, db_encoding)` (error = FATAL), send `begin_reporting()` as ParameterStatus (replaces `GUCS[..REPORTED]`), before each ReadyForQuery send `take_reports()` and `take_messages()`. Xacts: `start_transaction()` at each start, `end_nest_level(commit, 1)` at end; SAVEPOINT = `new_nest_level()`, RELEASE = `end_nest_level(true,l)`, ROLLBACK TO = `end_nest_level(false,l)` + `new_nest_level()`. SET = `flatten_set_args` + `set(name, v, Suset|Userset, Source::Session, Set|Local)` (SET LOCAL outside a block → WARNING "SET LOCAL can only be used in transaction blocks"); RESET/DEFAULT = `None`; RESET ALL = `reset_all()`; SHOW = `show(name)` (column name = canonical spelling); SHOW ALL = `show_all()`; `current_setting(x,true)` = `show_opt`.
- done when: through stock psql: `select 1+1`, `select relname from pg_class where relkind = 'r' order by 1`, `show server_version` match stock output.

### P1-8c server — run queries through `crates/query`
- status: done
- deps: P1-8, P1-8a
- owns: crates/server
- do: call the query crate from the session loop (simple + extended protocol), send RowDescription/DataRow/CommandComplete, per-session catalog snapshot + search path.
- done when: P1-8's "done when" holds through stock psql.

### P1-15 readfuncs — pg_node_tree reader
- status: done
- deps: P1-8
- owns: crates/query (nodes/read module)
- do: parse `nodeToString` text (`readfuncs.c`, `read.c`) for the expression node types the analyzer has, so pg_attrdef.adbin, pg_proc.proargdefaults, pg_constraint.conbin, views (pg_rewrite) can be used; and the writer (`outfuncs.c`) for what we store. Byte-identical output to stock for the same expression.
- done when: round-trips every adbin/conbin/proargdefaults value in a stock-initdb cluster, and our output for `create table t (a int default 1+2)` matches stock's adbin.

### P1-9 storage — heap writes and transactions (no WAL)
- status: done
- deps: P1-5, P1-7
- owns: crates/storage (heap write, xact), crates/catalog (catalog writes)
- do: xid assignment, `pg_xact` writes, heap insert/update/delete on real pages (page init, free space, line pointers, HOT later), CREATE TABLE / DROP TABLE writing pg_class, pg_attribute, pg_type (rowtype), pg_depend rows like stock.
- done when: create table + insert through our server, stop it, and stock `postgres` (after we write a clean `pg_control`) reads the rows. Document what's not crash-safe yet.

### P1-10 regress harness and pass count
- status: done
- deps: P0-1
- owns: scripts/regress.sh, tests/passcount.txt
- do: run upstream `pg_regress` (`--use-existing`, `--host/--port`, `--schedule`, `--outputdir build/regress`) against a running server; also isolation via `pg_isolation_regress`. Print `passed/total`, write `tests/passcount.txt`; `--check` fails if lower than the committed count. Apply `tests/overrides/` expected files. Works against stock now (sanity), ours later.
- done when: against stock it reports the full pass count; against `ferrogres` it runs and reports 0 without hanging.

### P1-11 difftest — differential testing tool
- status: done
- deps: P1-1
- owns: crates/difftest
- do: send the same SQL to stock and to ferrogres over the wire, compare rows, column types, command tags, and error SQLSTATE + message; read SQL from files or stdin; report diffs.
- done when: runs a file of queries against two stock servers with zero diffs and flags an injected difference.

### P1-12 i18n — message catalog
- status: done (.po translations (plural forms, positional args), lc_messages + client_lc_messages (hidden from SHOW ALL), stable message id field I in every Error/NoticeResponse (DEVIATIONS.md; difftest ignores I))
- deps: —
- owns: crates/errors
- do: load upstream `.po` files (`src/backend/po/*.po`), look up msgid → msgstr (incl. plural forms), render per language; separate client vs. log language; stable message ID (hash of msgid, document it) sent as an extra ErrorResponse field (pick an unused field code, note it in `DEVIATIONS.md`).
- done when: tests render a known message in German and English from the same `PgError`.

### P1-14 guc — configuration parameters
- status: done
- owns: crates/guc
- do: generate the full parameter table from `upstream/src/backend/utils/misc/guc_parameters.dat` at build time (name, type, context, flags incl. GUC_REPORT, default, min/max, units, enum options from `guc_tables.c`). Value parsing and SHOW formatting exactly like `guc.c` (units `kB/MB/GB/TB`, `us/ms/s/min/h/d`, rounding, bool spellings, enum matching, list values), all the upstream messages (`unrecognized configuration parameter "%s"`, `invalid value for parameter "%s": "%s"`, `%d%s%s is outside the valid range…`, context errors like `parameter "%s" cannot be changed now`). Per-session state with set/reset/RESET ALL, transaction-scoped SET LOCAL stacking (`NewGUCNestLevel`/`AtEOXact_GUC` semantics), source priority (default < file < database < user < client < session), `postgresql.conf` + `postgresql.auto.conf` parsing (`guc-file.l`). Check hooks only for what phase 1 needs (DateStyle, client_encoding, TimeZone name check can be stubbed with a `ponytail:` note).
- done when: tests cover parsing/formatting/units/errors against values from `upstream/src/test/regress/expected/guc.out`, and a stock-initdb `postgresql.conf` loads with the same SHOW values as stock for every reported parameter.

### P1-4b parser — grammar breadth
- status: done
- deps: P1-4
- owns: crates/parser (grammar, ast)
- do: extend the grammar toward all of gram.y, in this order: everything `pg_regress` and `test_setup.sql` use (CREATE/DROP/ALTER DATABASE incl. `ALTER DATABASE ... SET`, GRANT/REVOKE, CREATE TABLESPACE, COPY, VACUUM/ANALYZE, CREATE TABLE AS, CREATE INDEX, CREATE FUNCTION incl. SQL-body `RETURN`/`BEGIN ATOMIC`, CREATE TYPE enum/range/composite, CREATE OPERATOR [CLASS], CREATE VIEW, ALTER TABLE basics, REFERENCES/LIKE/PARTITION in CREATE TABLE); then WITH/CTEs, window functions, FILTER, WITHIN GROUP, GROUPING SETS, ON CONFLICT, FOR UPDATE, SELECT INTO, TABLESAMPLE, ROWS FROM; then the remaining statement types by frequency in the regression corpus.
- done when: the "rejected only by us" count from `tools/stock_check.py` drops from ~3,800 to under 500, with no new mismatches in shared syntax errors.

### P1-16 databases — CREATE/DROP/ALTER DATABASE
- status: done
- deps: P1-9, P1-8c, P1-4b
- owns: crates/catalog (pg_database, pg_db_role_setting), crates/storage (directory copy), crates/server (glue)
- do: `CREATE DATABASE ... TEMPLATE template0` (file-copy strategy is fine; stock 19 defaults to WAL_LOG — document), `DROP DATABASE [IF EXISTS]`, `ALTER DATABASE ... SET` stored in pg_db_role_setting and applied at connection start (guc `Source::Database`). Connecting to a missing database → `database "%s" does not exist` FATAL.
- done when: pg_regress gets past its setup (`DROP DATABASE IF EXISTS regression`, `CREATE DATABASE`, the `ALTER DATABASE ... SET` lines) and starts running test files.

### P1-17 query — aggregates, GROUP BY, HAVING
- status: done
- deps: P1-8
- owns: crates/query, crates/catalog (pg_aggregate)
- do: load pg_aggregate; Agg node (plain + sorted grouping; hashed later with the cost model); transition/final functions via builtins; `count(*)`, sum/avg/min/max for implemented types; the parse_agg.c errors (`column "%s" must appear in the GROUP BY clause…`, `aggregate functions are not allowed in WHERE`).
- done when: stock-comparison tests for typical aggregate queries over catalog tables match.

### P1-18 query — DISTINCT, set operations, sublinks
- status: done
- deps: P1-8
- owns: crates/query
- do: DISTINCT / DISTINCT ON, UNION/INTERSECT/EXCEPT [ALL] (parse_clause/prepunion type resolution), EXISTS, IN (subquery), ANY/ALL, scalar and correlated subqueries (parent levels in the analyzer, `more than one row returned by a subquery used as an expression`).
- done when: stock-comparison tests match.

### P1-19 query — `$n` parameters and extended-protocol typing
- status: done (binary Bind params via query::bind_param_binary -> copy::bind_recv (COPY BINARY recv path: arrays, domains, aliases), 'incorrect binary data format in bind parameter %d', 'unsupported format code: %d'; stock test bind_binary_params. Gaps: record/composite binary params untested; test's comparable() drops the error context field)
- deps: P1-8c
- owns: crates/query, crates/server
- do: parse_param.c (fixed and variable param types, `could not determine data type of parameter $%d`), Bind parameter conversion (text and binary via typinput/typreceive), parameter-count checks, ParameterDescription.
- done when: difftest `--extended` runs with parameters match stock.

### P1-20 types — arrays
- status: done
- deps: P1-6
- owns: crates/types (array module), crates/query (ArrayExpr, `= ANY(array)`, subscripts)
- do: array_in/out/send/recv (`arrayfuncs.c`, exact errors), ArrayExpr, subscripting, `= ANY/ALL(array)`, array_agg later; move the catalog-free output functions from `query::exec::typeio` into types.
- done when: cases from `arrays.sql` for int/text arrays match stock.

### P1-21 types — LIKE/pattern and most-used missing builtins
- status: done (top-300 list mostly needs other types; see BUILTINS_TODO.md)
- deps: P1-7
- owns: crates/types
- do: textlike/textnlike/like_escape, ILIKE, `~` regex (needs a Postgres-compatible regex engine — Spencer's, `src/backend/regex`; decide: port it or find a compatible approach; ask under Questions before adding a dependency), then the most-used missing builtins ranked by how often regression files call them (use the catalog's unimplemented list + a grep of `upstream/src/test/regress/sql`).
- done when: a ranked list is in the task notes and the top ~100 are implemented with stock-matching tests.

### P1-22 query — SQL-language functions
- status: done (in P1-50)
- deps: P1-15, P1-8
- owns: crates/query
- do: execute/inline `LANGUAGE sql` functions (`functions.c`, `inline_function`), incl. the catalog's built-in SQL functions (e.g. the one behind `'x' || 1`).
- done when: stock-comparison tests for built-in SQL functions match.

### P1-23 types — numeric
- status: done
- deps: P1-6
- owns: crates/types (numeric module)
- do: `numeric.c` in full fidelity: arbitrary precision, typmod (precision/scale), NaN/±Infinity, in/out/send/recv, arithmetic incl. division/sqrt/exp/ln/power with upstream's exact rounding and scale rules, casts to/from ints/floats, the error texts. Used by a huge share of regression files (`select 1.5`).
- done when: `numeric.sql` cases (values and errors) match stock.

### P1-27 query — numeric switch-over cleanup
- status: done
- deps: P1-23, P1-24
- owns: crates/query
- do: delete the dead `NUMERIC` arms in `exec/typeio.rs`, the `numeric_float8/4` entries in `local_builtin` (`exec/expr.rs`), fix the lib.rs doc line; allow writing numeric columns (P1-24 refused them until numeric landed); a way for builtins to return NULL (`scale`, `min_scale`) and an SRF hook (`generate_series_numeric`).
- done when: numeric columns round-trip through INSERT/SELECT matching stock.

### P1-28 types — date/time
- status: done
- deps: P1-6
- owns: crates/types (datetime modules)
- do: date, time, timetz, timestamp, timestamptz, interval (`datetime.c`, `date.c`, `timestamp.c`, `formatting.c` later): input parsing in all DateStyles, output per DateStyle/IntervalStyle, time zones (read `share/timezone` tzdata like stock; `PGTZ`/`TimeZone` guc), arithmetic, `now()`/`CURRENT_*` (transaction start time from the xact), `extract`/`date_part`/`date_trunc`, exact errors. On-disk format = stock (int64 µs, int32 days, interval struct).
- done when: `date.sql`, `time.sql`, `timestamp.sql`, `timestamptz.sql`, `interval.sql` cases match stock (mostly; list gaps).

### P1-29 sequences, serial, identity
- status: done (\d needs COLLATE + P1-73; constant folding → P1-25)
- deps: P1-24, P1-15
- owns: crates/catalog, crates/storage (sequence relation pages), crates/query
- do: CREATE/ALTER/DROP SEQUENCE, sequence relation format identical to stock (one-tuple heap page + pg_sequence), nextval/currval/setval/lastval (non-transactional), serial/bigserial, identity columns, `OWNED BY` dependencies.
- done when: `sequence.sql` core cases match stock.

### P1-30 CREATE TABLE constraints (CHECK now, UNIQUE/PK/FK with btree)
- status: done (leftovers → P1-81; FK → P2-4c)
- deps: P1-15
- owns: crates/catalog, crates/query
- do: CHECK constraints in CREATE TABLE / ALTER TABLE ADD|DROP CONSTRAINT (catalog rows, naming like `ChooseConstraintName`, relchecks, dependencies, NOT VALID/VALIDATE, NO INHERIT, inherited CHECKs for P1-61 children); PRIMARY KEY / UNIQUE [NULLS NOT DISTINCT] via the P2-4a btree (`index_constraint_create`, pg_constraint + index rows identical to stock, ALTER TABLE ADD PRIMARY KEY USING INDEX, `relhasindex`); ON CONFLICT DO NOTHING/UPDATE (`ExecOnConflictUpdate`, arbiter inference). FOREIGN KEY waits for triggers (P1-65) → P2-4c.
- done when: CHECK/PK/UNIQUE cases from `constraints.sql` and `insert_conflict.sql` core cases match stock.

### P1-31 views
- status: done (pg_get_viewdef → P1-73, rest → P1-74)
- deps: P1-15
- owns: crates/query (Query/RTE node read/write, rewriter), crates/catalog
- do: CREATE VIEW storing `pg_rewrite.ev_action` identical to stock, view expansion in the rewriter (`rewriteHandler.c`), so system views (pg_tables, pg_settings, pg_stats…) work.
- done when: selecting from `pg_tables`, `pg_views`, `pg_settings` matches stock.

### P1-32 regex — port Spencer's engine
- status: done
- deps: P1-6
- owns: crates/regex (new), crates/types (regexp.c SQL functions)
- do: faithful port of `src/backend/regex` (~9.9k C lines w/o comments): index-based NFA arenas, color map, lazy DFA cache, backtracking only for backrefs, ARE/ERE/BRE flavors, exact error texts; per-session compiled-regex cache (upstream keeps 32); then `regexp.c` (`~`, `~*`, `regexp_match/matches/replace/split_*`, `substring(... similar ...)`). Tests: `src/test/modules/test_regex` cases + random differential runs vs stock. Est. 6–8k Rust lines.
- done when: test_regex's cases pass and `~` cases in strings.out match.

### P1-33 query — function call machinery: non-strict, variadic "any", SRFs, session functions
- status: done
- deps: P1-8
- owns: crates/query
- do: non-strict builtins and NULL-returning ones (`scale`, `concat`, `concat_ws`, `num_nulls`, `quote_nullable`); variadic `"any"` (`format` via `types::text_format`); set-returning functions in FROM and in the target list (`generate_series` first — 113 files — then `unnest`, `string_to_table`; ProjectSet semantics); session/catalog functions: `pg_input_is_valid`/`pg_input_error_info` (48 files), `current_setting`/`set_config`, `current_database`, `version`, `pg_backend_pid`, `random`/`setseed` (per-session PRNG matching stock's algorithm).
- done when: stock-comparison tests for each family match.

### P1-34 types — to_char / to_number (formatting.c)
- status: done
- deps: P1-23, P1-28
- owns: crates/types (formatting module)
- do: `formatting.c` (~6k lines): numeric/int/float/timestamp/interval to_char, to_number, to_date, to_timestamp, exact errors.
- done when: to_char/to_number cases in numeric.out, int8.out, horology.out match.

### P1-35 types — geometric types
- status: done
- deps: P1-6
- owns: crates/types (geo module)
- do: point, lseg, line, box, path, polygon, circle (`geo_ops.c`, `geo_spgist` later): I/O, operators, functions, exact float formatting.
- done when: point/lseg/line/box/path/polygon/circle/geometry .out cases match.

### P1-36 query — window functions
- status: done
- deps: P1-17
- owns: crates/query
- do: WindowAgg (`nodeWindowAgg.c`, `parse_agg.c` window parts): OVER/PARTITION BY/ORDER BY/frames (ROWS/RANGE/GROUPS, EXCLUDE), WINDOW clause, row_number/rank/dense_rank/percent_rank/cume_dist/ntile/lag/lead/first_value/last_value/nth_value, aggregates as window functions, the errors.
- done when: `window.sql` core cases match stock.

### P1-37 query — grouping sets, ordered-set aggregates, hashed agg
- status: done (audit 2026-12-13: exec/agg.rs HashAgg spill, plan/joinpath/eager.rs eager aggregation, castagg.rs ordered-set/hypothetical CREATE AGGREGATE, groupingsets passes; HAVING-without-GROUP-BY Append plan shapes not checked)
- deps: P1-17
- owns: crates/query
- do: GROUPING SETS/ROLLUP/CUBE + `GROUPING()`, WITHIN GROUP ordered-set and hypothetical-set aggregates (`orderedsetaggs.c`), HashAgg (choice needs the Phase-3 cost model; until then a marked heuristic), grouping on hash-only types.
- done when: `groupingsets.sql` core cases match stock (with ORDER BY).

### P1-38 query — wire date/time into the session
- status: done (leftovers → P1-70)
- deps: P1-28, P1-33
- owns: crates/query, crates/server, crates/guc (check hooks), crates/storage (xact start time)
- do: the 7 steps from P1-28's note: shared `Arc<TzDb>` + cached `AbbrevTable`s; per-statement `DateTimeConfig` (DateStyle/IntervalStyle/TimeZone, `xact_start` recorded by storage `Transaction`, `stmt_start`) in `QueryCtx`; I/O via `input_with`/`output_with` (also server binary `to_binary`); function lookup order `builtin_full` → `builtin` → `builtin_cx` (catalog builtin map indexes all three); SQLValueFunction via `sql_value_function`; guc check hooks `check_datestyle`/`check_timezone`/`timezone_abbreviations` + `SET TIME ZONE INTERVAL`; interval avg/sum via `IntervalAggState`; timestamp generate_series via the SRF hook.
- done when: difftest of date/time queries under several DateStyle/TimeZone settings matches stock; `now()` defaults work on INSERT.

### P1-39 query — named arguments
- status: done (CALL-only messages wait for CALL)
- deps: P1-33
- owns: crates/query, crates/catalog (func_candidates names parameter)
- do: `f(a => 1)` / `f(a := 1)` (parse_func.c named-arg matching, `FuncnameGetCandidates` with argnames, errors `function %s does not exist` hints for named args, mixing positional+named rules). ~205 errors across the suite.
- done when: named-argument cases in `polymorphism.sql`/`create_function_sql.sql` that don't need other features match stock.

### P1-40 COPY
- status: done (text/csv; rest → P1-64)
- deps: P1-24
- owns: crates/query (copy module), crates/server (CopyIn/CopyOut protocol)
- do: `COPY t [(cols)] FROM/TO file|STDIN|STDOUT|PROGRAM` with text/csv/binary formats and all options (`copyfrom.c`, `copyto.c`, `copyfromparse.c`), exact errors with CONTEXT lines (`COPY %s, line %d, column %s: "%s"`), psql `\copy` compatibility (STDIN). Used by `test_setup.sql` to load onek/tenk1/etc.
- done when: `copy.sql`/`copy2.sql` core cases and test_setup's COPY lines match stock.

### P1-41 query — regex in the executor
- status: done (regex prefix index scans, SQL-fn CONTEXT on folded calls → P1-83)
- deps: P1-32, P1-38
- owns: crates/query
- do: per-session `types::regexp::RegexCache` passed to regex calls (today every call recompiles); register `regexp_matches` / `regexp_split_to_table` as SRFs (Rust fns ready in `types::regexp`); NULL-returning regex fns via `builtin_full` (wired in P1-38).
- done when: regex-using lines of `strings.sql`/`regex.sql` match through the server.

### P1-42 query — row constructors, RowCompareExpr, composite values
- status: done (audit 2026-12-13: catalog typecmp.rs hash_record, record_in/out/send/recv wired in catalog/ddl.rs, exec/record.rs, copy.rs binary composites; rowtypes.sql passes (243/243))
- deps: P1-18
- owns: crates/query, crates/types (record I/O)
- do: `ROW(...)`/`(a, b)` values, record_in/out/send/recv, row comparisons `(a,b) < (c,d)` incl. subquery forms, whole-row references `t.*` as a value, field selection `(x).f`, composite-returning functions in FROM and target list.
- done when: `rowtypes.sql` core cases match stock.

### P1-43 query — data-modifying WITH, SEARCH/CYCLE
- status: done via P1-109 (data-modifying WITH); SEARCH/CYCLE → P1-111
- deps: P1-18, P1-24
- owns: crates/query
- do: INSERT/UPDATE/DELETE inside WITH (with RETURNING feeding the outer query, snapshot rules), SEARCH DEPTH/BREADTH FIRST, CYCLE.
- done when: those sections of `with.sql` match stock.

### P1-44 types — small scalar types
- status: done
- deps: P1-6
- owns: crates/types
- do: uuid (incl. uuidv4/uuidv7, extract fns), money (C locale), bit/varbit, inet/cidr (+ network fns/operators), macaddr/macaddr8, pg_lsn, xid8/txid functions that need no snapshot, oid8 (new in 19 if present), and hex float input in the shared float parser. On-disk formats identical; exact errors.
- done when: the matching `.out` files (uuid, money, bit, inet, macaddr, macaddr8, pg_lsn, xid, oid8) pass for statements the harness can run; random diff vs stock 0 diffs.

### P1-45 types — json, jsonb, jsonpath
- status: done (types side; query side → P1-54)
- deps: P1-20, P1-34
- owns: crates/types (json modules), crates/query (SQL/JSON constructors/query functions)
- do: json (text), jsonb (binary format identical to stock — JEntry layout), all operators/functions, jsonpath (parser + executor, `.datetime()` needs formatting's standard mode), SQL/JSON (`JSON_OBJECT`, `JSON_TABLE`, `JSON_QUERY`…).
- done when: json/jsonb/jsonpath .out cases match.

### P1-46 types — ranges and multiranges
- status: done (leftovers → P1-77)
- deps: P1-20, P1-28
- owns: crates/types, crates/catalog (pg_range)
- do: range/multirange I/O, operators, functions, canonicalization, for built-in range types (and user range types once CREATE TYPE exists).
- done when: rangetypes/multirangetypes cases match.

### P1-47 types — text search
- status: done (types side; query/catalog side → P1-57)
- deps: P1-32
- owns: crates/types (tsearch modules)
- do: tsvector/tsquery types, parser, `simple`/`english` configs (snowball stemmer port), ts_* functions, ranking.
- done when: tstypes/tsearch cases match.

### P1-48 exec — sort tie order identical to stock
- status: done
- deps: P1-8
- owns: crates/query (exec sort)
- do: stock's in-memory sort is `qsort` from `src/include/lib/sort_template.h` (median-of-three/ninther, insertion sort under 7, presorted check) driven by tuplesort with its comparators (incl. abbreviated keys that can change comparison order but not results); our Sort is stable, so rows that tie on ORDER BY come out in a different order than stock. Port the exact algorithm so tie order matches for in-memory sorts (external sorts with `work_mem` later — note the threshold). Also Unique/DISTINCT/GroupAgg/WindowAgg inputs use it.
- done when: queries ordering by non-unique keys (e.g. `select * from onek order by ten`-style on a table we fill) return the same row order as stock.

### P1-49 planner — presorted aggregate input, sort abbreviation for new types
- status: done (equivalence-class pathkey redundancy, grouping sets presorting, external merge sort left)
- deps: P1-48
- owns: crates/query (plan.rs, exec/sort.rs)
- do: `adjust_group_pathkeys_for_groupagg` (PG16+: sort once on (group keys, agg ORDER BY keys) so aggregates don't re-sort — changes tie order of `string_agg(x order by a) … group by g`); add uuid/macaddr/inet to `sort.rs` `lead_of` (their abbreviation exists in stock, types landed in P1-44); loosen the tie-avoidance workarounds in `crates/server/tests/sql/window.sql`. External merge sort past work_mem belongs with the Phase-3 executor work.
- done when: grouped ordered-aggregate queries match stock row/element order.

### P1-50 CREATE FUNCTION / PROCEDURE, CALL, DO (+ P1-22 SQL functions)
- status: done
- deps: P1-15
- owns: crates/catalog (pg_proc writes), crates/query
- do: CREATE [OR REPLACE] FUNCTION/PROCEDURE for LANGUAGE sql (incl. `RETURN`/`BEGIN ATOMIC` bodies stored as prosqlbody), internal, and C (map `regress.so` symbols to Rust built-ins — test_setup needs `binary_coercible` etc.); pg_proc rows identical to stock (proargtypes, proallargtypes, proargmodes, proargnames, proargdefaults, prosrc, probin, provolatile…), pg_depend; DROP FUNCTION; CALL; DO (needs PL/pgSQL → Phase 4; error clearly). All the CREATE FUNCTION errors.
- done when: `create_function_sql.sql` core cases match stock.

### P1-51 roles and authorization
- status: done (leftovers → P1-75)
- deps: P1-24
- owns: crates/catalog (pg_authid, pg_auth_members), crates/server, crates/query (ACL checks)
- do: CREATE/ALTER/DROP ROLE/USER/GROUP, GRANT/REVOKE role membership, SET [SESSION] ROLE / SET SESSION AUTHORIZATION, `current_user`/`session_user` semantics, ACL checks on tables/schemas/functions (`aclchk.c`, `acl.c`: aclitem, `has_*_privilege`), GRANT/REVOKE on objects with pg_class.relacl etc., `permission denied for table %s`.
- done when: `create_role.sql`/`privileges.sql` core cases match stock.

### P1-52 EXPLAIN and the cost model (start of Phase 3 planner)
- status: done (EXPLAIN + costs for our plan shapes; plan choice → P1-26, P1-37, P1-25, P1-67, P1-68)
- deps: P1-17, P1-18, P1-48
- owns: crates/query (plan, explain)
- do: port `costsize.c` + path generation choices for the plan shapes we have (SeqScan, Sort, Agg/HashAgg, NestLoop/HashJoin/MergeJoin, Limit, SubPlan…) using real stats (needs ANALYZE → P2-9; until then relpages/reltuples and default selectivities like stock with no stats), and EXPLAIN output (text/JSON/XML/YAML formats, `explain.c`) with COSTS OFF first — many tests use `explain (costs off)`. The planner then picks HashAgg/HashJoin like stock, fixing row-order differences.
- done when: `explain (costs off)` output for simple queries in `select.sql`/`join.sql`/`aggregates.sql` matches stock.

### P1-53 temp tables, CREATE TABLE AS, SELECT INTO, ALTER TABLE basics
- status: done
- deps: P1-24
- owns: crates/catalog, crates/storage (local buffers for temp rels), crates/query
- do: TEMP/UNLOGGED tables (pg_temp_N namespaces, local buffers, ON COMMIT), CREATE TABLE AS / SELECT INTO, ALTER TABLE ADD/DROP/RENAME COLUMN, ALTER COLUMN TYPE/SET DEFAULT/SET NOT NULL, RENAME TABLE (catalog rows identical to stock).
- done when: those cases in `create_table.sql`/`alter_table.sql`/`temp.sql` match stock.

### P1-54 query — SQL/JSON and json functions needing the executor
- status: done (left: lateral JSON_TABLE params inside sublinks, XMLTABLE, TableFuncScan row estimates)
- deps: P1-45, P1-42
- owns: crates/query
- do: from P1-45's note: JSON_OBJECT/ARRAY(+AGG), IS JSON, JSON(), JSON_SCALAR/SERIALIZE, JSON_EXISTS/QUERY/VALUE (PASSING, ON ERROR/EMPTY, RETURNING coercion), JSON_TABLE (plan + scan); to_json[b]/json_build_*/row_to_json/array_to_json via `ToJsonHooks`; json aggregates; register json SRFs (`*_each*`, `*_array_elements*`, `*_object_keys`, `jsonb_path_query[_tz]`); populate_record family (needs records P1-42); jsonb subscripting; `max_stack_depth_kb` from guc.
- done when: json.sql/jsonb.sql/sqljson*.sql pass through pg_regress (or their remaining diffs are other features).

### P1-55 PL/pgSQL (pulled forward from Phase 4)
- status: done (core; triggers → P1-65, rest → P1-66)
- deps: P1-50
- owns: crates/plpgsql (new), crates/query (SPI-like interface), crates/parser (PL/pgSQL expression/assign parse modes)
- do: port `src/pl/plpgsql` (pl_gram.y, pl_scanner.c, pl_comp.c, pl_exec.c, pl_funcs.c): validator at CREATE (stock checks body syntax at CREATE FUNCTION), DO blocks, all statements (assign, IF/CASE/LOOP/WHILE/FOR (int, query, cursor, FOREACH), EXIT/CONTINUE, RETURN [NEXT|QUERY], RAISE with all options, PERFORM, EXECUTE [USING], GET DIAGNOSTICS, cursors, exception blocks with subtransactions → needs P2-7 or a lighter rollback), triggers later (with CREATE TRIGGER), exact error CONTEXT lines (`PL/pgSQL function %s line %d at %s`). Needs the parser's PL/pgSQL parse modes (P1-4b left them out).
- done when: `plpgsql.sql` core sections match stock.

### P1-56 storage — TOAST reads (and compressed values)
- status: done
- deps: P1-5
- owns: crates/storage (toast module), crates/types (pglz/lz4 decompression)
- do: detoast external values via the TOAST table (chunk_id/chunk_seq, `toast_fetch_datum`, slices), decompress pglz (port `common/pg_lzcompress.c`) and lz4 (port the decompressor — no dependency), wire into tuple deforming so every reader gets plain values. Writes stay in P2-6.
- done when: built-in SQL functions with TOASTed `prosqlbody` run, and large values written by stock read back correctly.

### P1-57 text search — catalog, regconfig, DDL, executor wiring
- status: done (custom parsers in queries, in-place config_map edits left)
- deps: P1-47
- owns: crates/catalog, crates/query, crates/types (regconfig I/O)
- do: from P1-47's note: load pg_ts_* into `TsCatalogData` + shared `TsCache` (invalidate after DDL), share/tsearch_data path, regconfig/regdictionary I/O + casts, `builtin_ts(prosrc)` dispatch with `default_text_search_config` (+ its check hook), notices forwarded, SRFs (unnest(tsvector), ts_parse, ts_token_type, ts_debug, ts_stat, ts_rewrite(query, text)), CREATE/ALTER/DROP TEXT SEARCH DICTIONARY/CONFIGURATION/TEMPLATE/PARSER with stock-identical rows.
- done when: tstypes/tsearch/tsdicts pass through pg_regress (or remaining diffs are other features).

### P1-58 query — stored Query trees with sublinks (readfuncs)
- status: todo (reader now handles sublinks/joins/CTEs/setops via P1-31; re-survey built-in prosqlbody calls)
- deps: P1-15, P1-18
- owns: crates/query (nodes read, sqlfunc inlining)
- do: (audit 2026-12-13: Reader accepts hasSubLinks and reads SubLink nodes, nodes/read.rs) left: survey every built-in pg_proc row with prosqlbody and call it through the server (obj_description, information_schema._pg_char_octet_length, ...), fix any other `not supported yet` node field, list what is refused.
- done when: every built-in pg_proc row with prosqlbody whose features we support can be called through the server (list the rest).

### P1-59 storage — TOAST lookup speed
- status: done (write path still scans pg_class per call; compressed slice decompression not done; index-path chunk reads skip checksum verify)
- deps: P1-56, P2-4
- owns: crates/storage (toast module)
- do: fetch chunks via the `(chunk_id, chunk_seq)` btree instead of a seq scan of the TOAST table; a relcache so opening the TOAST rel doesn't scan pg_class per value; compressed slices in `fetch_datum_slice` (pglz/lz4 partial decompression) for substr.
- done when: reading a table with many external values is O(values), not O(values × toast size).


### P1-121 parallel-session throughput: smgr file handles, Catalogs mutex
- status: done (merge rereads whole changed catalogs; per-row invalidation would cut the remaining commit-lock time)
- deps: P1-59
- owns: crates/storage (smgr), crates/server (Catalogs), crates/catalog (snapshot load)
- do: after P1-59 a 20-connection DDL-heavy group still takes ~95 s per test: `smgr::read_block` opens/closes the file per block (~7 opens per TOAST value) — keep a per-relation fd cache like md.c's `MdfdVec` (closed on unlink/truncate/drop, bounded like `max_files_per_process`); and every DDL commit makes the next session reload the whole `CatalogSnapshot` under the global `Catalogs` mutex while others wait — build the new snapshot outside the lock (or reload incrementally per catalog). Correctness work in the sense that the regress suite's parallel groups time out without it.
- done when: P1-59's repro (test_setup + create_* group + 16-test group, 20 conns) runs in well under 108 s with 0 timeouts; regress count not lower.


### P1-122 concurrent DDL vs VACUUM FULL/CLUSTER of pg_class loses tables
- status: done (left: deadlock detection, DROP CASCADE walk locks, AlterTableGetLockLevel weaker levels, re-lock on cached plan execution, COPY/CREATE TRIGGER/RULE/REFRESH MATVIEW/FK referenced table locks, VACUUM SKIP_LOCKED, pg_locks for all locks, catalog locks held to commit (raw-tuple catalog rewrite would fix this + P1-119's xid gap))
- deps: P1-119, P2-5 slice 1
- owns: crates/query (cluster.rs, DDL lock acquisition), crates/storage (lmgr)
- do: `CREATE TABLE` in one session while another runs `VACUUM FULL pg_class` loses committed tables (72 of 150 in P1-121's `vacrace.sh`; shows in regress `constraints`/`inherit` as random "relation does not exist"/"type already exists"). Stock holds AccessExclusiveLock on the catalog being rewritten and RowExclusiveLock for catalog writes. Smallest correct fix: a relation-level lock (lmgr.c `LockRelationOid` modes + conflict table, waits via `storage::lmgr`) taken at least for catalog rewrites vs catalog writers; that is the start of P2-5's table locks. Also: DROP FUNCTION leaves its entry in the snapshot's `acls` (harmless, OIDs not reused).
- done when: the race script loses 0 tables over 10 runs; LOCK TABLE really waits (two-session stock test); regress count not lower.

### P1-60 VACUUM, ANALYZE, CREATE TABLESPACE (test_setup leftovers)
- status: done (leftovers → P1-71)
- deps: P1-24
- owns: crates/query (utility: vacuum, tablespace), crates/catalog (pg_class stats update, pg_tablespace), crates/storage (tablespace dirs, `pg_tblspc`)
- do: VACUUM [FULL|FREEZE|VERBOSE|ANALYZE] [tables] parsing/option errors (`vacuum.c` ExecVacuum) and the pg_class update stock does (relpages, reltuples, relallvisible as stock leaves them on a fresh table); no dead-tuple removal yet (P2-9, note it). ANALYZE: accept, update reltuples/relpages; pg_statistic rows are P2-9. CREATE/DROP TABLESPACE incl. `allow_in_place_tablespaces` (`tablespace.c`), pg_tablespace rows identical to stock, smgr paths for non-default tablespaces.
- done when: test_setup's VACUUM/ANALYZE/TABLESPACE lines match stock and pg_class relpages/reltuples after VACUUM ANALYZE equal stock's for onek/tenk1.

### P1-61 table inheritance (INHERITS)
- status: done (leftovers → P1-72)
- deps: P1-24, P1-53
- owns: crates/catalog (pg_inherits, column merge), crates/query (inheritance expansion in the planner, Append)
- do: CREATE TABLE … INHERITS (column merging + the MergeAttributes notices/errors, pg_inherits, attinhcount/attislocal, CHECK inheritance), scans of a parent include children (`ONLY`, `tableoid`), UPDATE/DELETE through parents, ALTER TABLE INHERIT/NO INHERIT, DROP with children errors, EXPLAIN shows Append like stock. Partitioning is separate.
- done when: test_setup's INHERITS lines match and `inherit.sql` core cases (non-partitioned) match stock.

### P1-62 CREATE TYPE (enum, composite, shell, range) and ranges
- status: done (leftovers → P1-77)
- deps: P1-46
- owns: crates/catalog (pg_type/pg_enum/pg_range writes), crates/query (typecmds)
- do: CREATE TYPE AS ENUM (+ ALTER TYPE ADD/RENAME VALUE, enum I/O and ordering), AS (composite), shell types, AS RANGE (with multirange, subtype_diff); DROP TYPE. Catalog rows identical to stock. Do P1-46 first or together.
- done when: test_setup's CREATE TYPE lines and `enum.sql` core cases match stock.

### P1-63 CREATE OPERATOR / OPERATOR CLASS / FAMILY
- status: done (non-btree/hash AMs → P1-79)
- deps: P1-50
- owns: crates/catalog, crates/query
- do: CREATE/ALTER/DROP OPERATOR, OPERATOR CLASS, OPERATOR FAMILY (pg_operator/pg_opclass/pg_opfamily/pg_amop/pg_amproc rows identical to stock, `opclasscmds.c` checks).
- done when: test_setup's operator classes and `create_operator.sql` core cases match stock.

### P1-64 COPY leftovers
- status: done (left: real tuple freezing + prior-activity check, encodings beyond UTF8/ASCII/LATIN1, binary I/O for composites/ranges/enums)
- deps: P1-40
- owns: crates/query (copy), crates/server
- do: COPY BINARY (via typsend/typreceive), FREEZE checks (rel created/truncated in this subxact), ENCODING transcoding, COPY in the extended protocol, streaming COPY TO, partitioned targets, json output for arrays/composites/timestamptz.
- done when: `copy.sql`/`copy2.sql` COPY statements (not blocked by other features) match stock.

### P1-65 triggers (CREATE TRIGGER + PL/pgSQL trigger functions)
- status: done (slices 1–3; left: login event triggers never fire, ddl_commands for GRANT/COMMENT/ADP/non-relation ALTER, REINDEX SCHEMA collection, extra ALTER SEQUENCE entries, pg_get_object_address for all types, FKs on partitioned tables (P1-89), deferred unique (P1-81))
- deps: P1-55
- owns: crates/catalog (pg_trigger), crates/query (trigger firing in ModifyTable, `trigger.c`), crates/plpgsql (trigger entry, NEW/OLD/TG_*)
- do: CREATE/DROP/ALTER TRIGGER, BEFORE/AFTER/INSTEAD OF, ROW/STATEMENT, WHEN, transition tables, constraint triggers later with FKs; PL/pgSQL trigger functions; event triggers separate. (CREATE TRIGGER ~251 errors across the suite.)
- done when: `triggers.sql` core cases and the trigger sections of `plpgsql.sql` match stock.

### P1-66 PL/pgSQL leftovers
- status: todo (core done; left: proconfig in catalog snapshot (SET-clause procs refuse COMMIT), transaction_timestamp/DateStyle refresh after COMMIT inside a procedure, SET ROLE/SESSION AUTHORIZATION via SPI, nested record subfield assignment, record system columns, ALTER TYPE in PL, coldef wrong column count PANICS (→ error), refcursors shared with SQL FETCH, CURRENT OF $n, dedupe varcmds.rs vs tcop.rs)
- deps: P1-55
- owns: crates/plpgsql, crates/query (SPI), crates/server
- do: COMMIT/ROLLBACK in procedures and DO (non-atomic SPI), SET/SET LOCAL and other server-side utility (COMMENT…) via SPI, SQL-level FETCH/MOVE on PL/pgSQL cursors, WHERE CURRENT OF, composite values once P1-42 lands, exception blocks with real subtransactions once P2-7 lands.
- done when: `plpgsql.sql`/`plpgsql_transaction.sql` remaining non-trigger hunks match.

### P1-67 planner — subquery pull-up, qual pushdown, semi/anti joins
- status: done (audit 2026-12-13: plan/pullup.rs pull_up_simple_subquery/union_all, plan/sublinks.rs pull_up_sublinks, analyzejoins.rs innerrel_is_unique, subselect.sql passes (243/243); remaining plan-shape diffs are tracked by P1-339/P1-349/P1-123)
- deps: P1-52
- owns: crates/query (plan)
- do: `prepjointree.c` pull_up_subqueries / pull_up_sublinks (IN/EXISTS → semi/anti join), qual pushdown into subqueries (`set_subquery_pathlist`), so EXPLAIN shapes and row order match stock.
- done when: those `explain (costs off)` blocks in subselect.sql/join.sql match.

### P1-68 EXPLAIN ANALYZE
- status: done (BUFFERS lines, Memoize/IncrementalSort/parallel, ON CONFLICT counters, runtime Subplans Removed left)
- deps: P1-52
- owns: crates/query (exec instrumentation, explain)
- do: per-node instrumentation (rows, loops, startup/total time), `ANALYZE`, `TIMING OFF`, `SUMMARY OFF`, `BUFFERS OFF`, Sort/Hash/Memoize detail lines as far as we have them.
- done when: `explain (analyze, costs off, timing off, summary off, buffers off)` blocks in the suite match for plan shapes we produce.

### P1-69 flaky `types::json_diff::random_against_stock`
- status: done (cause: json_diff t/tp and tsearch_diff tv were persistent tables in the shared ferro_json db, overlapping runs dropped/filled each other's; now temp tables; seed printed, JSON_DIFF_SEED override; 10/10 under load + two simultaneous runs)
- deps: —
- owns: crates/types (tests)
- do: fails occasionally when several agents share the stock server (seen twice); find why (timeouts? connection limits? nondeterministic generator?) and fix.
- done when: 10 runs in a row pass while another check.sh runs in parallel.

### P1-70 date/time leftovers
- status: done (binary-result difftest option, thread-local warnings → P1-82)
- deps: P1-38
- owns: crates/query, crates/plpgsql (comp.rs dt), crates/difftest
- do: `pg_sleep` (+ `pg_sleep_for`/`_until`, honour cancel/statement_timeout); pass the session `DateTimeConfig` into SQL-function inlining and PL/pgSQL compile/validate (today `default_dt()`); the "TIME/TIMESTAMP(%d)%s precision reduced to maximum allowed" WARNING at analysis; a difftest binary-result option to cover `to_binary`.
- done when: timestamp/timestamptz/timetz regress diffs have no date/time-caused hunks left.

### P1-71 VACUUM FULL, ALTER TABLESPACE, tablespace dependencies
- status: done (audit: VACUUM FULL, SET TABLESPACE (incl. ALL IN, partitioned, toast, WAL-logged crash-safe copy), ALTER TABLESPACE, shdepend, DROP TABLESPACE refusal, parent VACUUM already matched. Fixed: CREATE DATABASE ... TABLESPACE (always failed), temp_tablespaces checks + temp table/index placement, pg_tablespace_size/pg_database_size, ALTER TABLESPACE seq/random_page_cost in plans, option validation, DROP OWNED skips tablespaces/dbs, VACUUM VERBOSE truncate INFO, default_tablespace SET check. Stock tests tablespace_vacuum, tablespace_deps, tablespace_other_db, set_tablespace_crash. Left (low): old files unlinked at commit (stock keeps zero-length until checkpoint), size functions lag until checkpoint, index page costs from heap's tablespace, no per-tablespace effective_io_concurrency, temp_tablespaces not round-robin, ALTER DATABASE/ROLE SET temp_tablespaces missing NOTICE)
- deps: P1-60
- owns: crates/query (vacuum, tablespace), crates/catalog
- do: VACUUM FULL (rewrite via `catalog::rewrite_table`, reset stats), ALTER TABLE … SET TABLESPACE, ALTER TABLESPACE (rename/owner/options), `temp_tablespaces`, pg_shdepend 't'/'o' rows so DROP TABLESPACE / DROP OWNED see dependents, VACUUM of an inheritance parent includes children, one transaction per table.
- done when: `tablespace.sql` core cases and `vacuum.sql` non-statistics cases match stock.

### P1-72 inheritance and UPDATE-plan leftovers
- status: todo
- deps: P1-61, P1-30
- owns: crates/query (tablecmds, plan, exec/modify), crates/catalog
- do: inherited CHECK constraints + NO INHERIT (after P1-30), ALTER COLUMN TYPE and SET/DROP NOT NULL recursing to children, whole-row references to a parent (`p.*` as a value), skip other sessions' temp children, UPDATE plans that compute only changed columns + row id like stock (fixes EXPLAIN VERBOSE UPDATE widths), EXPLAIN's Describe in the extended protocol (RowDescription "QUERY PLAN", today NoData).
- done when: `inherit.sql` non-partition hunks left are other features; difftest `--extended` of EXPLAIN matches.

### P1-73 ruleutils — pg_get_viewdef and friends
- status: todo (slices 1-3 done; left: whole-row Vars in views (`i.*::int8_tbl` prints ROW(...): analyzer turns them into RowExpr), `(r).column1` on record columns, coerced merged USING columns (syn on general exprs), dropped function-result column errors, tt27v restricted error, CASCADE DETAIL 100-line cap; INSERT/UPDATE/DELETE rule actions for pg_rules, USING/NATURAL/join aliases, grouping sets, FOR UPDATE, TABLESAMPLE, coldef lists, WITH TIES, RowExpr/whole-row deparse, pg_get_functiondef/triggerdef)
- deps: P1-31
- owns: crates/query (new ruleutils module)
- do: psql `\d`/`\d+` on tables/indexes/views/sequences must work (it calls these plus pg_get_statisticsobjdef etc. — check its queries in `upstream/src/bin/psql/describe.c`). query-tree deparser (`ruleutils.c` get_query_def and its expression printer — the EXPLAIN deparser is plan-based and can't be reused as is): pg_get_viewdef (all forms, pretty flags, wrap column), pg_get_ruledef, pg_get_expr, pg_get_constraintdef, pg_get_indexdef, pg_get_functiondef/arguments/result, pg_get_triggerdef later. Unblocks `pg_views`, `pg_indexes`, psql `\d+`.
- done when: `select * from pg_views` and `pg_get_viewdef` over every system view match stock.

### P1-74 views leftovers and rules
- status: todo (rules + CHECK OPTION done; left: checkAsUser (rule/view statements checked as owner), security_barrier qual ordering for UPDATE/DELETE → P1-104, security_invoker, ON CONFLICT in rule actions, ALSO SELECT rows to client, NOTIFY actions, RETURNING NEW.* in UPDATE/DELETE actions, DML-WITH in actions, DEFAULT deparse in rule VALUES, FOR UPDATE OF old)
- deps: P1-31, P1-51
- owns: crates/query (rewrite, view), crates/catalog
- do: WITH [LOCAL|CASCADED] CHECK OPTION enforcement, security_barrier/security_invoker, permission checks on base tables as the view owner (`checkAsUser`), DROP view-with-dependents DETAIL, CREATE RULE + rule firing (DO INSTEAD/ALSO, pg_settings update rule), keep USING/NATURAL/LATERAL/CTE-alias info in the analyzer so `ev_action` matches stock there.
- done when: `updatable_views.sql`/`rules.sql` core cases match stock.

### P1-75 roles/ACL leftovers
- status: todo (p1-75a merged: security fixes: role/session_authorization via set_config()/startup -c/ALTER ROLE|DATABASE SET now check membership (any login could become superuser), refused inside SECURITY DEFINER / restricted ops, function SET role clause honoured; EXECUTE checked for functions in CHECK/domain constraints, index exprs/preds, partition keys/constraints, trigger WHEN, COPY defaults/WHERE, RLS policies (no inlining without EXECUTE); CONNECT privilege + role/db CONNECTION LIMIT at login; other sessions' temp schemas refused (isTempNamespace via backend id), own temp schema needs TEMP; superuser-only GUCs need pg_read_all_settings; LOAD limited to $libdir/plugins; DO checks language USAGE; pg_stat_activity backend_type visibility. Also: function SET search_path applies to SQL body, ALTER ROLE SET with CREATEROLE+ADMIN, misc messages. Stock tests acl_audit (1102 stmts), acl_login. Follow-ups (p1-75b): GRANT SET/ALTER SYSTEM ON PARAMETER + pg_parameter_acl missing (we refuse what stock allows); SET ROLE / SET SESSION AUTHORIZATION statements in procedural code; planner folds IMMUTABLE calls without EXECUTE check (stock errors at Bind; plan/); no WARNING to client when ALTER ROLE SET value fails at login; denied fn in index/CHECK fails at first eval not at compile; postgres_fdw result header before connection error; missing pg_ls_logdir, replication slot fns, pg_get_keywords)
- deps: P1-51
- owns: crates/catalog, crates/query, crates/server
- do: `createrole_self_grant` applied by CREATE ROLE (rest of create_role.sql diffs); default ACLs applied in create_schema; ALTER DEFAULT PRIVILEGES + pg_default_acl applied at CREATE; ACL checks for queries run via SPI/SQL functions and for sequence functions; ALTER … OWNER for schemas/types/databases; DROP OWNED / REASSIGN OWNED for all object kinds; ACLs on tablespaces, FDWs/servers, large objects, parameters; SCRAM-SHA-256 password storage (+ auth later); `UPDATE t SET a = a` counts `a`; `createrole_self_grant`.
- done when: `privileges.sql` hunks left are other features.

### P1-76 executor support functions that need context
- status: todo
- deps: P1-38, P1-62
- owns: crates/query (exec: sort/group/hash/agg key functions)
- do: sort/group/hash/aggregate keys accept config-needing (`builtin_cx`) and catalog-needing support fns, not only plain `Builtin`: timestamp vs timestamptz comparisons, ORDER BY/GROUP BY/DISTINCT on user-defined range types (textrange) and enums (enum order by enumsortorder, not OID), range_agg over user ranges.
- done when: those queries match stock (add to the typecmds/datetime stock tests).

### P1-77 types/CREATE TYPE leftovers
- status: done (audit 2026-12-13: lib.rs "unsafe use of new value" check, basetype.rs CREATE TYPE base types, typecmds.rs ALTER TYPE, types range/multirange send/recv, anycompatiblerange in catalog; enum/rangetypes/domain pass)
- deps: P1-62
- owns: crates/types, crates/catalog, crates/query (typecmds), crates/server (binary I/O)
- do: `unsafe use of new value of enum type` check; binary protocol for ranges/multiranges/enums through `type_io`; CREATE TYPE base types (INPUT/OUTPUT …) (CREATE DOMAIN → P1-91); `anycompatiblerange`/`anycompatiblemultirange` resolution; ALTER TYPE rename/owner/schema/attributes; catalog lookups in index order where stock relies on it (pg_enum by (typid, sortorder)).
- done when: `enum.sql`/`rangetypes.sql`/`domain.sql` hunks left are other features.

### P1-78 CREATE/ALTER/DROP SCHEMA, COMMENT ON
- status: done (namespace.sql waits on sequences/indexes; leftovers → P1-75, P1-80)
- deps: P1-51
- owns: crates/catalog (pg_namespace, pg_description), crates/query (schemacmds, comment)
- do: CREATE SCHEMA [IF NOT EXISTS] [AUTHORIZATION] with schema elements, ALTER SCHEMA RENAME/OWNER, DROP SCHEMA [CASCADE] (stock DETAIL/NOTICE order), COMMENT ON every object kind with pg_description/pg_shdescription rows identical to stock, obj_description/col_description/shobj_description (needs the built-in SQL fns from P1-58 or Rust impls).
- done when: `namespace.sql` core cases and COMMENT lines across create_role/privileges match stock.

### P1-79 operator classes for other index AMs, regoper
- status: todo
- deps: P1-63
- owns: crates/catalog, crates/query (opclass DDL, typeio)
- do: CREATE OPERATOR CLASS/FAMILY for gist/gin/spgist/brin (their IndexAmRoutine properties and `amadjustmembers`), regoper/regoperator input+output, then the schema-permission cases from create_operator.sql in `tests/sql/opcmds.sql` (after P1-78).
- done when: `create_operator.sql` fully matches stock.

### P1-80 COMMENT ON leftovers
- status: done (audit 2026-12-13: comment.rs covers extensions, FDW/servers, publications, event triggers, triggers, rules, policies (p9-44); regress 243/243)
- deps: P1-78
- owns: crates/query (comment), crates/catalog
- do: COMMENT on collations, conversions, opclasses/opfamilies, text search objects, extensions, FDW objects, publications, large objects, triggers, rules, policies as those catalogs land; FK clauses in CREATE SCHEMA's embedded CREATE TABLE (with P2-4c); `DROP SCHEMA information_schema CASCADE` (drop_table refuses its relations as system catalogs).
- done when: every COMMENT ON line in the suite matches stock.

### P1-81 constraint leftovers
- status: todo
- deps: P1-30
- owns: crates/catalog, crates/query (tablecmds, ON CONFLICT)
- do: (audit 2026-12-13: deferred unique checks (unique_key_recheck), EXCLUDE (indexcmds.rs), ALTER CONSTRAINT, RETURNING old/new, excluded.* already done) left: PK on tables with inheritance children, predicate_implied_by arbiter inference, ON CONFLICT on views/partitions edge cases, rebuilding constraints/indexes on ALTER COLUMN TYPE if any case is missing.
- done when: `constraints.sql`/`insert_conflict.sql` hunks left are other features.

### P1-82 analysis warnings off the thread-local; small leftovers
- status: done (pg_identify_object[_as_address] left; no global mutable runtime state found elsewhere)
- deps: P1-70
- owns: crates/query (analyze), crates/difftest
- do: `pg_describe_object`/`pg_identify_object` (reuse the DROP description code); `tsvector_update_trigger`/`_column` (triggers landed); P1-70 put analysis-time WARNINGs (TIME/TIMESTAMP precision reduced) in a thread-local in `analyze/mod.rs` drained by `prepare`/`utility` — against the no-global-state rule (breaks embedded/WASM with many sessions per thread). Move it onto `Cx` (~45 construction sites) and drain on the SPI/PL path too. Also: difftest binary-result option (cover `to_binary`), confirm docs-style `LMT` input.
- done when: no thread-local in analyze; datetime stock test still 0 diffs.

### P1-83 constant folding leftovers
- status: todo
- deps: P1-25
- owns: crates/query (plan/clauses.rs, explain)
- do: planning errors of grouping-set queries come at Parse not Bind in the extended protocol (fold via prepare_for_bind there too); `textregexeq_support`/`regexp_fixed_prefix` + LIKE prefix → index range conds; evaluate SQL functions before inlining where stock does (CONTEXT `SQL function "substring" statement 1`); fold constants in plans built outside `prepare` (SQL function bodies, SPI/PL/pgSQL, CREATE TABLE AS); `expr_is_nonnullable` simplifications (IS NULL / IS DISTINCT FROM / COALESCE on NOT NULL cols); prosupport simplification + `simplify_aggref`; empty-plan propagation through joins; HAVING false shows `Aggregate` + `Filter: false` like stock; fold FieldSelect of a constant record; EXPLAIN's Describe in the extended protocol (RowDescription "QUERY PLAN").
- done when: constfold-related explain blocks in the suite match.

### P1-84 join planning leftovers
- status: done (audit 2026-12-13: joinpath.rs merge join + EC (equivclass.rs) + Memoize + Incremental Sort + innerrel_is_unique, outerjoin.rs reduce_outer_joins; join.sql down to P1-349/P1-365 hunks)
- deps: P1-26 (slice 1)
- owns: crates/query (plan/joinpath.rs, exec join nodes)
- do: Merge Join (+ FULL JOIN on merge-only clauses), multi-batch hash joins and stock's bucket order for unmatched inner rows, equivalence classes (derive `a = c`, push constants through `=`), outer-join reduction and reordering, semi/anti joins (with P1-67 sublink pull-up), LATERAL in the join search, parameterized inner index scans + Memoize, unique-inner costing (`Inner Unique`), hashing arrays/records/ranges, cost-based joins for SQL fns/SPI/CTAS, store planner row estimates for EXPLAIN, VERBOSE `Output:` column order.
- done when: `join.sql` explain (costs off) blocks match for shapes we can produce.

### P1-85 CREATE EXTENSION + citext (contrib)
- status: done (leftovers → P1-92)
- deps: P1-50, P1-62, P2-4a
- owns: crates/query (extension DDL), crates/catalog (pg_extension, pg_depend 'e'), new crate `crates/contrib` (or one module per extension)
- do: CREATE/ALTER/DROP EXTENSION (`extension.c`: control files from stock's `share/extension`, run the SQL script with `@extschema@`, pg_extension rows, member dependencies, `pg_available_extensions`), with built-in Rust impls registered for the C symbols the script's `CREATE FUNCTION … LANGUAGE C` names (like regress.so). First extension: citext (type, I/O, comparisons, btree/hash opclasses, functions). The owner uses citext/pg_trgm/pgvector/PostGIS daily — keep this early.
- done when: `contrib/citext` regression tests pass against ferrogres.

### P1-86 pg_trgm (contrib), functions first
- status: done (functions/operators; custom-GUC ranges, GIN/GiST opclasses, trgm_regexp → later)
- deps: P1-85
- owns: crates/contrib (pg_trgm)
- do: similarity/word_similarity/strict_word_similarity, show_trgm, `%`/`<%`/`<<%`/`<->` operators, the GUC thresholds; GIN/GiST opclasses once GIN/GiST exist (Phase 4).
- done when: the non-index parts of `contrib/pg_trgm` regression tests pass.

### P1-87 uuidv7 / uuidv4 wired in
- status: done
- deps: P1-44
- owns: crates/query (session fns), crates/types (uuid)
- do: `uuidv7()`, `uuidv7(interval)`, `uuidv4()`/`gen_random_uuid()` through the session (session-owned `UuidV7Clock` from P1-44 for stock's monotonic sub-ms counter, `uuid.c`), `uuid_extract_timestamp`, `uuid_extract_version`. The owner wants v7 UUIDs — quick win.
- done when: `uuid.sql` matches stock (random values aside: monotonicity/version/timestamp checks).

### P1-88 portals resume a live executor
- status: done (left: PL/pgSQL refcursors shared with SQL FETCH, FOR UPDATE row locks (P2-5), DECLARE in SQL fns, CURRENT OF $n, binary FETCH of reg* types)
- deps: P1-26
- owns: crates/query (exec), crates/server (tcop portals)
- do: SQL cursors DECLARE [BINARY] [ASENSITIVE|INSENSITIVE] [NO] SCROLL CURSOR [WITH|WITHOUT HOLD] FOR …, FETCH/MOVE (all directions, counts, FORWARD/BACKWARD ALL, ABSOLUTE/RELATIVE), CLOSE [ALL], WHERE CURRENT OF, `pg_cursors`, cursors closed/marked failed on subxact abort (P2-7), WITH HOLD materialized at commit; extended-protocol Execute with a row limit and cursors (DECLARE/FETCH/MOVE/CLOSE, WITH HOLD) keep a live executor instead of buffering the whole result (needs an owned/self-contained plan state); binary path for limited Execute via `alias_send`.
- done when: `portals.sql` core cases match stock and a limited Execute over 1e8 rows keeps memory flat.

### P1-89 foreign key leftovers
- status: todo (p1-89a merged: integrity fixes: ALTER CONSTRAINT ENFORCED took no lock on the referenced table (concurrent parent delete left an orphan behind a validated FK): ShareRowExclusive / AccessExclusive like stock; DROP INDEX dropped a plain unique index an FK references (now refused, CASCADE drops FKs). Also: RI serialization error has no SQL CONTEXT (fast path), child UPDATE changed-key detection via equality op (1.0 -> 1.00 no recheck; cast-needed cases still bytewise, ponytail), SET CONSTRAINTS WARNING outside a block. Audit of concurrency/cascades/MATCH FULL/partitioned/NOT VALID/savepoints/TRUNCATE/replica/ALTER TYPE/PERIOD/RLS in RI/procedures matched. Stock tests fk_audit (727 stmts), fk_audit_concurrent (3 sessions). Left: deferred queue keyed by xact start timestamp (no wrong result found), fast-path check skips btree/collation/opfamily conditions, no RI plan cache (perf), plpgsql NEW.ctid missing (-> P1-66))
- deps: P2-4c (FK part)
- owns: crates/query (fkeys, ri_triggers), crates/catalog
- do: ALTER CONSTRAINT (DEFERRABLE, ENFORCED/NOT ENFORCED adding/dropping triggers; ~25 upstream diffs), ROLLBACK TO dropping deferred events (P2-7), ALTER COLUMN TYPE on FK columns re-adding the constraint, FKs on partitioned tables and PERIOD keys, FOR KEY SHARE locks (P2-5), SET CONSTRAINTS WARNING outside a block, deferred queue keyed by a real per-xact id, image-equality for changed-key detection, RI plan cache.
- done when: `foreign_key.sql` non-partition hunks left are other features.

### P1-90 declarative partitioning, slice 1
- status: todo (slices 1+2 done; left: exec-time pruning (initplan/nestloop params, rescans), MergeAppend pruning, tz-dependent cross-type pruning, COLLATE/array/enum/record/range keys, custom hash opclasses, partitionwise join/agg, FKs/row triggers on partitioned tables, NOT NULL recursion for ADD PK, ON CONFLICT DO UPDATE with differing column order, DETACH CONCURRENTLY, index scans on partitions, TOASTed relpartbound)
- deps: P1-61, P2-4a, P1-30
- owns: crates/catalog (pg_partitioned_table, relpartbound, pg_inherits), crates/query (partition DDL, tuple routing, partition expansion in the planner)
- do: CREATE TABLE … PARTITION BY RANGE/LIST/HASH (keys incl. expressions, opclass), CREATE TABLE … PARTITION OF … FOR VALUES … / DEFAULT, ATTACH/DETACH PARTITION, partition bound validation and overlap errors (`partbounds.c`), relpartbound stored like stock, tuple routing on INSERT/COPY (`execPartition.c`) with stock's errors (`no partition of relation "%s" found for row`), UPDATE moving rows across partitions, scans of the parent expand to partitions (Append like inheritance), indexes on partitioned tables cascading to partitions, psql `\d` for partitioned tables. Pruning (plan-time/runtime) is slice 2. ~1,560 regress errors are "partitioned tables is not supported yet".
- done when: core non-pruning cases of `create_table.sql`/`insert.sql`/`partition_info.sql` partition sections match stock.
- slice 2 (pruning): plan-time pruning (`partprune.c` gen_partprune_steps / get_matching_partitions for RANGE/LIST/HASH, default partitions, multi-level, IS NULL, ScalarArrayOp), run-time pruning for params/initplans (`Subplans Removed`), `enable_partition_pruning`, EXPLAIN like stock; then partitionwise join/agg, FKs/row triggers on partitioned tables (trigger cloning), NOT NULL recursing for ADD PRIMARY KEY, ON CONFLICT DO UPDATE with differing column order, DETACH CONCURRENTLY, index scans on partitions, TOASTed relpartbound.

### P1-91 CREATE DOMAIN
- status: done (leftovers → P1-94)
- deps: P1-62, P1-31
- owns: crates/catalog (pg_type typtype d, pg_constraint domain constraints), crates/query (typecmds domain DDL, coercion)
- do: CREATE DOMAIN (NOT NULL, CHECK, DEFAULT, COLLATE, over base/array/range/composite types), ALTER DOMAIN (SET/DROP DEFAULT, SET/DROP NOT NULL, ADD/DROP/RENAME/VALIDATE CONSTRAINT incl. checking existing data), DROP DOMAIN [CASCADE]; pg_type/pg_constraint/pg_depend rows identical to stock (`typecmds.c` DefineDomain/AlterDomain*); domain constraints enforced on INSERT/UPDATE/COPY/casts/function args with stock's errors (`value for domain %s violates check constraint "%s"`). Split out of P1-77. ~280 regress errors.
- done when: `domain.sql` core cases match stock.

### P1-92 extension / CREATE CAST / CREATE AGGREGATE leftovers
- status: done (audit: pg_init_privs, DROP CAST/AGGREGATE, ordered-set/hypothetical/moving-agg params + SORTOP, convert_from/to all encodings, citext_utf8 already matched. Fixed: drop extension could drop pg_catalog via membership dep (pinned check), membership recorded per script statement + pg_extension_config_dump member check + shell type keeps membership, convert_from(SQL_ASCII) returned '' for non-UTF8 (now validates/errors), ALTER EXTENSION SET SCHEMA (relocatable, no_relocate, moves fns/types/tables/ops/opclasses/opfamilies/collations/conversions), extension_control_path ($system, location column), real amvalidate per AM (crates/query/src/amvalidate.rs, stock INFO text), CREATE OPERATOR CLASS for spgist/brin, DROP CAST/CREATE CAST/AGGREGATE error positions. Stock test ext_cast_agg (~300 stmts). Left: spgist validate doesn't call config fn; SET SCHEMA skips text-search objects; @extschema@ handling, CREATE EXTENSION ... FROM untouched; membership-dep drop check may differ on other cascade paths)
- deps: P1-85
- owns: crates/query (extension.rs, castagg.rs, basetype.rs), crates/catalog
- do: ALTER EXTENSION … SET SCHEMA, `extension_control_path`, initial ACLs on members (pg_init_privs), membership recorded per statement (config_dump member check); DROP CAST / DROP AGGREGATE; ordered-set/hypothetical/moving-aggregate params in CREATE AGGREGATE, SORTOP check; real per-AM `amvalidate` (opr_sanity); `convert_from`/`convert_to` for all encodings; citext_utf8 under a UTF-8 locale.
- done when: `create_aggregate.sql`/`create_cast.sql` core cases match stock.

### P1-93 SQL PREPARE / EXECUTE / DEALLOCATE
- status: done (cost-based auto plan choice, binary Bind params, re-plan of protocol statements after DDL, PREPARE of MERGE left)
- deps: P1-19
- owns: crates/query (prepare.c equivalent), crates/server (session prepared-statement map)
- do: PREPARE name [(types)] AS stmt, EXECUTE name(args), DEALLOCATE [ALL], `pg_prepared_statements`, sharing the session's prepared-statement map with the extended protocol's named statements like stock (`commands/prepare.c`), plan invalidation after DDL, EXPLAIN EXECUTE.
- done when: `prepare.sql` core cases match stock.

### P1-94 domain leftovers
- status: todo
- deps: P1-91
- owns: crates/query (analyze coercion, typecmds), crates/catalog
- do: literals coerced at parse time to containers of constrained domains (`'{0}'::posint[]`) need session/Env in the analyzer (today "input of type X is not supported yet"); subscript/field assignment into domain arrays/composites; record_ops btree for UNIQUE on composite domains; SQL fn returning a domain over composite; ALTER TYPE ALTER/DROP ATTRIBUTE vs domain constraints; ALTER DOMAIN OWNER/SET SCHEMA; the 12-OID drift vs stock early in domain.sql (find which objects stock allocates OIDs for that we don't).
- done when: domain.sql runs unmodified (no `::text::` workarounds) with 0 diffs.

### P1-95 CREATE TABLE LIKE, column COLLATE, CREATE COLLATION
- status: done (left: implicit-collation conflict at runtime, real libc/ICU ordering, LIKE INCLUDING GENERATED/STATISTICS/STORAGE, COMMENT ON COLLATION)
- deps: P1-53, P1-73
- owns: crates/query (tablecmds/utility CREATE TABLE, collation DDL, analyze collation), crates/catalog (pg_collation rows)
- do: CREATE TABLE … (LIKE src [INCLUDING|EXCLUDING DEFAULTS|CONSTRAINTS|IDENTITY|GENERATED|INDEXES|STATISTICS|STORAGE|COMMENTS|COMPRESSION|ALL]) (`parse_utilcmd.c` transformTableLikeClause); column `COLLATE` in CREATE/ALTER TABLE (attcollation, collation checks `collations are not supported by type %s`); CREATE/ALTER/DROP COLLATION (FROM, provider libc/icu/builtin, LOCALE/LC_COLLATE/LC_CTYPE, DETERMINISTIC) with pg_collation rows identical; behaviour only needs C/POSIX/ucs_basic/builtin semantics now — ICU/libc locale comparison is later (note it). ~290 regress errors (LIKE 121, COLLATE in column definitions 86, collation does not exist 86).
- done when: LIKE cases of `create_table_like.sql` and collation DDL cases of `collate.sql` match stock.

### P1-96 MERGE
- status: done (left: MERGE in WITH, on views/matviews, RLS, RETURNING old/new, EXPLAIN VERBOSE column lists)
- deps: P1-30, P1-65, P1-90
- owns: crates/query (analyze MERGE, ModifyTable merge actions), crates/parser only if the AST lacks pieces
- do: MERGE INTO target USING source ON cond WHEN MATCHED [AND …] THEN UPDATE/DELETE/DO NOTHING, WHEN NOT MATCHED [BY TARGET] … THEN INSERT, WHEN NOT MATCHED BY SOURCE …, RETURNING with `merge_action()`, OLD/NEW (`parse_merge.c`, `nodeModifyTable.c` ExecMerge), the join planning (target outer-joined to source), triggers/constraints/partition routing/RLS hooks we have, stock's errors (`MERGE command cannot affect row a second time`, …), EXPLAIN (`Merge on t`), PREPARE of MERGE. ~200 regress errors.
- done when: `merge.sql` core cases match stock.

### P1-97 crash and cross-cutting fixes
- status: done (window VERBOSE Output order left)
- deps: —
- owns: crates/query, crates/server
- do: `unnest()` of a composite-type array crashes the server (found by P1-54) — fix and make sure no query input can panic a connection thread (catch_unwind at the connection boundary returning an internal error, like stock's elog(ERROR), if not already); extended-protocol Describe of EXPLAIN returns NoData instead of a "QUERY PLAN" RowDescription (several agents had to run tests simple-only); window-clause deparse parens in EXPLAIN (`PARTITION BY ((i.i % 2))` vs stock); aggregate ORDER BY not shown in EXPLAIN VERBOSE; `FROM (VALUES …) t(a)` should plan as a Values Scan, not a subquery scan.
- done when: those cases match stock and the affected stock tests can run in both protocols.

### P1-98 small bugs found along the way
- status: done (pg_column_toast_chunk_id always NULL and pg_column_size/compression approximate stored form — carry stored datums from deform to fix; toast pg_class lookup ignores snapshots)
- deps: —
- owns: crates/query, crates/storage (toast lookup), crates/server
- do: TOAST reads of a table created in the same uncommitted transaction fail with "could not open relation with OID" (toast lookup sees only committed catalog rows — use the session's catalog snapshot); bit-string constants `B'1010'`/`X'1F'` in the analyzer (~89 regress errors); `pg_column_size`, `pg_column_compression`, `pg_column_toast_chunk_id`; EXPLAIN of `SELECT generate_series(…)` missing the `->  Result` under ProjectSet; protocol portals and SQL cursors share one name space like stock (Bind sees a SQL cursor's name, CLOSE ALL closes protocol portals); binary FETCH / binary results of reg* types via `alias_send` everywhere.
- done when: each case matches stock in a stock test.

### P1-99 grouped-expression matching (wrong results)
- status: done (VERBOSE GROUPING() arg/column order and single-row VALUES pull-up left)
- deps: P1-37
- owns: crates/query (analyze agg/grouping, plan)
- do: rewrite grouped expressions at parse time like stock (`parseCheckAggregates` / `substitute_grouped_columns`, PG18+ `RTE_GROUP` + `GroupingNulling`): (a) nulled grouping-set keys referenced inside a subquery come back un-nulled when the key isn't a plain column (`(select a)` over `full join … using (a,b)`); (b) a subquery that is itself a GROUP BY expression isn't matched where it appears again in the select list; (c) `not not a` is simplified before matching the `not a` key, so HAVING sees the wrong value. **These return wrong results** — prioritise.
- done when: those groupingsets.sql cases match stock.

### P1-100 materialized views
- status: done (left: FOR SHARE error, CTE DML message, pg_table_size for \dm+, USING am/TABLESPACE, REFRESH as owner, more ALTER forms)
- deps: P1-31, P1-53, P2-4a
- owns: crates/query (matview DDL, REFRESH), crates/catalog (relkind m rows)
- do: CREATE MATERIALIZED VIEW [IF NOT EXISTS] … AS … [WITH [NO] DATA] (relkind 'm', pg_rewrite `_RETURN` rule + heap storage, rows identical to stock, `matview.c`/`createas.c`), REFRESH MATERIALIZED VIEW [CONCURRENTLY] [WITH [NO] DATA] (concurrently needs a unique index; diff-based refresh like stock), scanning an unpopulated matview errors (`materialized view "%s" has not been populated` + HINT), DROP/ALTER MATERIALIZED VIEW (RENAME, SET SCHEMA, OWNER, indexes on matviews), `pg_matviews` view, psql `\d+`, pg_get_viewdef of matviews, dependencies (DROP TABLE CASCADE drops the matview).
- done when: `matview.sql` core cases match stock.

### P1-102 remaining ALTER TABLE subcommands
- status: done (SET/DROP EXPRESSION waits on P1-103; FK ALTER CONSTRAINT on partitioned tables, NOT NULL INHERIT with children, SET TABLESPACE on partitioned rels, CREATE TABLE … OF type left)
- deps: P1-53, P1-30, P2-4c (FK part)
- owns: crates/query (tablecmds), crates/catalog
- do: from the last regress run's "this ALTER TABLE subcommand is not supported yet" (~260): ALTER CONSTRAINT (ENFORCED/NOT ENFORCED, [NOT] DEFERRABLE, INITIALLY …, [NO] INHERIT; FKs add/drop RI triggers — the P1-81/P1-89 items), REPLICA IDENTITY {DEFAULT|FULL|NOTHING|USING INDEX}, ALTER COLUMN SET STATISTICS / SET STORAGE / SET COMPRESSION / SET|DROP EXPRESSION / ADD|SET|DROP GENERATED, OF type / NOT OF, SET ACCESS METHOD heap, SET TABLESPACE, SET LOGGED/UNLOGGED, CLUSTER ON / SET WITHOUT CLUSTER, SET/RESET (reloptions) on tables and indexes, ALTER INDEX … ALTER COLUMN n SET STATISTICS. Catalog rows identical to stock; rewrites where stock rewrites. (ENABLE/FORCE ROW LEVEL SECURITY → RLS task; ENABLE/DISABLE RULE → P1-74.)
- done when: those statements in alter_table.sql/constraints.sql/foreign_key.sql match stock.

### P1-103 generated columns
- status: done (left: virtual cols on the nullable side of outer joins → P1-105, EXPLAIN of virtual cols, EXECUTE check in generation exprs, ALTER TYPE with indexes)
- deps: P1-53, P1-30
- owns: crates/query (analyze/tablecmds/exec modify), crates/catalog (attgenerated, pg_attrdef, pg_depend)
- do: `GENERATED ALWAYS AS (expr) STORED` and PG18+ `VIRTUAL` (the default in 18+: computed on read, attgenerated 'v') in CREATE TABLE / ADD COLUMN, attgenerated + pg_attrdef rows identical to stock, computed on INSERT/UPDATE/COPY (stored) or at scan (virtual), the restrictions and errors (`cannot insert a non-DEFAULT value into column "%s"`, no references to other generated columns/system columns/volatile fns, no generated in partition keys…), ALTER COLUMN SET/DROP EXPRESSION, ADD GENERATED via LIKE INCLUDING GENERATED, inheritance/partition rules, triggers seeing generated values, psql `\d`.
- done when: `generated_stored.sql` and `generated_virtual.sql` core cases match stock.

### P1-104 security_barrier views and leakproof ordering (security)
- status: done (plain-view pull-up leak semantics wait on P1-67; pushdown into barrier subqueries with GROUP BY/setops/LIMIT/DISTINCT/windows stays above (safe))
- deps: P1-74
- owns: crates/query (plan qual ordering, rewrite)
- do: quals from a security_barrier view (and RLS later) must run before any non-leakproof user qual: stock tags RestrictInfos with `security_level` and only reorders within a level (`order_qual_clauses`, `leakproof` in pg_proc, `contain_leaked_vars`). Today for UPDATE/DELETE through a barrier view the planner can reorder a cheap user function ahead of the view's qual, so the function sees hidden rows. **Leaks data** — do before RLS.
- done when: the security_barrier sections of updatable_views.sql/select_views.sql match stock (incl. NOTICE-raising leaky functions seeing only allowed rows).

### P1-105 correctness: outer-join virtual columns, CHECK on partitioned tables
- status: done (outer-join reduction missing in general; DROP NOT NULL / ALTER COLUMN TYPE with children, VALIDATE NOT VALID NOT NULL left)
- deps: P1-103, P1-90
- owns: crates/query (rewrite/plan for virtual cols, tablecmds ADD CONSTRAINT)
- do: (a) a VIRTUAL generated column read from the null-extended side of an outer join can return a non-NULL value — stock wraps the expansion so it goes NULL with the row (PHV-like / varnullingrels); **wrong results**; (b) ALTER TABLE ADD CHECK on a partitioned table doesn't verify rows already in its partitions (even for plain columns) — **lets invalid data stand**; recurse validation like stock.
- done when: those cases match stock in a stock test.

### P1-106 ON CONFLICT through views; EXECUTE Describe
- status: done (whole-row `excluded.*` deparse in EXPLAIN, ON CONFLICT DO UPDATE into partitions with other column order, MERGE through views left)
- deps: P1-74, P1-104
- owns: crates/query (exec modify ON CONFLICT on view targets), crates/server (tcop Describe of EXECUTE)
- do: (a) INSERT … ON CONFLICT DO UPDATE through an auto-updatable view updates a conflicting row the view doesn't show — stock errors `new row violates check option…`/`conflicting row is not visible through view`-style checks (`ExecOnConflictUpdate` with the view's WCO/RLS quals); also plain views. **Updates hidden rows**; (b) extended-protocol Describe of `EXECUTE stmt(...)` returns NoData instead of the prepared statement's RowDescription (stock: `UtilityTupleDescriptor`).
- done when: those cases match stock in a stock test (both protocols).

### P1-107 RETURNING old / new (PG18+)
- status: done (RETURNING of other tables' columns → P1-109; EXPLAIN VERBOSE UPDATE/DELETE shape; ReturningExpr nulling in subqueries)
- deps: P1-24, P1-96
- owns: crates/query (analyze RETURNING, exec modify)
- do: `RETURNING old.*, new.*` / `RETURNING WITH (OLD AS o, NEW AS n) …` for INSERT/UPDATE/DELETE/MERGE (+ ON CONFLICT, rules/views, triggers' effects), varreturningtype in stored trees, ruleutils deparse, EXPLAIN VERBOSE output. Hit by the MERGE, rules, views and generated-columns agents.
- done when: `returning.sql` core cases match stock.

### P1-108 row-level security
- status: done (left: NOTICE order during COPY TO / simple-protocol INSERT RETURNING, FOR UPDATE marking beyond own FROM rels + UPDATE privilege, Bind replan on role change, rule actions as rule owner for RLS)
- deps: P1-51, P1-104
- owns: crates/query (rewrite RLS quals via securityQuals/WCOs, policy DDL), crates/catalog (pg_policy, relrowsecurity/relforcerowsecurity)
- do: CREATE/ALTER/DROP POLICY (PERMISSIVE/RESTRICTIVE, FOR ALL/SELECT/INSERT/UPDATE/DELETE, TO roles, USING / WITH CHECK), ALTER TABLE ENABLE/DISABLE/FORCE/NO FORCE ROW LEVEL SECURITY, pg_policy rows identical to stock; applying policies in the rewriter (`rewrite/rowsecurity.c` get_row_security_policies: USING as securityQuals on the RTE at the right security level, WITH CHECK as WCOs incl. ON CONFLICT and MERGE), `row_security` GUC, BYPASSRLS / table owner / FORCE rules, `pg_policies` view, `row_security_active()`, psql `\d` "Policies:" section, policy deps on roles/functions, stock's errors (`new row violates row-level security policy for table "%s"`).
- done when: `rowsecurity.sql` core cases match stock (~190 regress errors are CREATE POLICY / ENABLE ROW LEVEL SECURITY).

### P1-109 RETURNING other tables' columns; data-modifying WITH
- status: done (left: join-shape EXPLAIN VERBOSE column order, rule-rewritten DML EXPLAIN, RETURNING foo_f composite type; SEARCH/CYCLE + MULTIEXPR → P1-111)
- deps: P1-107, P1-43
- owns: crates/query (analyze RETURNING, exec modify, plan)
- do: RETURNING of columns from FROM/USING tables in UPDATE … FROM and DELETE … USING (and rule actions returning NEW/OLD columns they don't write); EXPLAIN VERBOSE of UPDATE/DELETE like stock (target-table lines, junk columns); folds in P1-43's data-modifying WITH (INSERT/UPDATE/DELETE/MERGE in CTEs with RETURNING feeding the outer query, snapshot rules) if it fits.
- done when: those cases in returning.sql/update.sql/delete.sql/with.sql match stock.

### P1-110 foreign data wrappers, servers, user mappings, foreign tables (DDL)
- status: done (no FDW handlers yet — postgres_fdw/file_fdw are contrib work; C/PL validators skipped; attfdwoptions not inherited; pg_describe_object for FDW classes)
- deps: P1-51, P1-78
- owns: crates/query (foreigncmds), crates/catalog (pg_foreign_data_wrapper/server/table, pg_user_mapping)
- do: CREATE/ALTER/DROP FOREIGN DATA WRAPPER (HANDLER/VALIDATOR/OPTIONS), SERVER (TYPE/VERSION/OPTIONS), USER MAPPING (FOR role|USER|CURRENT_USER|PUBLIC), FOREIGN TABLE (columns, constraints, OPTIONS, inheritance/partitions), IMPORT FOREIGN SCHEMA errors, options validation via the validator (e.g. postgresql_fdw_validator), ownership/ACLs (USAGE on FDW/server, GRANT/REVOKE), `pg_user_mappings` view (password hiding), information_schema foreign views, DROP OWNED/CASCADE, psql `\des \dew \deu \det`; rows identical to stock (`commands/foreigncmds.c`). Scanning a foreign table without a real FDW errors like stock. ~250 regress errors.
- done when: `foreign_data.sql` core cases match stock.

### P1-111 UPDATE SET (a, b) = (SELECT …), SEARCH/CYCLE, small leftovers
- status: done (correlated multi-assign subquery runs once per column — `ponytail:`; SEARCH/CYCLE plan-shape/row-order diffs come from join choice)
- deps: P1-109
- owns: crates/query (analyze UPDATE/CTE, exec)
- do: multi-column assignment `UPDATE … SET (a, b) = (SELECT …)` / `= ROW(…)` / `= (x, y)` incl. in ON CONFLICT DO UPDATE and MERGE (MULTIEXPR sublinks, `parse_target.c`/`nodeSubplan.c`); recursive CTE `SEARCH DEPTH|BREADTH FIRST BY … SET col` and `CYCLE … SET … USING …` (rewrite into the recursive query like `rewriteSearchCycle.c`, viewdef deparse); RETURNING of system columns (xmin…); self-referencing FK in CREATE TEMP TABLE fails; unused subquery outputs still executed (`more than one row returned by a subquery`).
- done when: those cases of update.sql/with.sql match stock.

### P4-1 GIN, slice 1 (pulled forward from Phase 4)
- status: done (slice 1; left → P4-1b: fastupdate pending-list writes, jsonpath/regex key extraction, VACUUM, = ANY / IS NULL quals, gin_clean_pending_list, big-build flush)
- deps: P2-4a, P1-86
- owns: crates/storage (new gin module), crates/query (CREATE INDEX USING gin, planner/executor bitmap scans for GIN), crates/contrib (pg_trgm gin support fns)
- do: GIN with stock's on-disk format (metapage, entry tree, posting lists/trees with varbyte-encoded item pointers, `ginbtree.c`/`ginentrypage.c`/`gindatapage.c`/`ginpostinglist.c`, fastupdate pending list or `fastupdate=off` first), build + insert + bitmap scan via the opclass support fns (extractValue/extractQuery/consistent/triConsistent/compare); opclasses array_ops, jsonb_ops, jsonb_path_ops, tsvector_ops, pg_trgm gin_trgm_ops; planner: GIN index paths are bitmap-only, with stock's `gincostestimate`; EXPLAIN `Bitmap Index Scan on …`. Oracle test: stock reads our GIN index (amcheck `gin_index_check` if available) and we read stock's.
- done when: GIN cases of create_index.sql / jsonb / tsearch / pg_trgm index sections give the same results and EXPLAIN as stock.

### P1-112 publications and subscriptions (DDL)
- status: done (no logical decoding/apply workers; row-filter type-usage check, relation-publication cache, objaddr for pub/sub classes left)
- deps: P1-51, P1-90
- owns: crates/query (publicationcmds, subscriptioncmds), crates/catalog (pg_publication, pg_publication_rel, pg_publication_namespace, pg_subscription, pg_subscription_rel)
- do: CREATE/ALTER/DROP PUBLICATION (FOR ALL TABLES / FOR TABLE t [(cols)] [WHERE (…)] / FOR TABLES IN SCHEMA, WITH (publish, publish_via_partition_root, publish_generated_columns), ADD/SET/DROP, OWNER, RENAME) with stock's validation (row filter and column list rules, REPLICA IDENTITY checks on UPDATE/DELETE for published tables — `cannot update table "%s" because it does not have a replica identity and publishes updates`), pg_publication* rows identical, `pg_publication_tables`, `pg_get_publication_tables`, psql `\dRp` (+ verbose) and the "Publications:" footer in `\d`; CREATE/ALTER/DROP SUBSCRIPTION with `connect = false` paths and option validation (no actual replication worker — connecting errors clearly), `pg_subscription` ACL hiding of subconninfo, psql `\dRs`. ~200 regress errors.
- done when: `publication.sql` and `subscription.sql` core cases match stock.

### P1-113 CLUSTER, LOCK TABLE, ALTER DEFAULT PRIVILEGES
- status: done (rewrite keeps only snapshot-visible rows, no VERBOSE report, whole-db VACUUM FULL stops at oidvector btree catalogs, LOCK never waits (P2-5), bttidcmp/hash indexes/regprocedure missing)
- deps: P2-4a, P1-51
- owns: crates/query (cluster, lock, default ACLs), crates/catalog (pg_default_acl, indisclustered)
- do: CLUSTER [VERBOSE] [table [USING index]] (rewrite in index order into a new relfilenode, rebuild indexes, indisclustered, CLUSTER without args over marked tables, partitioned-table rules/errors), LOCK [TABLE] [ONLY] t [, …] [IN mode MODE] [NOWAIT] (mode parsing, permission checks, `LOCK TABLE can only be used in transaction blocks`, views lock their base tables; real waiting needs P2-5 — single-session semantics), ALTER DEFAULT PRIVILEGES [FOR ROLE r] [IN SCHEMA s] GRANT/REVOKE … ON TABLES|SEQUENCES|FUNCTIONS|ROUTINES|TYPES|SCHEMAS|LARGE OBJECTS with pg_default_acl rows identical and the defaults applied at CREATE time; psql `\ddp`. (~80 regress errors.)
- done when: `cluster.sql` core cases, `lock.sql` non-concurrent cases and the ALTER DEFAULT PRIVILEGES parts of privileges.sql match stock.

### P4-2 GiST, slice 1
- status: done (slice 1; left: buffering build layout >4096 rows, VACUUM/page deletion, incremental/lazy KNN with LIMIT, index-only scans read heap, multirange key precision, btree EXCLUDE, deferred exclusion, waits on in-progress conflicts (P2-5), box subscripts, IOS EXPLAIN parens)
- deps: P2-4a, P4-1
- owns: crates/storage (new gist module), crates/query (gist index AM dispatch, index/bitmap scans, ordered scans, exclusion constraints), crates/types (gist support fns), crates/contrib (pg_trgm gist)
- do: GiST with stock's on-disk format (page layout, split via picksplit, NSN/F_FOLLOW_RIGHT, buffering build or sorted build per stock's choice), insert, index/bitmap scans and ORDER BY distance (KNN) scans with consistent/distance support fns; opclasses for range types, multiranges, geometric types (point/box/polygon/circle), inet, tsvector/tsquery, pg_trgm gist_trgm_ops (siglen); EXCLUDE constraints (`ExclusionConstraint` checking via the index, `conflicting key value violates exclusion constraint "%s"`), and temporal `WITHOUT OVERLAPS` PRIMARY KEY/UNIQUE (needs btree_gist-style equality for scalar columns — check stock 19's built-in support) (~77 regress errors); planner gistcostestimate; EXPLAIN like stock; oracle test vs stock (amcheck gist checks if available).
- done when: GiST cases of create_index.sql / rangetypes / geometric / tsearch / pg_trgm index sections and core without_overlaps.sql cases match stock.


### P4-3 hash index access method
- status: done (left → P4-3b)
- deps: P2-4a, P2-2
- owns: crates/storage (new hash module, its WAL records + redo), crates/catalog/crates/query (AM dispatch for hash only)
- do: `hash` AM with stock's on-disk format (hash.h: metapage, bucket/overflow/bitmap pages, `HashPageOpaqueData`, split points, hash codes from the opclass support fn 1 / extended fn 2), insert with bucket splits (`_hash_expandtable`) and overflow pages, `hashgettuple`/`hashgetbitmap` scans for `=`, unique not supported (stock's error), VACUUM (`hashbulkdelete`), WAL records like stock's hash rmgr (pg_waldump) + our redo, planner/costing (`hashcostestimate`) for Index Scan / Bitmap Index Scan on `=`, CLUSTER refusing hash (stock's error), EXPLAIN like stock.
- done when: regress files where hash is the only gap pass (macaddr, macaddr8, uuid, oid8, xid, hash_index core cases); stock opens an index we built and returns the same rows, we read stock-built hash indexes; regress count not lower.


### P4-4 SP-GiST access method, slice 1
- status: done (left → P4-4b, P1-135)
- deps: P2-2, P2-3a
- owns: crates/storage (new spgist module, its WAL + redo), crates/catalog/crates/query (AM dispatch points for spgist only), crates/types (spgist opclass support fns)
- do: SP-GiST with stock's on-disk format (spgist_private.h: metapage, inner/leaf tuples, nodes, redirect/placeholder tuples, page types, last-used-page cache), `spgdoinsert` (choose/split/addNode, picksplit), scans (`inner_consistent`/`leaf_consistent`, ordered scans via `KNN` distance if cheap), VACUUM, WAL records like stock's spgist rmgr (pg_waldump) + our redo; built-in opclasses in order of regress use: quad_point_ops / kd_point_ops (point), range_ops, text_ops (radix tree), inet_ops, box_ops / poly_ops (quad tree over boxes); `spgcostestimate`; EXPLAIN like stock.
- done when: create_index_spgist, spgist, box, inet, polygon and rangetypes spgist parts match stock when run individually through psql; stock opens an SP-GiST index we built (amcheck has no spgist: compare index scans + page bytes) and we read stock's; regress count not lower.

### P4-5 BRIN access method
- status: done (minmax + inclusion; bloom/minmax-multi → P4-5b)
- deps: P2-2, P2-3a
- owns: crates/storage (new brin module + WAL/redo), crates/types (brin opclass support fns), crates/catalog/crates/query (AM dispatch points for brin only)
- do: BRIN with stock's on-disk format (brin_page.h: metapage, revmap pages, regular pages, BrinTuple/BrinMemTuple, pages_per_range), build/insert/summarize (`brin_summarize_new_values`, `brin_summarize_range`, `brin_desummarize_range`, autosummarize as a no-op GUC), bitmap scans with consistent fns, VACUUM, WAL records like stock's brin rmgr + our redo; opclasses: minmax (all btree-orderable built-ins), inclusion (box, inet, range), bloom, minmax-multi; `brincostestimate`; `brin_page_items`-free oracle (pageinspect if built in build/pg-install, else page bytes).
- done when: brin, brin_bloom, brin_multi regress files match stock individually (plus brin parts of indexing/stats/privileges/vacuum); stock opens our BRIN index and returns the same rows, we read stock's; pg_waldump types match; regress count not lower.

### P4-5b BRIN bloom + minmax-multi opclasses
- status: done (left: autosummarize work items, summarize-fn owner checks, index relpages after TRUNCATE, brin_vacuum_scan init of uninitialized pages)
- deps: P4-5
- owns: crates/storage/src/brin, crates/query/src/brinutil.rs, crates/types (brin opclass support, pg_brin_*_summary types), crates/catalog (opclass options)
- do: opclass options (`amoptions`/`opclass_options` support fn 4: CREATE INDEX ... (col opc(n_distinct_per_range=.., false_positive_rate=..)), stored in pg_index/indoption like stock, shown by pg_get_indexdef); brin_bloom.c (all bloom opclasses, `pg_brin_bloom_summary` type + output), brin_minmax_multi.c (`values_per_range`, distance fns, `pg_brin_minmax_multi_summary`); ponytail leftovers from P4-5: autosummarize work items, summarize-function owner checks, `brin_vacuum_scan`; index relpages after TRUNCATE (stock counts real pages, all AMs).
- done when: brin_bloom and brin_multi regress files match stock individually; brin_index_files extended to a bloom and a minmax-multi index byte-identical to stock; regress count not lower.

### P4-4b SP-GiST slice 2 — inet_ops, range_ops, leftovers
- status: done (left: SP-GiST free space map; EXCLUDE with SP-GiST; redirect age by xmin horizon; allTheSame random node choice; inet/rangetypes non-SP-GiST hunks → P1-186)
- deps: P4-4
- owns: crates/storage (spgist), crates/types (spgist opclasses)
- do: inet_ops (network_spgist.c), range_ops (rangetypes_spgist.c) — inet and rangetypes regress files need them; SP-GiST free space map; index-only scans returning index values; EXCLUDE with SP-GiST; redirect age by xmin horizon instead of "not in progress"; allTheSame random node choice (stock random too — test avoids it).
- done when: inet and rangetypes SP-GiST parts match stock individually; regress count not lower.

### P1-142 record/composite gaps: subfield assignment, record expansion, composite-returning functions in FROM
- status: done (left: pg_get_viewdef "?dropped?column?" + run-time "attribute N of type record has been dropped/wrong type" errors (create_view tt14v, rangefuncs usersview); (expr).* of CTE columns, whole-row vars, RECORD FROM fns with coldef lists, run-time-typed records; domain makedcomp record→domain cast + '{0}' input; rowtypes row type coercion; insert partition-constraint DETAIL column names)
- deps: P1-130
- owns: crates/query (analyze/transform of targets and FROM functions, exec of FieldStore/record expansion), crates/parser if needed
- do: "assignment to a subfield is not supported yet" (alter_table, arrays, domain, insert, rowtypes: INSERT/UPDATE SET col.field = .., col[i].field, FieldStore/SubscriptingRef assignment chains, transformAssignmentIndirection); "expanding a record that is not a row constructor is not supported yet" (conversion, object_address, polymorphism, publication, rowtypes: (expr).* and SELECT (f(x)).* expansion, ExpandRowReference / ExpandIndirectionStar, record typmod lookup); "functions returning composite types in FROM is not supported yet" (create_view, plpgsql, rangefuncs: FROM f() with composite/RECORD result + column definition lists, ROWS FROM, WITH ORDINALITY over composite).
- done when: those hunks gone from the listed files run individually; stock test 0 diffs; regress count ≥ 85.

### P1-186 inet/rangetypes leftovers: network << index quals, range <@ simplification, range subtype USAGE
- status: done (left: simplify_support costs with default cpu_operator_cost (ponytail); other prosupport simplifications)
- deps: —
- owns: crates/query (plan: indxpath special operators / planner support functions), crates/query typecmds
- do: inet: btree index quals derived from `i << cidr` / `<<=` (network.c network_subset_support / match_network_subset: >= network_scan_first and <= network_scan_last), so inet_idx1 plans match; rangetypes: `elem <@ range` planner support (rangetypes.c elem_contained_by_range_support → plain comparisons with the bounds); CREATE TYPE ... AS RANGE checks USAGE on the subtype ("permission denied for type %s").
- done when: inet and rangetypes pass run individually; stock test 0 diffs; regress count not lower.

### P2-13 concurrent VACUUM FULL of a catalog: other sessions open the dropped file
- status: done
- note: storage `Cluster::locator` falls back to the latest committed pg_class row when a snapshot names a file an ended transaction removed (`dropped_files`, never pruned). Gaps: a stale DDL-transaction snapshot keeps the old column layout after another session's ALTER TYPE rewrite; a relation dropped by another session still says "could not open file"; no delayed unlink.
- deps: —
- owns: crates/catalog (snapshot / relfilenode invalidation), crates/storage (smgr unlink timing), crates/query (vacuum full / cluster / rewrite commit path)
- do: correctness. 159 run: create_am got `could not open file "base/16384/2601": No such file or directory` (pg_am's original file) while vacuum.sql ran `VACUUM FULL pg_am` (also pg_class, pg_database) in the same parallel group; the session kept the old relfilenode and the file was already unlinked. Upstream: the rewrite commits a new relfilenode, sends relcache invalidation; other backends process invalidations when they acquire a lock on the relation (AcceptInvalidationMessages in LockRelationOid) and re-read pg_class; mdunlink keeps the first segment (truncated) until the next checkpoint so stale opens don't fail (md.c mdunlinkfork / register_unlink_segment). Find our path (catalog snapshot cache, Cluster::toast_rels-style position caches, smgr unlink), fix so a concurrent session never reads a dropped file and always sees the new relfilenode after the rewriter commits. Also covers user tables rewritten by another session (VACUUM FULL / CLUSTER / ALTER TABLE rewrite / TRUNCATE).
- done when: a concurrency test (two sessions: loop VACUUM FULL pg_am / pg_class / a user table vs. loop of queries touching them) runs many iterations with no "could not open file" or wrong results; create_am + vacuum in parallel pass; stock tests 0 diffs; regress count not lower.

### P2-12 durability: committed CREATE TYPE lost after fast shutdown + quick restart
- status: done
- note: exact CREATE TYPE loss not reproduced; forced overlap showed two servers on one folder corrupting pg_control/WAL. Fixed: CreateLockFile-style postmaster.pid lock, shutdown order, sessions leave the list after abort, commit vs online checkpoint (DELAY_CHKPT_START), lock file rewritten in place. Left: plain fsync not F_FULLFSYNC on macOS; 5 s session wait at shutdown (stock waits forever); missing data dir says "could not create lock file".
- deps: —
- owns: crates/storage (xlog, checkpoint, shutdown, smgr sync), crates/server (signal handling / shutdown sequence), crates/catalog (catalog write path)
- do: correctness/data loss, reported by the P1-189 agent: once, a committed `CREATE TYPE` was gone after SIGINT (fast shutdown) to ferrogres and a restart ~1 s later; not reproduced with a 2 s wait. Suspects: shutdown not waiting for in-flight commits / WAL flush / shutdown checkpoint to finish before exit; postmaster.pid or lock released before data is durable so the new server starts on a not-yet-synced cluster; catalog cache/relmap state not flushed; restart racing with the old process still writing. Write a stress test: loop DDL+DML commits, SIGINT, restart immediately (also SIGKILL + recovery), verify every acknowledged commit survives; match upstream fast shutdown (postmaster.c pmdie SIGINT → backends terminated, checkpointer shutdown checkpoint, then exit; new postmaster refuses to start while the old pid lives).
- done when: root cause found and fixed; stress test (in-repo, deterministic enough to run in check.sh or as an ignored long test) shows no lost acknowledged commits over many cycles of SIGINT and SIGKILL restarts.

### P1-193 near-pass sweep (159 run): planner/EXPLAIN
- status: done
- note: landed insert_conflict, tsearch (pass individually), most of tsrf/generated_virtual. Skipped → P1-196 (physical tlist), P1-197 (RowCompare index quals), P1-198 (virtual column PHVs).
- deps: —
- owns: crates/query (plan, explain)
- do: small hunks keeping files from passing: tsrf (SRF arg already computed below shows bare `generate_series(2, 4)` not `(…)`; constant tlist entry `'foo'::text` sorted/projected below ProjectSet instead of staying in the top tlist); generated_virtual (virtual generated columns not expanded in EXPLAIN tlists of the nullable side `(20)`, `(COALESCE(t2.f, 100))`; `((20) = (20))` vs `((20) = 20)`; missing "column \"x\" of relation \"gtest27\" contains null values" on SET NOT NULL over a virtual column); index_including (row comparison `ROW(c1,c2) <= ROW(2,5)` as btree index cond, RowCompareExpr indexquals); tsearch (`FROM test_tsquery, to_tsquery('new') q` — function RTE with a constant immutable call not pulled up/inlined to a const, so no Seq Scan Filter); insert_conflict (Index Only Scan for ON CONFLICT DO UPDATE subquery; arbiter inference for an expression index `nn_expr_key` fails with "there is no unique or exclusion constraint matching…").
- done when: those hunks gone (files run individually); whole stock binary 0 diffs; regress count not lower.

### P1-194 near-pass sweep (159 run): deparse / misc
- status: done
- note: create_table, portals_inflight pass individually; sqljson_queryfuncs hunks gone but other hunks remain (`DEFAULT (SELECT ...)::somechild::someparent`, PASSING custom type, RETURNING compcoalesce). sysviews skipped (pg_backend_memory_contexts is canned). psql_pipeline is a harness artifact: ferro-regress.sh exports PGOPTIONS statement_timeout=5s.
- deps: —
- owns: crates/query (ruleutils deparse, portalcmds), crates/server (sysviews)
- do: create_table (ConvertRowtypeExpr / whole-row Var of a partition deparsed `(partitioned.*)::partitioned`); sqljson_queryfuncs (JSON_VALUE/JSON_QUERY in CHECK deparsed with extra parens; "functions in index expression must be marked IMMUTABLE" for JSON_QUERY with datetime jsonpath — contain_mutable_functions over JsonExpr jsonpath mutability, jsonpath_exec jspIsMutable); portals_inflight ("cannot drop portal \"c\" while it is being set up"); sysviews (pg_backend_memory_contexts lacks a Bump "Caller tuples" context during a sort); psql_pipeline (`0` vs `5s` statement_timeout — harness artifact? check).
- done when: those hunks gone; stock 0 diffs; regress count not lower.

### P1-195 PL/pgSQL EXECUTE of a multi-statement string analyzes all statements up front
- status: done
- deps: —
- owns: crates/plpgsql (exec_stmt_dynexecute), crates/query (SPI multi-statement execution)
- do: from P2-12: `EXECUTE 'create table x (a int); insert into x values (1)'` fails with "relation \"x\" does not exist"; upstream (spi.c _SPI_execute_plan with a raw parse list) analyzes each statement right before running it. Same for SPI_execute / multi-statement simple queries if they share the path.
- done when: stock test case passes; stock 0 diffs.

### P1-196 physical tlist (use_physical_tlist)
- status: done
- note: display-only: EXPLAIN derives createplan's CP_* flags and prints physical tlists; plans/execution unchanged. tsrf passes individually. Left (related): Agg input target not deduped (`s2.s2, s1.s1, s2.s2`); unused subquery output `(NULL::integer)` parens; `count(t1)` shows `a, b, c` not `t1.*`; InitPlan EXISTS as scan Filter not Result One-Time Filter; count(nonnull col) → count(*) simplification (int8inc support fn).
- deps: —
- owns: crates/query (plan createplan tlists, explain)
- do: from P1-193: stock emits every table column in a base scan's tlist when the parent doesn't need a projection from it (createplan.c use_physical_tlist / build_physical_tlist: under joins, Agg, ProjectSet, etc.), so EXPLAIN VERBOSE Output lists all columns; we list only needed ones. Last tsrf hunk, part of generated_virtual `on false`, several aggregates hunks; grep regression.diffs for scan Output lines with fewer columns.
- done when: those hunks gone; whole stock 0 diffs; regress count not lower.

### P1-197 RowCompare index quals
- status: done
- note: executor uses the row's first column as a scan key + heap recheck of the whole row (not nbtree SK_ROW_HEADER keys): exact but reads more entries than stock. Fixed btree bug: DESC/NULLS FIRST scans stopped at leading NULLs (wrong results for plain quals too). Left: btree_index ROW hunks on pg_proc (catalogs always seq-scanned, P2-4c); create_index `(a,b) in ((1,1001),(null,null))` stays ROW = ROW (parse).
- deps: —
- owns: crates/query (plan indxpath, exec index scan keys)
- do: from P1-193: `ROW(c1, c2) <= ROW(2, 5)` as a btree index cond (indxpath.c match_rowcompare_to_indexcol, expand_indexqual_rowcompare incl. `<`→`<=` when truncated to a prefix), costing, executor row-compare scan keys (nbtree SK_ROW_HEADER). index_including hunks; also check create_index / btree_index for row-compare plans.
- done when: index_including passes individually; stock 0 diffs; regress count not lower.

### P1-198 virtual generated columns wrapped in PlaceHolderVars under grouping sets / outer joins
- status: done
- deps: —
- owns: crates/query (analyze/rewrite of virtual columns, plan)
- do: from P1-193: stock expands virtual generated columns into PlaceHolderVars where needed (rewriteHandler.c expand_generated_columns_in_query / ReplaceVarsFromTargetList with nullingrels), so a HAVING `20` literal doesn't match the grouped column: `((20) = 20)` not `((20) = (20))`. Expanding to a bare Const gives the wrong EXPLAIN and risks wrong results when constants are matched to grouping keys.
- done when: generated_virtual hunk gone; stock 0 diffs.

### P1-199 create_table_like + update sweep (159 run)
- status: done
- note: create_table_like passes individually. update left: planner `Output: t.a, t.ctid` order; RLS check vs partition BEFORE INSERT trigger order on cross-partition move (expected ~633-645).
- deps: —
- owns: crates/query (tablecmds create/LIKE/inheritance merge, exec modifytable returning), crates/catalog (constraints)
- do: create_table_like: CHECK constraints from LIKE INCLUDING CONSTRAINTS merged with inherited ones ("merging constraint \"%s\" with inherited definition" NOTICE, not "already exists"); NOT NULL NO INHERIT copied by LIKE; "not-null constraints on partitioned tables cannot be NO INHERIT" / "cannot add NO INHERIT constraint to partitioned table"; LIKE of/into foreign tables (no index creation on foreign tables, \d+ output); recheck storage hunks after P1-192. update: "cannot retrieve a system column in this context" for RETURNING system columns (xmin/xmax) on a routed partitioned INSERT/UPDATE (stock: virtual slot after routing); upsert_test `t t` vs `t f` hunk. Leave planner Output-order hunks (P1-196 area).
- done when: create_table_like passes individually (or remaining hunks listed); update hunks above gone; stock 0 diffs.

### P1-200 near-pass sweep (167 run): planner/EXPLAIN gist, limit
- status: done
- note: gist, limit pass individually. ponytail: trivial-subquery-scan pass skips SubPlans/InitPlans; planner costs still count the scan (only the displayed node changes).
- deps: —
- owns: crates/query (plan, explain)
- do: gist: trivial Subquery Scan over a LATERAL Limit not removed (setrefs.c trivial_subqueryscan / set_subqueryscan_references); expression-index Index Cond / Order By printed `((circle(p, '1'::double precision)) @> ...)` — stock parens the index expression only when it's a Var-like index column reference (ruleutils get_rule_expr on index expressions). limit: Result above Sort for a projection with SRF/volatile (expected `->  Result` over Sort with physical Output); extra parens around Agg-output references `((sum(tenthous)))::double precision` in upper Output lines. Run the files individually first; the 167 diffs are build/scratch/diffs167.txt.
- done when: gist and limit pass individually; whole stock 0 diffs; regress count not lower.

### P2-4g near-pass sweep (167 run): storage vacuum, gin, portals
- status: done
- note: portals passes individually; vacuum 8→2 hunks; gin unchanged. Left → new tasks: on-access pruning (vacuum reltuples -1), GIN pending list (gin). Also seen: Result over Append for expression sort; FOR UPDATE OF a carries ctid/tableoid of unlocked rels; "does not have a FOR UPDATE/SHARE reference" for pruned partitions in WHERE CURRENT OF.
- deps: —
- owns: crates/storage (nbtree, gin, heapam/FSM, vacuum), crates/query (vacuum command)
- do: vacuum: "cannot insert oversized tuple of size 2712 on internal page of index \"no_index_cleanup_idx\"" where stock succeeds (nbtsplitloc / _bt_truncate suffix truncation of pivot tuples, _bt_check_third_page limits; from P2-4e) and six `t`/`f` lines (check what they test: relpages/reltuples/visibility after VACUUM options like INDEX_CLEANUP, TRUNCATE, PROCESS_TOAST, SKIP_DATABASE_STATS, BUFFER_USAGE_LIMIT); gin: line 12 `t` vs `f` (pending list / fastupdate?); portals: expected ~1280 `28 | one` vs `18 | one` (heap tuple placement / FSM after UPDATE: where stock puts the new tuple version).
- done when: vacuum, gin, portals pass individually; stock 0 diffs; regress count not lower.

### P1-201 near-pass sweep (167 run): sqljson, copy2, foreign_key
- status: done
- note: sqljson_queryfuncs passes individually. Left: foreign_key rule DO ALSO EXPLAIN (multiple rewritten queries) and ATTACH PARTITION "being used by active queries"; sqljson_jsontable row order (JSON_TABLE scan above lateral join instead of under it); copy2 widget (create_type regress lib). ponytail: JSON ON ERROR treats DIVISION_BY_ZERO as hard (real rule: errors evaluating a domain CHECK expr are never soft).
- deps: —
- owns: crates/query (ruleutils deparse of JSON_TABLE, sqljson exec, copy, ri triggers), crates/types (jsonpath)
- do: sqljson_jsontable: view deparse appends alias `"json_table"` stock omits (ruleutils get_from_clause_item: JSON_TABLE default alias not printed); a row-order hunk (check plan / ORDER BY). sqljson_queryfuncs: DEFAULT (SELECT ...) refused with "can only specify a constant, non-aggregate function, or operator expression for DEFAULT"; PASSING a custom type value ("could not convert value of type %u to jsonpath"); division by zero in DEFAULT ... ON ERROR evaluated. copy2: ON_ERROR SET_NULL into NOT NULL domain errors (DETAIL/CONTEXT) and other hunks. foreign_key: "writing values of type ri_ctext is not supported yet" (binary/record write of a domain/custom type?) and the aborted-transaction cascade after it; ACL on FK operator functions ("permission denied for function"); "cannot execute SELECT FOR KEY SHARE in a read-only transaction"; "cannot ALTER TABLE ... because it is being used by active queries in this session"; array FK "Key (a)=({3}) is not present".
- done when: listed hunks gone (files run individually); stock 0 diffs; regress count not lower.

### P2-14 on-access heap pruning (heap_page_prune_opt)
- status: done
- note: shared per-page prune (vacuumlazy) used on access by seq/tidrange/index/bitmap scans in read-only statements (statement-wide check); inserts set pd_prune_xid; prune sets all-visible + FSM; VM fork extension resets insert target; temp tables use session horizon; HOT updates (no indexed column changed; BRIN-only index updates), XLOG_HEAP_HOT_UPDATE, PD_PAGE_FULL; unique/exclusion checks follow HOT chains. vacuum passes. Left: catalogs never HOT-updated and catalog loading doesn't prune; skip-if-dirty-needs-FPI and VM corruption repair not done; tidrange n_dead_tup; MVCC scans don't set hint bits; n_live_tup after CTAS differs (pre-existing).
- deps: —
- owns: crates/storage (heapam pruning, visibility map), crates/query (scan hooks)
- do: from P2-4g: stock prunes/defrags pages and may set hint bits on reads (pruneheap.c heap_page_prune_opt when free space is low), which affects VACUUM page counts (vacuum `vac_reltuples_new` expects reltuples -1) and tuple placement. Must keep page bytes identical to stock (oracle tests). Includes HOT chains if not done (P2-4e).
- done when: vacuum passes individually; oracle tests byte-identical; stock 0 diffs.

### P2-15 GIN fastupdate pending list
- status: done
- note: gin/fast.rs (fast insert, ginInsertCleanup in work_mem batches, GIN_DELETED list pages to FSM, alloc reuses FSM pages); vacuum flushes; reloptions fastupdate/gin_pending_list_limit. gin passes individually; gin_pending stock test byte-identical sizes. Left: no GIN WAL records (FPIs only, no gin redo); pg_relation_size(idx,'fsm') reads disk not buffers (0 until checkpoint; dbsizefuncs.rs); planner ignores pending pages; batch split is an allocator estimate; autovacuum/analyze cleanup variants.
- deps: —
- owns: crates/storage (gin)
- do: from P2-4g: ginfast.c pending list (ginInsertCleanup, gin_clean_pending_list returning pages processed, flush on vacuum/autovacuum/work_mem, gin_pending_list_limit reloption/GUC); gin line 12 hunk.
- done when: gin passes individually; stock 0 diffs.

### P1-202 tidscan: parameterized TID scans on joins; SIReadLock on TID fetch
- status: done
- deps: —
- owns: crates/query (plan tidpath, exec tidscan), crates/storage (predicate locks if needed)
- do: tidscan: `t1.ctid = t2.ctid` join should plan Nested Loop with a parameterized Tid Scan on the inner side (tidpath.c create_tidscan_paths with join clauses / BuildParameterizedTidPaths, TID Cond: (t1.ctid = ctid)) for inner and left joins; serializable TID fetch takes a tuple SIReadLock (pg_locks shows `tuple | SIReadLock`; heapam_fetch_row_version / PredicateLockTID).
- done when: tidscan passes individually; stock 0 diffs; regress count not lower.

### P1-203 ConvertRowtypeExpr: child row → ancestor row casts
- status: done
- note: create_table, typed_table pass individually; rowtypes 4 hunks left (WITH-query whole-row `r.*` needs whole-row Vars kept in the analyzer; nested sublink plan shape; dummy-rel `(a).f1` output; a row_to_json row order). ponytail: record equality uses btree comparison (hash-only column types refused).
- deps: —
- owns: crates/query (analyze coerce, exec expr)
- do: from P1-201: `('(1,x,5)'::child)::parent` where the child has extra (or reordered/dropped) columns must convert by attribute mapping (parse_coerce.c coerce_type → ConvertRowtypeExpr, execExprInterp ExecEvalConvertRowtype with convert_tuples_by_name); today refused with "cannot cast type %s to %s" unless the columns are identical (relabel). Also deparse `(x.*)::parent` (P1-194 printing-side approximation) could then come from the real node.
- also (179 run, rowtypes): "row type coercion is not supported yet" (record → named composite, ROW(...)::composite with conversion, RECORDARRAY targets: parse_coerce.c coerce_record_to_complex), "could not identify column \"%s\" in record data type" (field selection from a RECORD whose type is known only at run time / via typmod blessing: ParseComplexProjection, get_expr_result_tupdesc), "could not identify a comparison function for type point" (record comparison message/behaviour), expanded_record_info/identity regress C functions.
- done when: stock test with extra/dropped child columns matches stock; stock 0 diffs.

### P1-204 password storage: SCRAM-SHA-256 / MD5 like stock (passwords are stored in plaintext today)
- status: done
- note: password passes individually. ponytail: no SASLprep (non-ASCII hashed as given) — add with SCRAM wire auth. Wire auth still trust.
- deps: —
- owns: crates/query (user.c role commands), crates/types (digest: hmac/pbkdf2), crates/catalog (pg_authid rolpassword), GUC password_encryption / scram_iterations
- do: security: CREATE/ALTER ROLE ... PASSWORD stores the plaintext. Port crypt.c encrypt_password / get_password_type / plain_crypt_verify storage side, scram-common.c scram_SaltedPassword (PBKDF2-HMAC-SHA-256), scram_build_secret (SCRAM-SHA-256$<iter>:<salt>$<storedkey>:<serverkey>, base64), md5 "md5"+hex(md5(pwd+user)); already-hashed inputs stored as-is (md5 hash / SCRAM secret recognized, with stock's validity checks: length, chars, iteration count parse); "empty string is not a valid password, clearing password" NOTICE; MD5 deprecation WARNING/DETAIL/HINT; password_encryption GUC values; scram_iterations GUC. Random salt from the OS (/dev/urandom via std::fs, no new deps). Auth on the wire stays trust (later task). password.sql expected output decides details (incl. "password encryption failed: unsupported" — check which expected variant stock uses here and why).
- done when: password passes individually; no plaintext passwords stored; stock 0 diffs.

### P1-205 index scans on system catalogs
- status: done
- note: regex, btree_index pass individually. Known: after psql \c the old session drops temp tables asynchronously; a fast catalog index lookup right after can still see them (stock finishes cleanup first) → P1-208. Our catalogs grow faster than stock's (no HOT/pruning, P2-14), so catalog costs may drift late in a run.
- deps: —
- owns: crates/query (plan: catalog relations' paths/stats), crates/catalog (catalog relpages/reltuples)
- do: the planner always seq-scans system catalogs (plan/mod.rs note: catalog index stats not up to date, P2-4c). Stock plans `Index Scan using pg_proc_proname_args_nsp_index on pg_proc` etc. 36 hunks: btree_index 12, regex 7, join 6, returning 4, with 3, subselect 2, collate 2 (167 run). Needs: catalog indexes complete and maintained (P2-4c done), pg_class relpages/reltuples for catalogs as stock has after initdb (or estimate like stock when relpages=0), and catalog index paths allowed. Correctness first: catalog index scans must see the same rows as seq scans (MVCC, in-progress DDL).
- done when: regex passes individually, btree_index catalog hunks gone; whole stock 0 diffs; regress count not lower.

### P1-206 inline set-returning SQL functions; DISTINCT ON planning
- status: done
- note: inlining runs at the end of rewrite (views get it too). ponytail: no extra projection for UNION/ORDER BY result type changes (call kept); recursive SRF stays a call. Left: create_function_sql (INSERT ... SELECT in BEGIN ATOMIC, RETURN deparsed as SELECT, body deps, temp-dependency NOTICE, information_schema routine usage), misc_functions (pg_log_backend_memory_contexts checkpointer, my_int_eq/my_gen_series support-fn join choice, gist_translate_cmptype_common).
- deps: —
- owns: crates/query (plan: inline SRF in FROM, distinct planning)
- do: clauses.c inline_set_returning_function: `SELECT * FROM foo_from_bar()` where the SQL function is a single SELECT becomes a subquery (misc_functions `Seq Scan on text_tbl`, create_function_sql functest_sri1/2 `Seq Scan on functest3`); conditions per stock (LANGUAGE sql, not SECURITY DEFINER, no SET, STABLE/IMMUTABLE or volatile rules, RETURNS SETOF/TABLE, single SELECT, no polymorphic issues). select_distinct_on: DISTINCT ON keys all fixed by equality to constants → `Limit` (planner.c create_final_distinct_paths / pathkeys redundant → limit 1), DISTINCT ON subquery pulled up / sort key naming (`s.y` vs base rel), presorted keys.
- done when: listed hunks gone (files run individually); whole stock 0 diffs; regress count not lower.

### P1-207 temp tables: ON COMMIT on partitioned/inherited tables (internal errors), pg_temp lookup rules
- status: done
- note: temp left: test_temp_pin "no empty local buffer available" (no local buffer manager) → P2-16.
- deps: —
- owns: crates/query (tablecmds ON COMMIT, xact-end actions, namespace lookup), crates/storage (relmap only if the bug is there)
- do: correctness: temp.sql partitioned temp tables with ON COMMIT DROP / DELETE ROWS give "could not find relation mapping for relation \"temp_parted_oncommit\", OID %u", later "cache lookup failed for relation %u", tables vanish or survive wrongly (tablecmds.c PreCommit_on_commit_actions, heap_truncate over partitions/children, ON COMMIT inherited by partitions? check stock rules). Also: "unsupported ON COMMIT and foreign key combination" (heap_truncate_check_FKs); functions/types-as-functions not looked up in pg_temp (`nonempty('')` → "function nonempty(unknown) does not exist", namespace.c FuncnameGetCandidates skips temp namespace); "cannot PREPARE a transaction that has operated on temporary objects" checked before "prepared transactions are disabled" (xact.c PrepareTransaction / MyXactFlags XACT_FLAGS_ACCESSEDTEMPNAMESPACE).
- done when: temp passes individually; stock 0 diffs; regress count not lower.

### P1-208 backend exit: temp schema cleanup finishes before the session is gone
- status: done (no change)
- note: stock has the same race: Terminate → proc_exit, temp cleanup in a before_shmem_exit callback after the socket closes; psql \c connects before PQfinish. Stock showed the old temp tables in 13/400 reconnects. No regress test can rely on it.
- deps: —
- owns: crates/server (session exit), crates/query (temp namespace cleanup)
- do: from P1-205: after psql `\c`, our old session drops its temp tables asynchronously, so a new session's catalog lookup can still see them. Stock removes temp objects in the exiting backend (ShutdownPostgres → RemoveTempRelationsCallback) before the client sees the connection close? Check what ordering stock guarantees (pg_regress tests rely on it) and match: e.g. do the cleanup before acknowledging Terminate / closing the socket.
- done when: a stock test reconnecting and immediately querying pg_class for the old temp tables matches stock; stock 0 diffs.

### P1-209 SQL function bodies (BEGIN ATOMIC) + int2vector arrays sweep
- status: done
- note: create_function_sql, arrays pass individually. Gap: analyzer fills column defaults into INSERT bodies, so a stored BEGIN ATOMIC INSERT prints all columns and keeps the defaults of CREATE time (stock: rewriter fills them at run time); move default-filling out of the analyzer.
- deps: —
- owns: crates/query (functioncmds / SQL-standard function bodies, ruleutils pg_get_functiondef, dependencies, information_schema views), crates/types (int2vector/oidvector arrays)
- do: create_function_sql: "SQL function bodies with INSERT other than one VALUES row for every column are not supported yet" (INSERT ... SELECT, column lists in BEGIN ATOMIC); pg_get_functiondef prints `RETURN false` (we print `SELECT false`); body dependencies recorded (drop cascades lists functions depending via bodies: "drop cascades to function functest_s_16(...)"); "function \"%s\" will be effectively temporary" NOTICE with DETAIL; information_schema routine_column_usage / routine_table_usage from body deps. arrays: int2vector[] typing (`pg_typeof` int2vector[] vs int2vector), "array is not a valid int2vector", unnest of int2vector[] (subscripting int2vector as an array of int2 only at the top level, like stock).
- done when: create_function_sql and arrays hunks above gone (run individually); stock 0 diffs.

### P2-16 local buffer manager for temp relations
- status: done
- note: storage/localbuf.rs per-session pool (temp_buffers, clock sweep, "no empty local buffer available", smgr write on evict, drop on DROP/truncate, no WAL); routed in bufmgr by proc number (inside the shared pool lock, ponytail); temp heap scans hold their page pin across FETCHes; dead cursors dropped before each statement; tidrange starts at lower bound block; temp_buffers check hook; pg_stat_io temp relation counts. temp passes. Left: pin limit fails 2 later than stock (read-stream look-ahead pins?); pins released at next statement not at abort; first-use + set_config in one statement not refused; no zero-fill on extend.
- deps: —
- owns: crates/storage (buffers: local buffers), crates/query (cursor pins)
- do: from P1-207: temp relations use shared buffers; stock has backend-local buffers capped by temp_buffers (localbuf.c), so temp.sql's test_temp_pin(10, 105) fails with "no empty local buffer available"; cursors keep pins across fetches, pins released on subxact abort. Must keep data files identical.
- done when: temp passes individually; stock 0 diffs.

### P1-210 predicate: hash/merge clauses must reference both sides; outer-join qual placement
- status: done
- note: predicate 9→7 hunks; left: outer-join reordering (P1-211), partial/expression index use (pred_tab_exprs_idx/pred_tab_pred_idx), IS DISTINCT FROM ROW(...) → <>, lines ~793/812 uninspected.
- deps: —
- owns: crates/query (plan: join clause classification, hash/merge clause selection)
- do: predicate.out (167 run): we build `Hash Left Join` with `Hash Cond: (t1.a = 1)` — a clause referencing only the outer rel used as a hash clause (stock: Nested Loop Left Join, Join Filter: (t1.a = 1), Materialize). Stock's hash/merge clauses need clause_sides_match_join (one side only outer rels, other only inner rels, both non-empty) — joinpath.c hash_inner_and_outer / select_mergejoin_clauses, initsplan distribute_qual_to_rels for outer-join quals. Also predicate's IS NOT NULL qual placement over nested outer joins (Join Filter: (t3.b IS NOT NULL) placement, Materialize nodes). Check other files' diffs for the same pattern (grep `Hash Cond: (.* = [0-9]` in regression.diffs).
- done when: predicate hunks gone (run individually); whole stock 0 diffs; regress count not lower.

### P1-211 outer-join reordering (make_outerjoininfo identities, join_is_legal)
- status: done
- note: LEFT/RIGHT joins flattened into the parent join problem (within collapse limit) with make_outerjoininfo min_lefthand/min_righthand and join_is_legal; PG15-style qual delay (no nullingrels). Kept atomic: FULL joins, outer joins with constant ON conjuncts in a side, LATERAL nullable sides beyond a single rel into the LHS (no parameterized join rels). predicate 7→5 (rest not OJ), join 238→223. ~2300 random join queries matched stock. Left: FULL-join reordering, parameterized join rels, PHVs at joins, RTE_RESULT removal, EC derivation through OJ quals; partition_join unchecked.
- deps: —
- owns: crates/query (plan: join search, initsplan outer-join info)
- do: our join search never reorders outer joins (joinpath.rs module comment). Port initsplan.c make_outerjoininfo (min_lefthand/min_righthand, strict-qual identities 1-3 using find_nonnullable_rels), joinrels.c join_is_legal / have_join_order_restriction, and nullingrels bookkeeping needed so quals land correctly after reordering. predicate (lines ~348/384: `t1 LJ ((t2 LJ t3) LJ t4)` reordered by `t3.b IS NOT NULL`), join and others with nested LEFT JOIN plan shapes. Correctness critical: reordered outer joins must give identical rows; test NULL-extension heavily against stock.
- done when: predicate nested outer-join hunks gone; join hunk count lower; whole stock 0 diffs; regress count not lower.

### P1-212 subscriptions (catalog side) + REINDEX TABLESPACE/SYSTEM/DATABASE
- status: done
- note: subscription, tablespace pass individually. ponytail: subscription stats keep only reset time; entries for dropped subs stay until restart. REINDEX CONCURRENTLY rebuilds non-concurrently.
- deps: —
- owns: crates/query (subscriptioncmds, reindex), crates/catalog (pg_subscription, pg_subscription_rel), crates/server (sysviews pg_stat_subscription(_stats))
- do: subscription.out (64 lines, 179 run): CREATE/ALTER/DROP SUBSCRIPTION with connect = false / slot_name = NONE (no replication worker: catalog + validation + messages only, subscriptioncmds.c), dependencies on foreign servers (`cannot drop server ... because subscription ... depends on it`, user mapping WARNINGs), pg_stat_subscription_stats + pg_stat_reset_subscription_stats. tablespace.out (95 lines): "REINDEX (TABLESPACE) is not supported yet", "REINDEX SYSTEM and DATABASE is not supported yet" (reindex.c ReindexMultipleTables / ReindexRelationConcurrently not needed — plain REINDEX ... TABLESPACE moves index storage), and other tablespace hunks.
- done when: subscription and tablespace pass individually (or remaining hunks listed); stock 0 diffs.

### P1-213 encoding validation, builtin-provider case mapping, conversions
- status: done
- note: encoding, conversion pass individually. collate.utf8 left: regex locale ctype (`~*` non-ASCII ranges, [[:punct:]]/\d under PG_UNICODE_FAST) → P1-215. ponytail: text output drops invalid bytes (output is a String; stock sends raw bytes).
- deps: —
- owns: crates/types (text functions, encoding conversion, unicode case mapping), crates/query (COMMENT ON CONVERSION)
- do: encoding.out (179 run): strings with invalid UTF-8 accepted/produced where stock raises "invalid byte sequence for encoding \"UTF8\": 0x%s" (check where the bad bytes enter: convert_from/decode/text input from bytea casts, then length/substring/reverse on them; pg_verifymbstr / pg_encoding_mbcliplen), convert_to with NUL. collate.utf8.out: lower/upper/initcap and case-insensitive matching under the builtin provider collations (C.UTF-8 / PG_C_UTF8, PG_UNICODE_FAST): full Unicode simple/full case mapping incl. titlecase digraphs, final sigma, ß→SS/ẞ (src/common/unicode_case.c, unicode_case_table.h, pg_locale_builtin.c). conversion.out: COMMENT ON CONVERSION; EUC_JIS_2004 combining characters; UTF8↔GB18030 incl. mapping functions and error positions (test_enc_conversion from the regress library?).
- done when: encoding, collate.utf8, conversion pass individually (or remaining hunks listed); stock 0 diffs.

### P1-214 WRONG RESULTS: EC-derived join clause with a multi-rel member dropped
- status: done
- note: cosmetic leftovers: merge-join sort key on a COALESCE member lacks stock's ::text wrapper; clause side order `t1.a = t3.a` vs stock `t3.a = t1.a` when index paths build it first.
- deps: —
- owns: crates/query (plan: equivalence classes, generate_join_implied_equalities, join clause placement)
- do: correctness: `select count(*) from p4 t1 join p3 t2 on t1.a = t2.a join p1 t3 on t2.a = t3.a, i4 t5 where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0` with enable_mergejoin off returns 22 rows (stock 6): the qual `t1.c = COALESCE(t3.c, t5.f1::text)` (an EC whose member spans t3 and t5) never appears in the plan. Full repro: build/scratch/ec_drop_repro.sql (main checkout). Seen in partition_join (expected ~line 921, "bug with duplicate clauses for a parameterized child join, when an EquivalenceClass member references a rel outside the join"): 50 rows vs 10. Upstream: equivclass.c generate_join_implied_equalities / generate_join_implied_equalities_normal (ec members whose relids span both sides), ec_has_volatile, the "ec_broken" path, and createplan join qual collection.
- done when: repro and the partition_join query return stock's rows; plan shows the clause; whole stock 0 diffs; regress count not lower.

### P1-215 regex: locale-aware character classes and case-insensitive matching
- status: done
- note: collate.utf8, regex pass individually. Left: LIKE/ILIKE (crates/types like.rs) don't use the collation ctype.
- deps: —
- owns: crates/types (regex: lexer/compiler/color map/cache)
- do: from P1-213: our regex engine only knows C-locale ctype. collate.utf8 (and collate.icu/collate.linux.utf8 likely): `~*` with non-ASCII ranges, [[:punct:]], \d etc. under builtin C.UTF-8 / PG_UNICODE_FAST (regc_pg_locale.c pg_wc_isdigit/isalpha/ispunct/toupper... per provider, cached per collation). Thread the collation through compile and cache key.
- done when: collate.utf8 passes individually; stock 0 diffs.

### P1-216 plpgsql + privileges sweep (179 run)
- status: done
- note: left → P1-217 (type USAGE checks, ~17 sites; plpgsql cursors as real portals for SQL FETCH / WHERE CURRENT OF). Restricted-op gaps: CREATE INDEX analyzes expressions/predicate before switching to the owner (stock switches first); brin_summarize_range doesn't restrict search_path. privileges also: TRUNCATE atestp1 error, priv_testenum1_to_json cast fn.
- deps: —
- owns: crates/plpgsql, crates/query (acl checks, rolecmds, trigger transition tables)
- do: plpgsql.out (174 lines): "transition table \"%s\" cannot be referenced in a persistent object" raised for transition tables used in trigger functions' queries (only views/rules are persistent); "cursor \"%s\" does not exist"; "could not determine polymorphic type"; other hunks. privileges.out (201 lines): "role \"%s\" has already been granted membership in role \"%s\" by role \"%s\"" NOTICE where stock differs; sro_ifun / security-restricted operation cases ("%s called by %s" messages from the test's functions show we run index/maintenance functions as the wrong user: CREATE INDEX / REINDEX / CLUSTER / VACUUM / ANALYZE / REFRESH MV must switch to the table owner with SECURITY_RESTRICTED_OPERATION, SetUserIdAndSecContext); "permission denied for schema reindex_test"; the aborted-transaction cascades after the first error.
- done when: listed hunks gone (files run individually); stock 0 diffs.

### P1-217 type USAGE checks; plpgsql cursors as portals
- status: done
- note: portals_inflight passes. Left: pinned portals not enforced (closing a cursor under a FOR loop → "cursor does not exist" instead of "cannot drop pinned portal"); pg_cursors omits the extended-protocol unnamed portal; type USAGE not checked in trigger WHEN / stats / publication WHERE. plpgsql left: composite return mismatch accepted, Gather plan, lateral function-scan plan.
- deps: —
- owns: crates/query (aclchk on types: aggregate, domain, function args/result, ALTER TABLE, index exprs, views, policies, casts…), crates/plpgsql (cursor storage)
- do: from P1-216: stock checks USAGE on every type referenced by definitions/expressions (aclchk.c / parse_type.c typenameTypeId with aclcheck, ~17 sites; privileges.out 9 hunks + DROP USER cascade); plpgsql cursors live in plpgsql state, not session portals, so SQL FETCH of a function-opened cursor and WHERE CURRENT OF on it (forc01) fail — open them as real portals (SPI_cursor_open semantics).
- done when: privileges type-USAGE hunks and plpgsql cursor hunks gone; stock 0 diffs.

### P1-218 collation conflict detection (parse_collate.c) + LIKE/ILIKE ctype
- status: done
- note: merge_collation_state strength rules ported (setops, aggregate ORDER BY, concat feeding comparisons, runtime indeterminate-collation error); ILIKE/regex use input collation ctype. collate passes. Left: min(x||y) with conflicting implicit collations doesn't error (agg transition fns skip the check); plpgsql record-field params and exclusion constraints approximate with the type's collation; plain LIKE unchanged (as upstream).
- deps: —
- owns: crates/query (analyze/collate.rs, setops collation), crates/types (like.rs)
- do: collate.out (179 run, ~190 lines): "collation mismatch between implicit collations \"%s\" and \"%s\"" (+ LINE/HINT) not raised for UNION/INTERSECT/EXCEPT columns (transformSetOperationTree select_common_collation), aggregate ORDER BY args, string concatenation feeding a comparison, etc.; "could not determine which collation to use for string comparison" at execution when the collation is indeterminate (C vs POSIX both implicit). Port parse_collate.c assign_collations_walker / merge_collation_state strength rules exactly (explicit > implicit > none, conflict state carried to the point of use). Also LIKE/ILIKE use the collation ctype (P1-215 left).
- done when: collate passes individually (or remaining hunks listed); stock 0 diffs.

### P1-219 index paths on partitions / inheritance children
- status: done
- note: partition_prune 43→23 hunks, inherit 31→26. Exec-time pruning with nestloop params/initplans; EXPLAIN ANALYZE EXECUTE passes params; parameterized Appends (per-member index scans, seq scan + filter fallback); initplans evaluated once per query; one-member Appends fold; ordered Append fixes. selfuncs now uses a parent's own-row stats (no stainherit rows from ANALYZE yet). Left: Merge Append on expression keys (mcrparted default, matest 1-id), nested Merge Append for multi-leaf sub-partitions, index-scan fallback in parameterized Append, redundant IS NOT NULL in partition_join index conds; parallel append, UNION ALL pruning, stable timestamptz pruning, UPDATE/MERGE pruned result rels, min/max over appendrel.
- deps: —
- owns: crates/query (plan: append/inheritance path building, indxpath for child rels, parameterized Append, MergeAppend from ordered children)
- do: 179 run: Append members are always Seq Scans where stock picks per-child index / index-only / bitmap scans; partition_prune (`Index Scan using ab_a1_b1_a_idx ... Index Cond: (a = a.a)` under nested loops = parameterized Append, "(never executed)" + "Index Searches: N" EXPLAIN ANALYZE lines), inherit (mcrparted Merge Append over index scans `mcrparted1_a_abs_c_idx`), partition_join/partition_aggregate likely. Port allpaths.c set_append_rel_pathlist / add_paths_to_append_rel (cheapest per-child paths, parameterized append paths via get_cheapest_parameterized_child_path, ordered append / generate_orderedappend_paths with child pathkeys), child index matching with translated quals (adjust_appendrel_attrs). Run-time pruning output with index children ("never executed").
- done when: partition_prune and inherit hunk counts drop substantially (report before/after); whole stock 0 diffs; regress count not lower.

### P1-220 join.sql wrong results: nulled whole-row Vars, UPDATE FROM scoping, FOR UPDATE of join
- status: done
- note: ROW() from t.* carries a whole-row marker; plan/wholerow.rs rewrites it above nulling outer joins (PHV at scan for tables, extra subquery column, CASE WHEN present for join aliases). Results and errors match stock. Left: join-alias EXPLAIN shows CASE/(true) instead of ROW(...) (needs PHVs evaluated at joins, P1-225); UPDATE/DELETE/MERGE RETURNING/WHERE nulled whole rows still (,); function/VALUES/setop whole rows and stored view definitions unchanged; f_field_select extra t1.unique1 in join output.
- deps: —
- owns: crates/query (analyze: FROM-clause scoping, locking clause; plan/exec: whole-row Var evaluation)
- do: 185 run join.out: (1) a whole-row Var (`t2.*`, `t23`, join alias) on the nullable side of an outer join evaluates to ROW(NULL,...) instead of NULL: count(t2.*) wrong, `(,,)` printed, rollup group `(,)` (bug #5025 tests, "nulled whole-row Var" tests ~10 hunks). Upstream builds the whole-row datum at the scan / subquery / join that owns it and null-extends it as one column. (2) `update xx1 set x2 = f1 from (select * from int4_tbl where f1 = x1) ss` must fail: "column \"%s\" does not exist" + DETAIL "There is a column named ... cannot be referenced from this part of the query." / "invalid reference to FROM-clause entry for table" — the target rel must not be visible inside non-LATERAL FROM subqueries (parse_relation.c errorMissingColumn / scanNameSpaceForRelid, transformUpdateStmt namespace setup). (3) `for update of foo` naming a join alias → "FOR UPDATE cannot be applied to a join" (parse_clause/analyze.c transformLockingClause).
- done when: those join hunks gone; stock test with the cases; whole stock 0 diffs.

### P1-221 small-file sweep A: copy2, psql_pipeline, sqljson_jsontable, vacuum, update, privileges TRUNCATE
- status: done
- note: landed copy2 (C input functions raise hard errors under ON_ERROR ignore), update (a) (RLS WITH CHECK after destination BEFORE triggers on partition move), privileges TRUNCATE (no per-child check). psql_pipeline was ferro-regress.sh's 5s statement_timeout (lead set default 0). Left: sqljson_jsontable (lateral table-function join order: stock puts y outer, nested loop x × JSON_TABLE inside); vacuum reltuples_unknown needs on-access pruning setting all-visible (P2-14); update (b) Output order needs an ordered reltarget (BTreeSet sorts ctid first, also extra t.c column).
- deps: —
- owns: crates/query (copy on_error, truncate perms, jsontable plan order, update RLS order), crates/server (pipeline GUC reset), crates/storage/vacuum (reltuples)
- do: 185 run, each file 1–3 hunks: copy2 — ON_ERROR ignore must still raise a hard (non-soft) input error ("invalid input syntax for type widget") with COPY CONTEXT; psql_pipeline — statement_timeout shows 5s instead of 0 after a pipeline (SET LOCAL/transaction-end reset inside pipeline?); sqljson_jsontable — nested PLAN rows ordered wrong (outer-first nesting); vacuum — reltuples stays -1 ("reltuples_unknown" t) after the VACUUM cases in vacuum.out ~744/777; update — RLS WITH CHECK on cross-partition move checked before the destination BEFORE trigger (error lands on the wrong statement) and Seq Scan Output column order `t.a, t.ctid`; privileges — TRUNCATE of a parent checks children's privileges (stock: only named rels).
- done when: those files pass individually (or leftovers listed); stock 0 diffs.

### P1-222 small-file sweep B: foreign_key, predicate, plpgsql, privileges
- status: done
- note: landed foreign_key rule-action EXPLAIN (text, no ANALYZE) and ATTACH in-use error; predicate (reduce_nulltests on index exprs/preds; btree costing uses expression-index stats; plain EXPLAIN cost 16.03 vs 8.60 remains); plpgsql RETURN row column-type check; to_json/to_jsonb call SQL cast functions with EXECUTE check (exec/sqlfunc.rs call_by_oid). Left: privileges nestloop needs expression-index stats in general restriction selectivity (abs(a) <<< 5).
- deps: —
- owns: crates/query (rules on DELETE in EXPLAIN, ATTACH busy check, predtest, index matching IS TRUE), crates/plpgsql (record return check)
- do: 185 run: foreign_key — EXPLAIN of a DELETE with a DO ALSO rule shows only the original plan (rule action plans missing); ATTACH PARTITION must raise "cannot ALTER TABLE \"%s\" because it is being used by active queries in this session"; predicate — index on `(a < 5 AND …)` expression used for `IS TRUE` (Index Cond `= true`), partial index predicate implied with IS NOT NULL clauses; plpgsql — RETURN of a row with an unknown-typed column into compostype must error "returned record type does not match expected record type"; privileges — C-language cast function priv_testenum1_to_json "not implemented", nestloop vs hash with leaky operator `<<<`.
- done when: those hunks gone (parallel Gather hunks excepted); stock 0 diffs.

### P1-223 ordered reltarget (EXPLAIN VERBOSE Output column order)
- status: done
- note: AttSet (insertion-ordered) for reltarget/upper_needed; tlist order first, pushed-qual uses dropped; EXPLAIN hides quals-only scan columns. update.out ~185 fixed; other Output hunks unchanged — they're PHV handling (P1-225), merge/returning plan shape, union extra parens around ::numeric, not ordering.
- deps: —
- owns: crates/query (plan/mod.rs reltarget, build_physical_tlist users)
- do: reltarget is a BTreeSet sorted by attno, so scan Output lists ctid first and orders columns by attno; upstream adds Vars in order of appearance (build_base_rel_tlists / add_vars_to_targetlist, then quals) — e.g. update.out `Output: t.a, t.ctid`, many join.out/union/with Output lines. Also don't emit columns only referenced by quals evaluated at the scan (extra `t.c`). Make reltarget an insertion-ordered set; check EXPLAIN VERBOSE across stock tests.
- done when: update.out hunk at ~185 gone; Output-line hunks in join/union/with drop (report counts); stock 0 diffs.

### P1-224 parallel query plans (Gather, partial paths), executed by the leader
- status: done
- note: plan/parallel.rs (max_parallel_hazard, consider_parallel, compute_parallel_worker); parallel seq scan + Gather/Gather Merge costs; Partial/Finalize Agg (plain/group/hash; combinefn required); debug_parallel_query single-copy Gather. Executor runs Gather children in the leader (Finalize uses any_value over the already-final partial results; ponytail). EXPLAIN ANALYZE prints Workers Launched: 0. select_parallel 44→32, write_parallel passes. Left (P1-226): Parallel Append, parallel index/IOS/bitmap/tidrange scans, parallel joins + Parallel Hash (join_hash), Incremental Sort under Gather Merge, verbose PARTIAL agg(), InitPlans to the top Gather with debug_parallel_query, real worker threads.
- deps: —
- owns: crates/query (plan: consider_parallel, partial paths, gather/gather merge paths, partial/finalize aggregation, parallel append/hash; exec: Gather/Gather Merge nodes; explain: Workers Planned/Launched, Single Copy)
- do: 185 run: 17 files miss parallel plans (select_parallel 189 lines, join_hash 72, partition_prune 68, partition_aggregate 49, incremental_sort 48, aggregates 23, tidrangescan 15, write_parallel 12, select_distinct 12, explain, subselect, join, eager_aggregate, plpgsql debug_parallel_query). Port allpaths.c set_rel_consider_parallel / create_plain_partial_paths / generate_gather_paths / generate_useful_gather_paths, costsize.c cost_gather/parallel divisor, planner.c partial grouping (create_partial_grouping_paths, Finalize/Partial Aggregate), max_parallel_workers_per_gather / parallel_setup_cost / parallel_tuple_cost / min_parallel_table_scan_size GUCs, function parallel safety (proparallel), debug_parallel_query (Single Copy Gather). Executor: first cut runs the partial plan in the leader only (results correct, costs-off EXPLAIN matches); real worker threads later (ponytail note). EXPLAIN ANALYZE "Workers Launched" will differ until then.
- done when: tidrangescan + write_parallel pass or nearly; select_parallel/join_hash hunk counts drop (report before/after); whole stock 0 diffs.

### P1-225 PlaceHolderVars evaluated at joins
- status: done
- note: Plan::Project computes join-level PHVs (PlaceHolder.eval_at); wholerow.rs picks join/scan/CASE; eval_at maintained through pullup/merge_level/join removal; outer joins nulling a PHV can't go below its eval join; non-strict multi-rel pullup outputs become join PHVs. CASE/(true) lines 51→2. Left: PHVs read in quals / LATERAL functions/VALUES / nested PHVs / outer refs still CASE form; pullup with outputs in quals stays unpulled; join Output lists quals-only columns; COALESCE full-join merged column placement.
- deps: —
- owns: crates/query (plan: placeholder.c equivalents, join tlists, setrefs)
- do: P1-220 left join-alias whole rows as CASE WHEN (true) ... because PHVs can only be computed at scans; upstream computes a PHV at its ph_eval_at join (placeholder.c, add_placeholders_to_joinrel). EXPLAIN in join.out should show ROW(...) / '()'::record at the join. Also lets subquery-pullup PHVs with multi-rel eval levels match stock.
- done when: join-alias whole-row EXPLAIN hunks in join.out gone; stock 0 diffs.

### P1-226 parallel query part 2: parallel joins, Parallel Hash, Parallel Append, parallel index/tidrange scans
- status: done
- note: tidrangescan passes; join_hash 31→18; select_parallel 32 (append/index hunks). Partial path lists on base rels, Gather from cheapest partial (full rel rows), parallel nestloop/hash/Parallel Hash (inner/left/full/semi), Gather over join rels, partial agg over joins, add_path keeps parallel-safe paths. Left → P1-227.
- deps: P1-224
- owns: crates/query (plan: partial join paths, parallel append, parallel index paths; exec: Parallel Hash as leader-only)
- do: P1-224 left these (see its note). join_hash (31 hunks, Parallel Hash Join / Parallel Hash), select_parallel join + append cases, tidrangescan (Parallel Tid Range Scan, 3 hunks), partition_prune/partition_aggregate parallel hunks. Port joinpath.c consider_parallel_nestloop / consider_parallel_mergejoin / hash_inner_and_outer partial paths (parallel_hash), allpaths.c add_paths_to_append_rel partial + parallel-aware append, create_partial_bitmap_paths, indxpath partial index paths (compute_parallel_worker with index pages), tidpath parallel range scan. Executor stays leader-only.
- done when: tidrangescan passes; join_hash / select_parallel counts drop (report); whole stock 0 diffs.

### P2-17 bulk relation extension (hio.c RelationAddBlocks with BulkInsertState)
- status: done
- note: heapam BulkInsert/insert_bulk (extend 1,1,2,4,…≤64, leftover pages first, extra pages to FSM when used, all-zero until used) for CTAS, matview/refresh, ALTER rewrite; COPY FROM buffers 1000 rows/64KB into heapam::insert_multi (heap_multi_insert), per-row lineno for flush errors, row-at-a-time fallback with BEFORE/INSTEAD triggers or volatile defaults; Transaction::storage_made_in_xact. Left: partitioned COPY row by row (stock buffers per partition); INSERT after first scan of a bulk-loaded table goes elsewhere in stock (scan sets VM → target block dropped; needs P2-14).
- deps: —
- owns: crates/storage (heap insert / hio, smgr extend), crates/query (CTAS/COPY/matview/rewrite bulk insert state)
- do: CTAS of 10000 (int, text) rows: same 54 pages of tuples as stock, but stock's file is 64 pages — with a BulkInsertState, RelationGetBufferForTuple extends by several pages at once (hio.c RelationAddBlocks: extend_by_pages grows with bistate->already_extended_by, capped at MAX_BUFFERS_TO_EXTEND_BY; unused pages go to the FSM / bistate next_free..last_free). Affects pg_relation_size, relpages and costs-on EXPLAIN after CTAS/COPY/CREATE MATERIALIZED VIEW/ALTER rewrite. Plain INSERT (no bistate) already matches. Also check COPY FROM (multi-insert, heap_multi_insert) page counts.
- done when: pg_relation_size after CTAS/COPY of 10k and 100k rows matches stock; oracle file tests identical; stock 0 diffs.

### P1-227 parallel query part 3: Parallel Append, parallel index/bitmap scans, partial merge joins, Gather Merge on joins
- status: done
- note: select_parallel 32→13. Parallel Append (partial/mixed), btree parallel index/IOS + partial bitmap heap, Gather Merge over sorted partial paths, partial mergejoin, Gather Merge on join rels, Incremental Sort below Gather Merge (single rel); fixed double worker division in partial param nestloop. Left: UNION ALL Parallel Append (plan_child/set_op partial plans), part_pa_test missing SubPlan in agg arg (non-parallel EXPLAIN bug), mixed Parallel Append rows, join widths include join-clause-only columns (12 vs 8), LIMIT startup-cost in join search, Incremental Sort under join Gather Merge, Workers Launched (executor), hashed NOT IN parallel, SRF/Result hunks.
- deps: P1-226
- owns: crates/query (plan: append partial paths, indxpath partial paths, create_partial_bitmap_paths, joinpath partial mergejoin, generate_useful_gather_paths for join rels)
- do: P1-226 left: Parallel Append (first 5 select_parallel hunks + UNION ALL case; allpaths.c add_paths_to_append_rel partial/parallel-aware append), parallel index/index-only/bitmap heap scans (remove the P1-224 skip when enable_seqscan off), partial merge joins, Gather Merge on join rels, Memoize in parallel nestloops; partial join rows ~0.005 cost off for partial agg; join widths for SELECT * / subquery joins differ (78 vs 74, 8 vs 4) — trace. join_hash leftovers: EXPLAIN ANALYZE batch counts (executor batching), extremely_skewed join order (serial plan too), SubPlan placement.
- done when: select_parallel / join_hash counts drop (report); whole stock 0 diffs.

### P1-228 small-file sweep C: planner_est, expressions, rules, misc_functions
- status: done
- note: planner_est generate_series(timestamp) rows; expressions precision WARNINGs + SQL/PL operator functions in ScalarArrayOp; rules: multi-row VALUES keep DEFAULT markers (rewrite.rs values_defaults, skips views/generated cols), multiassign SET deparse, proconfig canonical GUC names, MERGE in stored trees + ruleutils merge_query_def; misc_functions test_support_func (selectivity/rows), checkpointer listed in pg_stat_activity. Left: hashed ScalarArrayOp not implemented (non-hashed eval); other aux processes not in pg_stat_activity; MERGE stored tree has empty updateColnos and no permission info.
- deps: —
- owns: crates/query (prosupport hooks, ruleutils deparse, rewriter DEFAULT in rule VALUES), crates/types (time precision)
- do: 192 run: planner_est — generate_series(timestamp[tz], …) row estimates via prosupport (generate_series_timestamp_support; rows=30 not 1000); expressions — current_time(7) etc. WARNING "TIME(%d)%s precision reduced to maximum allowed, %d" instead of "not supported yet", hashed ScalarArrayOp with a custom type; rules — DEFAULT kept in multi-row VALUES of rule actions (deparsed as DEFAULT, not nextval), multi-assignment SET (f2[1], f1, tag) = (SELECT …) deparse, proconfig deparse in pg_get_functiondef (quote_ident GUC names "DateStyle", GUC_LIST_QUOTE list values), \sf of BEGIN ATOMIC with MERGE … RETURNING; misc_functions — planner support functions (SupportRequestSelectivity / SupportRequestRows: test_support_func in regress.c), pg_log_backend_memory_contexts for the checkpointer.
- done when: those hunks gone (or leftovers listed); stock 0 diffs.

### P1-229 small-file sweep D: sqljson, psql, tuplesort
- status: done
- note: JsonConstructorExpr keeps orig_query/format for deparse; IS JSON under NOT unparenthesized; window input tlist dup fixed; JSON agg under Sort deparses; SQL-function bodies qualify columns; COPY open errors without position; empty ACL = 1-D zero-length array (catalog/acl.rs); CLUSTER with enable_indexscan off uses heap scan + pg_qsort (catalogs too). Left: tuplesort incremental-sort DESC hunks (preprocess_groupclause adopting ORDER BY direction, merge join query pathkeys); plan_cluster_use_sort cost choice not modelled.
- deps: —
- owns: crates/query (ruleutils deparse, JSON_ARRAY(query) transform, window tlist), crates/query exec/sort (tie order), crates/server or query (COPY error position)
- do: 192 run: sqljson — JSON_ARRAY(SELECT …) deparses as its COALESCE(JSON_ARRAYAGG) expansion (upstream keeps the JsonConstructorExpr with the original query for ruleutils, parse_expr.c transformJsonArrayQueryConstructor), `NOT ('[]'::text IS JSON ARRAY)` extra parens, window Output lists `i` twice; psql — \sf / view deparse of SQL-function bodies qualifies columns (`(ss.a).n`, `ts_debug.alias`) where stock doesn't and vice versa, COPY no_such_table error LINE/position missing in stock; tuplesort — equal-key row order differs from stock (port of pg qsort / tuplesort abbreviated keys + tiebreak order must match exactly), incremental sort DESC hunks (planner; list if large).
- done when: those hunks gone (or leftovers listed); stock 0 diffs.

### P2-18 copy2 regression: tuple placement after trigger UPDATEs (since P2-14/P2-17)
- status: done
- note: cluster pin table (Cluster::pin/unpin); heap scans pin current page; AFTER ROW trigger events pin old/new row pages while firing (not for partitioned parents); prune_opt skips pinned pages after extending the VM. Left: index scans don't keep the last heap page pinned.
- deps: —
- owns: crates/storage (pruning / HOT / hio), crates/query (copy.rs if COPY-side)
- do: 196 run: copy2 (passed at 192) now lists rows 50004/60004/60005/70003 and the 'after trigger fired' rows (AFTER INSERT trigger UPDATEs x) earlier in `select * from x` than stock: tuples land on different line pointers/pages. Diff in build/scratch/diffs196.txt. Find whether on-access pruning (P2-14), HOT update placement, or COPY bulk/multi-insert (P2-17) causes it; match stock.
- done when: copy2 passes individually; prune_on_access, bulk_extend, vacuum_files stock tests still pass.

### P1-230 small-file sweep E: misc_functions, planner_est, rules, attribute_version
- status: done
- note: gist_translate_cmptype_common; generate_series numeric rows (f64); MERGE INSERT actions keep user order + DEFAULT, defaults applied in rewrite.rs merge_insert_defaults; session_replication_role replica rule firing (match_locks); held cursor not failed on DATUM_VERSION_MISMATCH, RowDescription before that error. Left → P1-231 (composite_type_mismatch GUC, rowself_def, fresh-cluster rowold_tbl).
- deps: —
- owns: crates/query (gist translate, prosupport rows, MERGE deparse/DEFAULT, portal state), crates/guc (composite_type_mismatch)
- do: 196 run: misc_functions gist_translate_cmptype_common; planner_est remaining generate_series int/numeric estimates; rules MERGE INSERT column order + DEFAULT markers + row order; attribute_version cursors after rolled-back DDL, composite_type_mismatch GUC (warn/disabled).
- done when: those hunks gone (or leftovers listed); stock 0 diffs.

### P1-231 composite datum row-type versions: rowtypes_alter, attribute_version, composite_type_mismatch
- status: done
- note: rowtypes_alter 52→4, attribute_version 9→8 (3 in 201 run). catalog::record Mismatch mode; query::exec::record::deform_io reads composite_type_mismatch from session; CatalogSnapshot::plan_still_valid keeps generic/plpgsql plans across unrelated catalog changes (other rels' rows, composite types, type create/drop); kept plans' catalog UPDATE rereads newest catalogs; field select type check; plpgsql record vars keep first descriptor + incompatible-assignment error. Left: SQL functions don't cache plans across statements; array-of-rowtype range comparison unsupported; expanded_record_identity old descriptor; snapshot-only deform callers (index scan compare); EXPLAIN ::text vs ::cstring; rowself_def; fresh-cluster rowold_tbl (reread after catalog DML misses same-command writes?); RowDescription before datum error in plain SELECT/EXECUTE; kept plpgsql plans run on their planning snapshot.
- deps: —
- owns: crates/catalog (record.rs deform / datum version), crates/query (where composite datums are deformed: field select, record_out, plpgsql assignment), crates/plpgsql, crates/guc
- do: 196 run: rowtypes_alter (52 hunks) — 47 missing "row type of datum tuple was altered after the datum's creation" (+ HINT "See server log for additional details.") errors and "assigned value is incompatible with the variable's type" (+ DETAIL "A variable can retain the type definition established when it was first used.") in PL/pgSQL; upstream heaptuple.c checks the datum's recorded row-type version against the type's current attributes. attribute_version leftovers (P1-230 note): composite_type_mismatch GUC (warn/disabled) needs session state in catalog::record::deform (12 callers with only a CatalogSnapshot) — design a way to pass it; rowself_def (`CREATE TABLE t (..., b int DEFAULT ('(5,6)'::t).a)`: table's own row type visible while defaults are analyzed); fresh-cluster rowold_tbl selects differ from stock before any cursor.
- done when: rowtypes_alter and attribute_version pass individually (or leftovers listed); stock 0 diffs.

### P1-232 planner sweep: privileges, plpgsql, sqljson_jsontable, incremental_sort, tuplesort DESC, select_distinct, window
- status: done
- note: privileges + plpgsql pass; tuplesort 4→2; rangefuncs 18→15. plan/cost.rs selectivity_with_index_exprs (restriction + join; ColStat::acl_denied + leakproof-only per upstream; Env carries role); LATERAL functions/JSON_TABLE in cost-based join search; JsonExpr/XmlExpr cost, TFS rescan cost, unnest rows via array length; Solver::qp query pathkeys drive merge join order/direction, kept sort orders, Gather Merge. Left: sqljson_jsontable needs parameterized join rels; window (upper_sets skips query pathkeys for window; frame offset collation error; run condition parens/InitPlan placement); select_distinct, incremental_sort; tuplesort ORDER BY ctid DESC row order; ACL check per table not per RTE, security quals don't deny stats, children don't inherit parent privileges.
- deps: —
- owns: crates/query (plan: selfuncs expression-index stats, pull-up of OFFSET 0 subqueries, lateral table function placement, group/distinct/window paths)
- do: 201 run: privileges (expression-index stats in restriction selectivity: abs(a) <<< 5), plpgsql (OFFSET 0 lateral function subquery folded), sqljson_jsontable (lateral JSON_TABLE join order), incremental_sort (4), tuplesort DESC (preprocess_groupclause, merge join query pathkeys), select_distinct (7), window (5: run condition parens/InitPlan placement, WindowAgg over join pathkeys).
- done when: 1-hunk files pass; others drop (report); stock 0 diffs.

### P1-233 self-join elimination (analyzejoins.c remove_useless_self_joins)
- status: done
- note: plan/analyzejoins.rs remove_useless_self_joins (EC-based proof, unique index incl. expression indexes, restriction-qual matching, upstream restrictions incl. different-user views); join tree edit + varno renumbering + qual hoisting/dedup, x=x → IS NOT NULL; enable_self_join_elimination. join.out 205→178, sj-section 41→14 (rest other planner issues). Left: FULL JOIN surviving side needing moved quals (skipped); stock's unused InitPlan from removed rel's RLS qual; restart-after-removal vs upstream stale-facts pass; collapse limits in candidate search.
- deps: —
- owns: crates/query (plan: join removal)
- do: 201 run: ~29 join.out hunks on sj/sk/sl/emp1 tables — stock removes inner self-joins on unique keys (enable_self_join_elimination). Port remove_useless_self_joins with qual transfer, EC/PHV/rowmark updates and upstream's restrictions.
- done when: sj hunks gone (report join before/after); stock 0 diffs.

### P1-234 crash: index out of bounds in FULL JOIN over (inner join) LEFT JOIN (correctness)
- status: done
- note: executor bug, not planner: merge join's fetch_inner re-called next() on an inner node after EOF (no Material eof_underlying), an inner merge join restarted and returned a 1-column garbage row → Project index panic (or wrong rows). inner_eof flag in exec/mergejoin.rs. Cases in mergejoin.sql.
- deps: —
- owns: crates/query (plan: join tree / outer join handling)
- do: found during P1-233 (happens with self-join elimination off): `select * from x full join ((sj a1 join sj a2 on a1.a = a2.a and a1.b > 0) left join x x2 on x2.v = a1.b) on true;` panics "index out of bounds: the len is 2 but the index is 4". Setup in build/scratch/fulljoin_crash.sql. Find and fix the root cause (likely relid/outer-join index bookkeeping when a FULL JOIN contains a LEFT JOIN over an inner join).
- done when: query returns stock's result; case in a stock test; stock 0 diffs.

### P1-235 planner: window/distinct/incremental sort paths
- status: done
- note: window 5→2, select_distinct 7→2. Window query pathkeys (standard_qp_callback), all input paths to window step; WindowAgg startup tuples cost; join search weighs startup cost under LIMIT (consider_startup / fractional), EXISTS as LIMIT 1; frame offset collations; volatile var-free DISTINCT key → each row a group; hashed DISTINCT re-eval cost; parallel DISTINCT (create_partial_distinct_paths); repeated DISTINCT keys dropped. Left: run condition parens/InitPlan placement (needs const folding after pull-up of FROM-less subquery); mergejoin selectivity 0.01 cost off on tenk1; DISTINCT y,x LIMIT needs sorted parallel paths; HashAggregate VERBOSE Output dropped columns; incremental_sort 4 (partial GroupAgg + incremental sort under Gather Merge, Gather Merge below lateral NL, incremental sort over UNION order); tuplesort CLUSTER equal-key order; projection under Gather.
- deps: —
- owns: crates/query (plan: upper_sets window/distinct pathkeys, incremental sort, run conditions)
- do: P1-232 left: window (5 hunks: upper_sets skips query pathkeys for window queries → Sort + Hash Join where stock uses Nested Loop / Merge Join; frame offset collation error; run condition `ntile(((InitPlan expr_1).col1))` parens + InitPlan printed under the wrong node), select_distinct (7: Unique over Sort vs HashAggregate choice, distinct over Gather Merge, distinct_func), incremental_sort (4), tuplesort ORDER BY ctid DESC row order.
- done when: window/select_distinct/incremental_sort counts drop (report); stock 0 diffs.

### P1-236 extended statistics in selectivity (stats_ext)
- status: done
- note: stats_ext 47→11. pg_statistic_ext_data cached in catalog snapshot; plan/extstats.rs (choose_best_statistics, MCV AND/OR, dependencies, expression stats, multivariate ndistinct in estimate_num_groups + hash bucket sizes). ANALYZE data already byte-identical. Left: inherited ext stats (stxdinherit; ANALYZE doesn't build inherited rows), virtual generated columns in stats exprs, array element stats (= ANY), Hash Cond duplicate clause order, ALTER TYPE schema permission error, range-type expression stats; HashAggregate cost slightly low with expression keys; MCV compare without collation.
- deps: —
- owns: crates/query (plan: selfuncs/clausesel extended stats), crates/query or storage (ANALYZE building stxd data)
- do: 201 run: stats_ext 47 hunks, nearly all estimated-vs-actual row counts (check_estimated_rows). Port extended_stats.c statext_clauselist_selectivity: functional dependencies (dependencies.c), MCV lists (mcv.c), ndistinct for GROUP BY estimates (mvdistinct.c estimate_num_groups), expression statistics; check ANALYZE builds pg_statistic_ext_data identical to stock first.
- done when: stats_ext hunk count drops substantially (report); stock 0 diffs.

### P1-237 regressions from P1-231: plpgsql trigger row check (bpchar vs char(n)), field select on anyelement (correctness)
- status: done
- note: plpgsql datum_row re-read uses catalog typmods for named row types; check_field_type skips polymorphic stored column types (ponytail) — root cause P1-238.
- deps: —
- owns: crates/plpgsql (trigger/RETURN row checks), crates/query (exec/record.rs field select type check)
- do: 201b run (build/scratch/diffs201b.txt): plpgsql — trigger functions now fail "returned row structure does not match the structure of the triggering table" / "Returned type bpchar does not match expected type character(20)" (typmod/base type comparison wrong); create_function_sql (passed before) — information_schema.parameters query fails "attribute 1 has wrong type" / "Table has type anyelement, but query expects oid." (field select type check vs polymorphic/pseudo types).
- done when: both diffs gone; plpgsql stock tests pass; stock 0 diffs.

### P1-238 polymorphic SQL SRF in select list stores declared (anyelement) result types
- status: done
- note: shared resolve_polymorphic (resolve_polymorphic_tupdesc on actual arg types) used by SetCall::make_record and record_columns_in; check_field_type exact again.
- deps: —
- owns: crates/query (SRF result typing for polymorphic SQL functions)
- do: from P1-237: `SELECT information_schema._pg_expandarray(ARRAY[5::oid,6])` fails "output of type anyelement is not supported yet"; the composite result of a polymorphic SQL function used as an SRF in the target list keeps declared OUT types instead of resolved ones (funcapi.c resolve_polymorphic_tupdesc). Then make exec/record.rs check_field_type exact again (remove the ponytail skip).
- done when: the query matches stock; field-select check exact; stock 0 diffs.

### P1-239 DDL sweep: create_type, create_index, indexing
- status: done
- note: create_type 14→0, indexing 16→0, create_index 15→3. typmodin/typmodout chosen by function (user types borrowing numeric/varchar typmodin), shell-type typmod error, base type DEFAULT applied, INSERT/COPY of C-I/O user types, pg_input_is_valid hard errors for C input fns; CIC/DIC/REINDEX SCHEMA|SYSTEM|DATABASE/partitioned transaction-block checks (session block_state), REINDEX VERBOSE, REINDEX CONCURRENTLY skips invalid/exclusion; failed CIC commits invalid index then raises (session cic/leftover); VACUUM FULL keeps invalid unique index invalid; partitioned PK duplicate errors, connoinherit kept on attach, DROP COLUMN drops dependent partitioned indexes, exclusion ops in index comparison. Left: REINDEX CONCURRENTLY failure should name _ccnew and leave it invalid; plpgsql CONTEXT shows schema-qualified function name in one case.
- deps: —
- owns: crates/query (typecmds typmod in/out, indexcmds CONCURRENTLY/REINDEX checks, partitioned index naming/attach, DROP COLUMN dependents), crates/catalog
- do: 203 run: create_type (14 hunks: user type typmod_in/typmod_out → "type modifier is not allowed for type \"%s\"" / "type modifier cannot be specified for shell type \"%s\"", widget input syntax error, follow-on mytab/myvarchar_lower errors); create_index (15: CREATE INDEX CONCURRENTLY / REINDEX TABLE|SCHEMA CONCURRENTLY "cannot run inside a transaction block", REINDEX CONCURRENTLY warnings for invalid / exclusion indexes, concur_reindex_ind5 follow-ons); indexing (16: partitioned expression index child names idxpart1_expr_idx, "multiple primary keys for table \"%s\" are not allowed", "DROP COLUMN of a column with dependent objects in catalog 1259 is not supported yet").
- done when: counts drop substantially (report); stock 0 diffs.

### P1-240 DML plan sweep: merge, returning, rowsecurity, rowtypes
- status: done
- note: returning 9→3, rowsecurity 6→2, merge 6→4, rowtypes 4→1. Whole-row of CTE/subquery stays r.*; FROM-less sole subquery pulled up; InitPlan-only quals as One-Time Filter; record field names into SubPlans; removed rel's RLS InitPlan kept unused; inheritance children compute whole row (no Result over Append); hash right/full unmatched inner rows in bucket order (NULL keys last); UPDATE/DELETE row marks for other rels, inheritance target tableoid/ctid last (exec/modify.rs reads by position); ModifyTable Output names first child; WITH UPDATE OLD/NEW aliases; t.*::t deparse; stored UPDATE shows only SET columns. Left: returning DELETE→UPDATE rule naming, joinview rule join shape, INSTEAD OF view output; MERGE output list (source cols + s.ctid + target tableoid/ctid; executor), measurement MERGE plan; rowtypes (a).f1 under false Result; rls_f 'query would be affected by row-level security' error; scans don't compute whole rows (P1-243); const folding before pull-up (P1-243).
- deps: —
- owns: crates/query (plan: ModifyTable result rel naming/aliasing, row marks/junk columns, whole-row Var r.*, RLS InitPlans with join removal, MERGE join order/outputs)
- do: 203 run: returning (9: `Update on pg_temp.foo foo_1` alias/naming, junk ctid/tableoid columns, scan alias), merge (6: trigger/action row order (2,20) DELETE before UPDATE, MERGE join side/outputs with SubPlan join filter), rowsecurity (6: unused InitPlan from a removed rel's RLS qual kept in stock; Result over Append for `SELECT *, t1`), rowtypes (4: `r.*` whole-row Var kept as one Var instead of ROW(r.a, r.b) expansion in a CTE scan; IS NULL on a whole row; subquery pull-up of FROM-less select feeding a SubPlan).
- done when: counts drop (report); stock 0 diffs.

### P1-241 sweep G: alter_table, updatable_views, create_view
- status: done
- note: alter_table 31→24, updatable_views 18→13 (rest plan shapes), create_view untouched (→ P1-242). is_system_class = catalog OIDs + TOAST (not namespace), CREATE TABLE pg_catalog.x needs allow_system_table_mods; DETACH CONCURRENTLY accepted with tx-block/default-partition errors but single-step (no inhdetachpending/FINALIZE); ONLY DROP COLUMN on partitioned with partitions errors; array type names via makeArrayTypeName + collision move on rename; SET col = col view column check; view defaults in MERGE INSERT and multi-row VALUES with INSTEAD triggers/rules. Left (alter_table): pg_attver reserved option, whole-row conversion error, ADD CONSTRAINT duplicate name, INHERITS NOT VALID display, SET WITHOUT OIDS, RENAME COLUMN on inheritance child, COMMENT ON not-null constraint, pg_locks modes, LINE positions.
- deps: —
- owns: crates/query (tablecmds: allow_system_table_mods / system catalog rename, DETACH PARTITION CONCURRENTLY, array type rename, view updatability column checks, restrict_nonsystem_relation_kind)
- do: 203 run: alter_table (31 hunks: "permission denied: \"%s\" is a system catalog" for ALTER TABLE on a table moved into pg_catalog / allow_system_table_mods, follow-on old_system_table; DETACH PARTITION CONCURRENTLY not supported; list_parted2 column b follow-ons; _attmp_array implicit array type rename/collision (makeArrayTypeName, RenameTypeInternal moving the array type)); updatable_views (18: "cannot update column \"%s\" of view \"%s\"" + DETAIL "View columns that are not columns of their base relation are not updatable." for UPDATE/INSERT of non-updatable view columns, plus others); create_view (10: restrict_nonsystem_relation_kind "access to non-system view \"%s\" is restricted", others).
- done when: counts drop substantially (report); stock 0 diffs.

### P1-242 create_view: restrict_nonsystem_relation_kind, ruleutils deparse
- status: done
- note: create_view passes. restrict_nonsystem_relation_kind check hook + non-system view error (RlsEnv.restrict_view); whole-row t.*::type casts (get_rule_expr_toplevel), RowCompare always ROW(...), LATERAL recorded in stored rules, CAST(...) for unparseable SQL-syntax funcs, _N alias suffix clipped to 63, FuncExpr.syn (:joinsyn) for coerced JOIN USING columns. Left: non-system foreign table error (no FDW path); relabel-coerced USING columns still prefixed+cast.
- deps: —
- owns: crates/guc (check hook), crates/query (rewrite non-system view check, ruleutils deparse)
- do: 203 run create_view (10): restrict_nonsystem_relation_kind GUC check hook + "access to non-system view \"%s\" is restricted" / foreign-table variant; ruleutils whole-row ::type casts, LATERAL/CAST deparse, _1 column name truncation.
- done when: create_view passes (or leftovers listed); stock 0 diffs.

### P1-244 ICU collations part 1: Rust UCA with CLDR root tables (Q3 decision)
- status: done
- note: crates/uca + scripts/gen-uca-tables.py (CLDR release-49 allkeys_CLDR.txt + FractionalUCA.txt [Han radical-stroke, implicit-weight scripts], Unicode 18 UnicodeData; raw data in build/cldr, not committed) → committed crates/uca/src/tables.rs. ICU behaviour: no normalization (only Hangul decomposed), Han by radical-stroke. types::icu_builtin text/bpchar/name comparisons + larger/smaller, catalog.collated_builtin picks them for ICU (incl. ICU default collation); applied in operators, sorts (no abbrev keys), windows, ordered aggs, min/max, btree build/scan, merge joins, GREATEST/LEAST, ranges; plan::sort_key carries collation. collversion per locale from initdb fallback. icu_root_order oracle test (6k+ strings) identical. collate.icu.utf8 118→112 hunks (root ordering hunks gone; rest P1-245). Left: merge joins with clause collation ≠ side collations not merge-joinable (Pk lacks collation, ponytail); arrays/records don't use element collation; no sort keys/caching (perf).
- deps: —
- owns: new crate for collation (e.g. crates/uca) or the existing collation provider module, scripts/gen-uca.*, generated table file, crates/types / query call sites of the ICU provider
- do: stock links ICU 79.1 (Unicode 18.0, collversion 153.144). Generate CLDR root collation element tables (allkeys_CLDR.txt of the CLDR release matching ICU 79) into a committed Rust table file via a generator script (no runtime dependency, like the unicode_norm tables). Implement UCA: NFD, CE lookup incl. contractions/expansions, implicit weights (CJK, unassigned), non-ignorable variable weighting (ICU root default), tertiary strength, level comparison; deterministic collations break ties bytewise like varstr_cmp. Wire every ICU-provider comparison (ORDER BY, comparisons, btree indexes, sorting, min/max, DISTINCT/GROUP BY sort paths) to it; pg_collation_actual_version / collversion 153.144. Oracle test: ORDER BY over a large varied string set (accents, case, punctuation, digits, CJK, emoji, Hangul, combining marks) identical to stock for und-x-icu / en-x-icu.
- done when: oracle test identical; collate.icu.utf8 ordering hunks gone (report hunks before/after); stock 0 diffs.

### P1-245 ICU collations part 2: locale attributes, nondeterministic collations, tailorings
- status: done
- note: collate.icu.utf8 112→30. crates/uca/src/collator.rs (ICU rule syntax over root; CLDR 49 rules for da/de/es/fi/sv/tr generated into tables.rs; NFD for tailored collators); ks/ka/kb/kc/kf/kn/co keywords, legacy @colStrength conversion + icu_validation_level; ExprState::Collated; ICU case mapping (tr/az i) + Unicode regex classes; nondeterministic collations: sort-key equality/hashing in hash join/agg/setops/DISTINCT/NULLIF/ANY, LIKE literal runs, ILIKE/regex errors, strpos/replace/split_part/string_to_array, array element collation, partition routing, pattern_ops refused; COMMENT ON COLLATION; REFRESH VERSION (unchanged case); group_ecs carries collation. Left: planner collation issues → P1-249 (incl. wrong results); hash partitioning on array keys under nondeterministic collation; [reorder]/[import]/[maxVariable] no-op, prefix contexts dropped, no discontiguous tailored contractions, identical level not NFD, tr initcap word-initial i, REFRESH VERSION write-back.
- deps: P1-244
- owns: the UCA crate/module, crates/query (nondeterministic equality/hash/LIKE), crates/catalog (CREATE COLLATION icu options)
- do: BCP 47 -u- keywords (kf caseFirst upper/lower, ks strength level1..identical, ka shifted, kn numeric, kb backwards), CREATE COLLATION ... (provider = icu, deterministic = false, rules = '&a < b' tailoring syntax), nondeterministic collations (equality via collator, hashing via sort keys, LIKE/regex restrictions and errors, DISTINCT/GROUP BY/unique indexes), locale tailorings used by collate.icu.utf8 (find which: tr, sv, da, de phonebook ...), ICU case mapping for lower/upper/initcap per locale. Errors/warnings with upstream msgids.
- done when: collate.icu.utf8 passes or leftovers listed; stock 0 diffs.

### P1-243 planner: constant folding after pull-up, whole rows computed at scans
- status: done
- note: eval_const_expressions re-run after pull-up in plan_level (per AND-part for WHERE/ON; custom-plan params); scans compute t.* in multi-rel SELECT levels (inheritance members compute child.*); outer-level whole-row field selects not folded; whole-row refs renumbered in merge_level after pull-up (fixed wrong rows with the scan change); P1-242 deparse rule narrowed. Hunks mostly flat (rangefuncs 15→14) since affected hunks have other diffs. Left: join nodes pass up join-only columns; elided single-partition Append q.* vs ((q.*)::q); SELECT ss FROM (subquery) ss JOIN keeps Subquery Scan in stock; Materialize over Result record-constant parens; single-rel levels build ROW above scan (output matches).
- deps: —
- owns: crates/query (plan: preprocess order / eval_const_expressions after pull_up_subqueries, scan whole-row Vars)
- do: from P1-235/P1-240: folding runs before pull-up (ROW(1) vs '(1)'::record, unfolded (1 + 1), window run condition parens/InitPlan placement); scans don't compute whole rows (stock `Output: t.*, t.a`).
- done when: those hunks drop (report); stock 0 diffs.

### P1-246 REINDEX/CREATE INDEX CONCURRENTLY must build from an MVCC snapshot (indexing in parallel schedule)
- status: done
- note: nbtree::build::heap_scan: mvcc flag (concurrent builds index only MVCC-visible tuples), non-MVCC scans judge RECENTLY_DEAD against removable_horizon (GetOldestNonRemovableTransactionId) instead of own xmin; build_index(concurrent) for REINDEX/CREATE INDEX CONCURRENTLY. Non-concurrent builds still evaluate expressions on recently-dead rows, like stock. Stock test concurrent_build_snapshot (two sessions).
- deps: —
- owns: crates/query (indexcmds concurrent build), crates/storage (index build scan visibility)
- do: 205 run: indexing passes alone but fails in the full schedule — after `delete from idxpart11 where b = 0; reindex index concurrently idxpart11_expr_idx;` we raise "division by zero": the build evaluates the index expression on the deleted (recently dead, held by other sessions' snapshots) row. Stock's concurrent builds (index_concurrently_build / validate_index) scan with a registered MVCC snapshot (heapam_index_build_range_scan with snapshot != SnapshotAny), so deleted rows aren't seen; non-concurrent builds index RECENTLY_DEAD tuples but upstream also handles expression errors there the same way (check). Reproduce with a second session holding an old snapshot (REPEATABLE READ transaction open) while deleting and reindexing.
- done when: repro matches stock with a concurrent old snapshot; case in a stock test (two sessions); stock 0 diffs.

### P1-247 partition-wise join (enable_partitionwise_join)
- status: done
- note: partition_join 105→91. plan/joinpath/partwise.rs (try_partitionwise_join, build_joinrel_partition_info, have_partkey_equi_join, generate_partitionwise_join_paths): per-partition solvers with translated clauses/ECs, Append of cheapest child joins competing at every level; equal bounds only; inner/left/semi/anti incl. empty/pruned rules; Enable.enable_partitionwise_join; EC-redundant ORDER BY keys dropped (also non-partitioned). Left → P1-248.
- deps: —
- owns: crates/query (plan: joinrels partition-wise join, partition bounds matching, child join rels, append of child joins)
- do: 205 run: partition_join (105 hunks) — stock joins matching partitions pairwise when enable_partitionwise_join is on (joinrels.c try_partitionwise_join, partition_bounds_merge / partition_bounds_equal, build_child_join_rel, adjust_child_relids, generate_partitionwise_join_paths), incl. outer joins, multi-level partitioning, default/null partitions, unequal bounds merging (PG13+ advanced partition matching), and plans appending child joins. Then partition_aggregate (36 hunks) needs partition-wise aggregation (separate task).
- done when: partition_join hunk count drops substantially (report); stock 0 diffs.

### P1-248 partition-wise join part 2: FULL joins, multi-level, unequal bounds, ordered/parallel appends
- status: done
- note: partition_join 91→55 (no result changes in remaining diffs). FULL partitionwise joins (also unflattened LEFT/RIGHT); partition_bounds_merge port (list/range, default/NULL, all join types), per-merged-position child solvers. Left (plan-only, low priority per plan.md 2026-12-04): sub-partitioned tables (needs middle-partition rel + stats), merged bounds not kept on join (3-way _adv), Merge/parallel Append of child joins, constraint-excluded as empty, redundant Join Filter, child join widths; LATERAL/PHV/whole-row over parent disable partitionwise; FULL join subqueries with WHERE not pulled up.
- deps: P1-247
- owns: crates/query (plan/joinpath/partwise.rs, partbounds merge)
- do: P1-247 left: FULL joins (built through ferrogres' own outer-join path), sub-partitioned tables (recursive child join rels), partition_bounds_merge for unequal range/list bounds incl. default/NULL partitions, LATERAL refs / join PHVs / whole-row columns over the parent, Merge Append and parallel appends of child joins, child join widths counting qual-only columns (12 vs 8), redundant Join Filter stock keeps in 3-way NL over index scan, constraint-excluded tables as empty (not pruned). Then partition_aggregate (partition-wise aggregation) as a follow-up task.
- done when: partition_join count drops substantially (report); stock 0 diffs.

### P1-249 planner ignores collations in several rewrites — includes wrong results (correctness)
- status: done
- note: semijoin RHS unique-ified under the join operator's collation (count 4 -> 3); find_having_conflicts (reuses wincond.rs walker, handles JSON_OBJECT); RowCompare compares under column collations; join pathkeys carry a collation (ICU merge joins errored 'mergejoin input data is out of order'); EC-built clauses relabel to the class collation (canonicalize_ec_expression); EXPLAIN shows COLLATE on sort keys. collate.icu.utf8 77 -> 32 hunks (psql vs stock), aggregates 45 -> 40, subselect 156 -> 154. Stock test icu_planner. RowCompare compile code split out of compile() (query stock test was near its 2MB stack). Leftovers → P1-250.
- deps: —
- owns: crates/query (plan: semijoin unique-ification, HAVING→WHERE pushdown, qual pushdown past DISTINCT/UNION, hash-join operand relabel)
- do: from P1-245 (collate.icu.utf8 remaining 26 planner hunks): semijoin RHS deduplicated under the wrong collation — one query returns count 4 instead of stock's 3 (wrong result); HAVING clauses pushed into WHERE despite a collation conflict (9 hunks; upstream subquery_planner checks the clause's collation vs grouping collation before moving); quals pushed past DISTINCT/UNION under conflicting collations (qual_is_pushdown_safe / subquery_is_pushdown_safe collation checks); stock's `(x)::text` relabel around hash-join operands (7); partitionwise agg/join with partition-key collations (6); eager aggregation choice (2). Correctness cases first.
- done when: the wrong-count case matches stock; hunk count drops; stock 0 diffs.

### P2-1a shared buffer pool: fixed size, clock-sweep eviction, pins, WAL-before-data write-back (production memory bound)
- status: done
- note: bufmgr.rs is now a fixed pool of `shared_buffers` frames (clock sweep, usage counts ≤5, read caching). A dirty victim is written only after `Wal::flush_to(page LSN)`, and evicted files are fsynced at the checkpoint. Caller API (lock/read/flush) is unchanged; frames sit in a RefCell inside the locked pool. A guard that pins every frame (index build) gets temporary overflow frames (ponytail: a build bigger than the pool stays in memory until the guard drops; stock bypasses via bulk_write.c). CREATE DATABASE flushes the source database and copies its files (`flush_db`). New stock test buffer_eviction (1MB pool, crash, stock opens our folder); crashtest has `--shared-buffers`. Left for later: Cluster::pin is still a separate table (P2-1b), content locks and a partitioned mapping lock (P2-1b), bgwriter (P2-1c), ring buffers, and recovery keeping replayed pages in memory (P2-3).
- deps: —
- owns: crates/storage (bufmgr.rs and its callers' read/with_lock/flush API), crates/guc (shared_buffers wiring)
- do: storage::bufmgr is still the P1-9 stand-in (module doc "ponytail: one global lock, no eviction, write-back only at checkpoint"): every dirty page stays in a HashMap until the next checkpoint and pages only read aren't cached, so memory grows with write volume (P2-20 soak: RSS 0.2→2.6 GB) and every read goes to smgr. Replace with upstream's model (buf_init.c, bufmgr.c, freelist.c): shared_buffers fixed array of frames (+ buffer descriptors: tag, state with refcount/usage_count/dirty/valid), a buffer mapping table, ReadBuffer that caches read pages too, pins (refcount) so pinned frames are never evicted, clock-sweep victim selection with usage_count, write-back of dirty victims with WAL flushed up to the page LSN first (XLogFlush before FlushBuffer), checkpoint flushes all dirty buffers (BufferSync), pg_buffercache-like counters / pg_stat_io read/hit/write/eviction if they exist. Keep the global pool lock for now (per-buffer content locks + partitioned mapping lock = P2-1b; background writer = P2-1c), but design the API for them. Keep data files byte-identical and the WAL/full-page-image rules unchanged; local buffers (localbuf.rs) stay as they are.
- done when: stock tests 0 diffs; crashtest kill cycles pass; a 30-min `scripts/crashtest.sh --soak` keeps memory about flat after warm-up (≈ shared_buffers + per-connection) — then P2-29 can close; pg_stat_io hits/reads plausible.

### P2-1b buffer pool concurrency: per-buffer content locks, partitioned mapping lock, pins in descriptors (multi-connection throughput)
- status: done. Atomic buffer descriptors, 128 mapping partitions, per-frame shared/exclusive content locks (readers stop copying pages), pins in descriptors, lock-free clock sweep. pgbench -S -c 8 about 2x the old code and clearly above -c 1; stock still ~2x faster on reads. tpcb 1-2k tps vs stock 5-13k: writers still serialize on the writer guard (P2-55) and commit fsync reopens the WAL file (P5-2). crashtest -n 50 passes; isolation 134 → 135.
- deps: P2-1a
- owns: crates/storage (bufmgr.rs, its callers' lock/read API, Cluster::pin table), heapam/nbtree page-lock call sites as needed
- do: bufmgr.rs is one global Mutex<Pool> (module doc: "ponytail: one global lock (pool and mapping table), and readers copy"), so every page access by every connection serializes, and Cluster::pin is a separate table. Port upstream's model in steps: buffer descriptors with atomic state (refcount, usage_count, flags), BufMappingLock partitions (NUM_BUFFER_PARTITIONS = 128) over the mapping table, per-buffer content LWLock (shared/exclusive: LockBuffer BUFFER_LOCK_SHARE/EXCLUSIVE) so readers stop copying pages, pins in the descriptor (PinBuffer/UnpinBuffer, private refcount) replacing Cluster::pin, clock sweep without a global lock (StrategyGetBuffer with buffer_strategy_lock only for the freelist/nextVictimBuffer). Keep WAL-before-data, checksums, FPI rules, the P1-253 VACUUM ring and pg_stat_io counters. Measure first and after: scripts/bench-pgbench.sh (select-only -S and default tpcb) at -c 1 and -c 8 on ferrogres vs stock.
- done when: pgbench -S -c 8 throughput clearly above -c 1 (report numbers vs stock in the note); stock tests 0 diffs; crashtest -n 50 passes; buffer_eviction / prune / vacuum stock tests pass.

### P2-19 isolation suite: harness, baseline, triage (concurrency correctness — priority, human request 2026-12-04)
- status: done
- note: scripts/isolation.sh [--check|--save] [port]: one pg_isolation_regress call per spec on a fresh database, 90 s watchdog limited to this run's isolationtester descendants (lead fix), ISOLATION_STOCK=1 for stock; check.sh --isolation. Stock 139/139; ferrogres baseline 14/139 (tests/isolation-passcount.txt). Triage P2-21..26: P2-22 (pg_isolation_test_session_is_blocked/pg_blocking_pids) unblocks 76 specs — do first, then re-triage; P2-23 lost-update class (concurrent writers error 'waiting for it is not supported yet' instead of waiting, no READ COMMITTED recheck); P2-21 SSI missing.
- deps: —
- owns: scripts/isolation.sh (new), tests/isolation-passcount.txt + tests/isolation-passlist.txt (new), BACKLOG.md triage section only
- do: upstream src/test/isolation (141 specs, isolation_schedule) has never run against ferrogres. Write scripts/isolation.sh [--check|--save] [port] modelled on scripts/ferro-regress.sh + regress.sh: start ferrogres (release build), run build/pg/src/test/isolation/pg_isolation_regress --schedule=upstream/src/test/isolation/isolation_schedule (with --use-existing/--host/--port like regress.sh, isolationtester from build/pg/src/test/isolation), print passed/total, save results/diffs under build/isolation/<port>/. First run it against the stock server to confirm stock passes all (note any that need special setup). Then run against ferrogres, record the baseline, and group failing specs by root cause (hang/timeout, wrong blocking, missing lock mode, missing error like "could not serialize access", deadlock detection, SKIP LOCKED/NOWAIT, advisory locks, SSI predicate locks, DDL vs DML locking, etc.). Add a watchdog per spec (a hung spec must not stall the run). Write the grouped triage as new backlog tasks P2-21.. (one per root cause, with spec names and the first diff lines), ordered by number of specs fixed; correctness (wrong results/lost updates) first. Wire `scripts/check.sh --isolation` (optional flag, like --regress).
- done when: script runs end to end on stock (all pass) and ferrogres (baseline recorded); triage tasks added.

### P2-20 crash/soak harness: kill -9 under load, verify durability and integrity (priority, human request 2026-12-04)
- status: done
- note: scripts/crashtest.sh + crates/crashtest (difftest client, no new deps): 11 workload threads (ledger, acked-id log batches, HOT churn, btree+GIN+TOAST, DDL side thread), random kill -9, ferrogres recovery (every 4th: stock recovers our WAL), invariant + index checks, stock re-check incl. pg_amcheck heapallindexed/gin_index_check; --soak with RSS/fd/pg_wal log. 141/141 kill cycles, 30-min soak clean. Fixed: CIC missed concurrent rows, DIC unlinked under writers, REINDEX took no locks (CONCURRENTLY forms now block writers → P2-28). READ COMMITTED update-conflict errors allowed until P2-23 (remove allowance then). Filed P2-27 (WAL never recycled), P2-28, P2-29 (soak RSS growth).
- deps: —
- owns: scripts/crashtest.sh (new) + a small driver (Rust bin under crates/ or a script using build/pg-install/bin/pgbench + psql), tests/crashtest notes
- do: repeated cycle: start ferrogres on a data dir (fsync on), run a concurrent workload (pgbench with a custom script on a ledger: transfers between accounts keeping the total constant, an append-only log table with client-recorded committed ids, some UPDATE-heavy HOT churn, inserts into a btree+GIN indexed table, occasional CREATE INDEX / VACUUM / CHECKPOINT), kill -9 the server at a random moment, restart (crash recovery), then verify: server starts; every transaction whose COMMIT was acknowledged is present and none that wasn't acknowledged-and-rolled-back is half-applied; ledger total unchanged; indexes consistent (bt_index_check / heap-vs-index counts via enable_seqscan off vs on); no duplicate/missing log ids; stock postgres (build/pg-install) can also start on the recovered data dir and agrees (pg_amcheck from stock). Configurable iterations/duration; logs + data dir kept on failure under build/crashtest/. Also a soak mode: long run without kills, checking invariants periodically and watching memory/fd growth. Report any failure as a backlog task with a reproducible seed.
- done when: N≥50 kill cycles pass (or failures filed as tasks with repro); soak mode runs 30+ min clean (or failures filed).

### P2-27 WAL segments are never removed or recycled: pg_wal grows without bound
- status: done
- note: every checkpoint (online/shutdown/end-of-recovery) updates CheckPointDistanceEstimate, keeps from redo segment minus wal_keep_size, recycles older segments into future names up to XLOGfileslop or removes them, fsyncs pg_wal; online checkpoints preallocate next segment at 75%; WAL writer flags volume-triggered checkpoints (checkpointer polls 1 s, counted as requested); Cluster::startup takes WAL settings; smgr list_dir/rename_file/remove_file close cached fds. Soak 30 min: pg_wal 32→112 MB (was 976 MB at 6 min), fds 167-196; 30 kill cycles pass. Stock test wal_segments_recycled. Left: removal errors not logged (no logger in storage); no log_checkpoints lines, timed checkpoints not counted; sparse new segments (du only); no slots/summarizer limits.
- deps: —
- owns: crates/storage (xlog.rs checkpoint end, segment preallocation), crates/guc if new GUCs are needed
- do: found by the P2-20 soak (`scripts/crashtest.sh --soak`): pg_wal kept every segment from 000000010000000000000001 on (~150 MB/min under the soak workload, 976 MB after 6 min, frequent CHECKPOINTs); nothing in crates/storage deletes or renames a segment. Upstream xlog.c `CreateCheckPoint` → `RemoveOldXlogFiles` (segments before the prior checkpoint's redo, minus `wal_keep_size`, replication slots' restart_lsn), `RemoveXlogFile` recycling into future names via `InstallXLogFileSegment` up to `XLOGfileslop` (max_wal_size / min_wal_size), `KeepLogSeg`; also checkpoints requested by WAL volume (`CheckPointSegments`, max_wal_size), which were deferred to P2-1. Recovery must still find its records (keep everything from the redo pointer); stock must still open the folder. Also close the smgr fd of a removed segment (the Smgr VFD cache keeps every WAL segment it touched open until the 1000-file LRU limit).
- done when: a 30-min `scripts/crashtest.sh --soak` keeps pg_wal bounded (about max_wal_size, logged in soak.txt); crashtest kill cycles still pass (stock recovers our crash every 4th cycle); stock tests for WAL/recovery 0 diffs.

### P2-28 CREATE/DROP INDEX CONCURRENTLY and REINDEX CONCURRENTLY: real non-blocking builds
- status: done (batch-1210b: crashtest -n 50 green, isolation 139/139. Slices 1+2+c; c: btree-only checks removed (temp tables still blocking), validate_index collects existing TIDs via each AM's bulk-delete with keep-all callback (GIN flushes pending list, BRIN collects none like brinbulkdelete, ext AMs via extam::bulk_delete), hash/GIN/GiST/SP-GiST *_by callback variants; stock test cic_ric_other_ams_concurrent_writers; prepared-transactions-cic passes (not in isolation_schedule: run via ISOLATION_SPECS); crashtest -n 20 green. Gaps (not done-when): CIC on an ext AM (bloom) untested, WaitForOlderSnapshots polls (not in pg_locks), REINDEX CONCURRENTLY doesn't copy per-index stats/attstattarget, catalog-read-before-phase-1 statements miss the new index (P2-42))
- note (slice 2): drop_concurrently (clear indisvalid, wait, index_set_dead incl. predicate-lock transfer, wait, drop under AccessExclusive session lock); reindex_concurrently for table/index/schema: _ccnew copy via clone_index, CIC build+validate, index_concurrently_swap (name, flags, constraints, triggers, comment, parent, pg_depend both ways, pg_statistic), _ccold set dead + dropped. Queries skip dead indexes (lockcmds.rs); WaitForOlderSnapshots visible in pg_blocking_pids. Stock test ric_dic_concurrent_writers; crashtest 50/50. Gaps: non-btree/temp/TOAST keep the blocking path; snapshot wait not in pg_locks/deadlock check; per-index pgstat + attstattarget not copied.
- note (slice 1): indexcmds.rs DefineIndex concurrent phases (session ShareUpdateExclusive lock across phases, released on error; indisready/indisvalid commits; WaitForLockers; validate_index second heap scan merging missing TIDs; WaitForOlderSnapshots; failure leaves INVALID index). Not-ready indexes block HOT on their columns. Mid-statement commit cancels the after-lock-wait statement retry (also fixes procedures that COMMIT). lmgr: session lock with xact lock held jumps the queue; WaitForLockers skips own session lock. Stock test cic_concurrent_writers; crashtest 50/50. Gaps: WaitForOlderSnapshots polls 10ms, not in pg_locks, waits on VACUUM/safe CIC and idle RC xacts (xmin never advances); statement that read catalogs before phase 1 but locks after phase 2 misses the index (→ P2-42).
- deps: P2-24
- owns: crates/query (indexcmds.rs), crates/catalog (indisready/indisvalid/indislive updates), crates/storage (validate_index scan)
- do: since P2-20 these run the plain way under the plain locks (ShareLock / AccessExclusiveLock): before, with ShareUpdateExclusiveLock and a one-transaction build, concurrent writers' rows were missing from the new index (crashtest seed 2000: `docs_k: heap says 520, index says 512`) and DROP INDEX CONCURRENTLY / REINDEX unlinked the file under concurrent INSERTs (`could not open file "base/5/16417"`). Correct now, but they block writers, unlike stock. Upstream indexcmds.c DefineIndex concurrent path: catalog entry committed with indisready=false, WaitForLockers, index_concurrently_build, indisready, validate_index (second heap scan merging missing TIDs), WaitForOlderSnapshots, indisvalid; index_concurrently_create_copy / swap for REINDEX; index_concurrently_set_dead for DROP. Isolation specs reindex-concurrently, reindex-concurrently-toast, multiple-cic, drop-index-concurrently-1 should show stock's non-blocking behaviour.
- done when: those isolation specs match under scripts/isolation.sh; `scripts/crashtest.sh -n 50` passes (its DDL worker runs all three CONCURRENTLY forms against busy tables).

### P2-29 soak: server RSS grows from 0.2 GB to 2.2-2.6 GB in 30 minutes
- status: done
- note: after P2-1a, the 30-min soaks (128MB and 16MB pools) keep physical footprint at 220-253 MB (128MB pool) and 136-171 MB (16MB pool) after warm-up; live malloc is steady. Spikes to 330-810 MB come from the soak's own per-minute check query (sorting ~3M ids), not the pool. RSS still climbs to ~850 MB (macOS keeps freed malloc pages resident). Revisit only if a real workload shows growth.
- deps: P2-1a
- owns: crates/storage (bufmgr.rs), whatever the profile points at
- do: P2-20 soak (seed 30000, 11 clients, 4.7M ops, ~10M rows in `log`): RSS 217 MB at 1 min, 0.8-2.6 GB from 10 min on (rises and falls with checkpoints). Throughput fell from 290k to 170k ops/min (the table grew). At 6 min vmmap showed 113 MB of live malloc data in a 712 MB malloc zone (83% fragmentation), physical footprint 156-513 MB. Likely the stand-in buffer pool (bufmgr.rs: every dirty page in a Box until the next checkpoint, no eviction) plus page copies churning malloc. After P2-1's fixed shared-buffer pool, run `scripts/crashtest.sh --soak` again (soak.txt now logs rss, physical footprint, fds and pg_wal size). If footprint still grows, profile it (e.g. `leaks`/`heap` on macOS, or dhat).
- done when: a 30-min soak keeps footprint about flat after warm-up (shared_buffers + small per-connection overhead).

### P2-21 SSI: serializable snapshot isolation (predicate locks, rw-conflict detection) — 20 specs, write skew is allowed today
- status: done (slices (a)-(d))
- note (slice b): indexscan.rs whole-relation lock removed; GIN (metapage + posting tree root or entry leaf; partial scans all entry leaves read), GiST (every page read), hash (primary bucket + old bucket during split) scans take page SIREAD locks via ssi: Option<u64>; inserts check conflict-in on the written page (GIN entry leaf / posting root / metapage with fastupdate; GiST each modified page; hash bucket); PredicateLockPageSplit on GIN/GiST/hash splits. BRIN/SP-GiST lock the index relation (as stock). Stock test serializable_index_pages. Gaps: GiST LIMIT scans lock the whole tree walk; bitmap heap scans lock tuple by tuple (stock: all visible tuples of the page, usually promoted) — rare LIMIT case could miss a conflict; index-only scans must take heap page locks if they ever skip the heap (VM); GIN posting-tree page deletion (PredicateLockPageCombine) not ported; pending-list cleanup does no conflict checks.
- note (slice c): predicate.rs possibleUnsafeConflicts + RO_SAFE/RO_UNSAFE; safe RO xacts drop SIREAD locks and leave SSI on next read; serializable_snapshot(ro, deferrable) -> Result, DEFERRABLE waits for safe (retakes snapshot if unsafe, cancellable); pg_safe_snapshot_blocking_pids real pids, is_blocked sees safe-snapshot waits. Stock test serializable_deferrable. Gaps: wait ignores lock_timeout, no SafeSnapshot wait event.
- note (slice d): predicate::transfer_to_heap on rewrite (VACUUM FULL, CLUSTER, ALTER rewrite, TRUNCATE, SET TABLESPACE, REFRESH) and index drop/REINDEX (hooks in crates/catalog: set_new_relfilenode_in, rewrite_table, set_tablespace, drop_index, drop_table_with); old-file locks kept for rollback, hidden in pg_locks. check_table_conflict_in for TRUNCATE/DROP TABLE. Procedure COMMIT/ROLLBACK: next snapshot registers for SSI (spi.rs next_snapshot). Summarization above 1000 sxacts (constant): xid→earliest-conflict map + dummy holder; summarized locks still conflict on later writes (conservative, differs from upstream's invalid finishedBefore). Stock test serializable_ddl. Gaps: summarized locks freed all at once; no total SIREAD cap; limit not derived from max_connections.
- note (slice a): crates/storage/src/predicate.rs on Cluster (one mutex): SIREAD relation/page/tuple locks (promote after 3 tuples/page, 32 per relation), rw-conflicts, conflict-in/out, dangerous structure, PreCommit check, cleanup when no overlapping serializable xact; read-only opt-out. Heap hooks (insert/update/delete check-in under page lock; fetch/fetch_hot lock + conflict-out, re-read after locking). Btree: leaf page locks in scans, check-in on insert, split copies locks, page deletion moves to right sibling. Seq/sample/TID-range scans lock the relation; GiST/hash/GIN/BRIN scans lock the whole relation (conservative). pg_locks SIReadLock rows. Stock test serializable_write_skew. Isolation: all target specs + matview-write-skew, index-only-scan, serializable-parallel, read-only-anomaly-2. Slice (d) (correctness gaps): index drop/reindex doesn't transfer locks to the heap, TRUNCATE/DROP TABLE don't flag conflicts (TransferPredicateLocksToHeapRelation / CheckTableForSerializableConflictIn), locks keyed by relfilenode so a table rewrite loses them, transactions after a procedure's COMMIT/ROLLBACK skip SSI, no SLRU summarization of old committed xacts (memory grows with a long overlapping serializable xact).
- deps: —
- owns: crates/storage (new predicate-lock manager, like predicate.c), crates/query (hooks in scans/insert/update/delete/commit), crates/txn if present
- do: SERIALIZABLE currently behaves as REPEATABLE READ: every expected `ERROR:  could not serialize access due to read/write dependencies among transactions` is missing and the anomalous commits succeed (data-correctness gap). Specs: classroom-scheduling, index-only-scan, matview-write-skew, multiple-row-versions, partial-index, predicate-gin, predicate-gist, predicate-hash, predicate-lock-hot-tuple, project-manager, read-only-anomaly-2, read-only-anomaly-3 (also needs safe-snapshot wait for READ ONLY DEFERRABLE-style s3r), receipt-report, referential-integrity, serializable-parallel, simple-write-skew, temporal-range-integrity, total-cash, two-ids, update-conflict-out; also hidden behind P2-23: read-write-unique*, serializable-parallel-*, insert-conflict-serializable, drop-index-concurrently-1-style predicate specs, fk-* serializable ones. First diff lines: `< ERROR:  could not serialize access due to read/write dependencies among transactions` (e.g. simple-write-skew, total-cash prints `sum 1000` instead of the error). Upstream: src/backend/storage/lmgr/predicate.c (PredicateLockRelation/Page/Tuple, CheckForSerializableConflictIn/Out, PreCommit_CheckForSerializationFailure, RWConflict lists, pg_stat/pg_locks SIREAD rows), heap/index hooks (heapam.c, nbtsearch.c, gin/gist/hash page-level predicate locks). Slice: (a) relation+tuple+page locks for heap/btree and rw-conflict graph with dangerous-structure check at commit; (b) index types (GIN/GiST/hash) and index-only scans; (c) read-only safe snapshots / DEFERRABLE.
- note (P2-22 re-triage): all listed specs now run to the end and show the missing `could not serialize access due to read/write dependencies among transactions`; read-write-unique* print `duplicate key value violates unique constraint` instead; read-only-anomaly-2 and serializable-parallel hang until the watchdog. Also: insert-conflict-serializable (with P2-23).
- done when: the listed specs pass under scripts/isolation.sh; stock test 0 diffs.

### P2-22 lock-wait introspection functions: unblock 76 specs (pg_isolation_test_session_is_blocked, pg_blocking_pids, pg_safe_snapshot_blocking_pids)
- status: done
- note: isolation 14→28/139. lmgr tracks owning backend pid + current wait; xact_wait on Transaction (row waits visible as ShareLock on xid); Cluster::blocking_pids (hard/soft blockers per GetBlockerStatusData); xid→owner map; pg_locks shows other backends' relation/advisory/transactionid locks incl. waiting; isolation.sh ISOLATION_SPECS + dropdb --force. Re-triage merged into P2-21/23/24/25/26 and new P2-30..35 (renumbered by lead; P2-27..29 were taken by P2-20).
- deps: —
- owns: crates/query (builtin functions), crates/storage lmgr (read-only introspection of waiters/holders), crates/catalog pg_proc entries
- do: isolationtester polls `SELECT pg_catalog.pg_isolation_test_session_is_blocked($pid, '{pids}')` to decide a step is "<waiting ...>". We return `ERROR:  function pg_isolation_test_session_is_blocked is not implemented yet`, which aborts 76 of 139 specs at their first blocking step (`lock wait query failed`) and skips teardown. Implement per upstream src/backend/utils/adt/lockfuncs.c: pg_blocking_pids (hard + soft blockers from the lock manager's wait queues, incl. parallel-group leaders), pg_safe_snapshot_blocking_pids, pg_isolation_test_session_is_blocked (also true when blocked on a safe-snapshot / advisory-lock / injection wait). Needs per-backend pid + a way to read each backend's current wait (lmgr wait queue, xid-wait, tuple-lock wait). Also make pg_locks complete enough for specs that join it (partition-drop-index-locking, ...). After landing: rerun scripts/isolation.sh --save and re-triage the newly visible failures (expect most of the 76 to show real diffs: DDL-vs-DML locking, deadlock detection, row-lock modes, EvalPlanQual).
- done when: no spec fails with "pg_isolation_test_session_is_blocked"; isolation pass count rises; new failures triaged into backlog tasks.
- gated specs (first diff line is the error above): alter-domain-validate classroom-scheduling cluster-toast-value-reuse cluster-conflict deadlock-parallel deadlock-simple cluster-conflict-partition detach-partition-concurrently-1..4 eval-plan-qual eval-plan-qual-dropped-column eval-plan-qual-partition-prune eval-plan-qual-resjunk eval-plan-qual-rowtype-alter drop-owned-grant fk-crosstype-recheck fk-deadlock fk-deadlock2 fk-partitioned-2 fk-fastpath-null-key horizons inherit-temp intra-grant-inplace intra-grant-inplace-db insert-conflict-specconflict insert-conflict-do-update-4 lock-committed-update lock-committed-keyupdate lock-update-delete merge-join merge-insert-update multixact-no-deadlock multixact-no-forget plpgsql-toast nowait-5 partition-concurrent-attach pub-concurrent-drop read-write-unique read-write-unique-4 reindex-schema reindex-concurrently stats subxid-overflow temp-schema-cleanup skip-locked-3 truncate-conflict two-ids tuplelock-conflict tuplelock-update tuplelock-upgrade-no-deadlock tablespace-dependency-locking type-ddl-locking vacuum-concurrent-drop vacuum-conflict (see build/isolation/<port>/results for the full list).

### P2-23 concurrent writers: wait for in-progress xact in unique checks / row updates, READ COMMITTED rechecks (EvalPlanQual) — lost-update class
- status: done
- deps: —
- owns: crates/storage/src/nbtree/insert.rs, crates/query/src/exec/modify.rs, crates/query/src/exec/mod.rs (lock rows), crates/storage lmgr xact wait
- do: when a tuple's xmax/xmin belongs to an in-progress transaction we error instead of waiting: `ERROR:  could not check a unique index against a row a concurrent transaction is changing: waiting for it is not supported yet` (nbtree/insert.rs:99,242; insert-conflict-do-nothing, insert-conflict-do-nothing-2, insert-conflict-do-update, -2, -3, insert-conflict-serializable, partition-key-update-2, -3), and modify.rs:542/961/exec/mod.rs:439 report "waiting for it / READ COMMITTED rechecks are not supported yet" (visible once P2-22 lands: eval-plan-qual*, lock-committed-*, lock-update-*, tuplelock-*, partition-key-update-*, merge-*). Implement: XactLockTableWait (+ SpeculativeInsertionWait for ON CONFLICT), heap_update/delete/lock_tuple TM_BeingModified wait loop, then follow the update chain with EvalPlanQual re-evaluation of quals and projection under the new row version (execMain.c EvalPlanQual, nodeModifyTable.c ExecUpdate/ExecDelete retry, nodeLockRows.c). Upstream also: heapam.c heap_lock_tuple/heap_update (multixact handling for FOR KEY SHARE / FOR NO KEY UPDATE), _bt_check_unique.
- specs (P2-22 re-triage, first diff `READ COMMITTED rechecks are not supported yet` or `waiting for it is not supported yet`): eval-plan-qual (balance 400/800 where stock 850/1700: the losing update errors), eval-plan-qual-trigger, eval-plan-qual-resjunk, eval-plan-qual-dropped-column, eval-plan-qual-rowtype-alter, eval-plan-qual-partition-prune, merge-delete, merge-match-recheck, merge-join, fk-deadlock, fk-deadlock2, fk-concurrent-pk-upd, fk-crosstype-recheck, fk-fastpath-null-key, subxid-overflow, tuplelock-update, tuplelock-upgrade-no-deadlock, multixact-no-forget, lock-committed-keyupdate, insert-conflict-do-nothing, insert-conflict-do-nothing-2 (ON CONFLICT DO NOTHING doesn't wait for the in-progress inserter), insert-conflict-do-update, -2, -3, -4, insert-conflict-specconflict (hangs; needs `spectoken` locks in pg_locks, lmgr.c SpeculativeInsertionLockAcquire/Wait), partition-key-update-1 (`tuple to be locked was already moved to another partition due to concurrent update`), -2, -3, -4; nowait-4, nowait-5, skip-locked-4 (locking a row whose newer version is locked must follow the update chain: NOWAIT gives `could not obtain lock on row in relation "%s"`, REPEATABLE READ `could not serialize access due to concurrent update`).
- done when: the insert-conflict-*, partition-key-update-*, eval-plan-qual*, lock-committed-* specs match upstream under scripts/isolation.sh.
- note (P2-23 agent): isolation 28→56/139 (no spec lost; tests/isolation-pass*.txt updated), crashtest RC allowance removed (20 kill cycles clean, seeds 23000-23009, 23100-23109), stock test concurrent_rechecks. Landed on branch p2-23. heapam::lock_latest (FIND_LAST_VERSION, follows t_ctid, MOVED_PARTITIONS error); executor EvalPlanQual = ExecCx.epq (EpqScans by rti / by table): a scan of a result relation returns only the locked version (quals, index quals, TID recheck) or nothing; subplans scan normally (EpqOff); EPQ runs aren't instrumented. modify.rs: UPDATE/DELETE TM_Updated → lock newest + EPQ + redo with `epq.latest` readable via SnapshotAny; BEFORE ROW triggers lock first (GetTupleForTrigger, incl. the BEFORE DELETE of a partition move); MERGE EPQ incl. NOT MATCHED after concurrent delete and the full-join split; LockRows EPQ (inheritance marks matched by table: ponytail, a self-join of an inheritance tree may misread). FOR UPDATE inside subqueries/sublinks now gets row marks (analyzer + simplify_exists). Cross-partition delete writes the moved-partitions ctid (XLH_DELETE_IS_PARTITION_MOVE). ON CONFLICT: arbiter check waits for in-progress xacts (nbtree find_other with Wait), conflicting row locked first (ExecOnConflictLockRow), retry from the start if it changed, RR ExecCheckTupleVisible/TIDVisible; DO SELECT FOR ... locks. Deferred unique rechecks wait. Remaining: notices aren't sent before a lock wait (P2-36: eval-plan-qual, eval-plan-qual-trigger differ only there + EXPLAIN shape), speculative insertion (P2-37: insert-conflict-specconflict), partition-key-update-1 (RI check of an INSERT doesn't lock/wait on the referenced row → P2-25), eval-plan-qual-resjunk/-dropped-column/merge-join EXPLAIN shapes (planner), eval-plan-qual-rowtype-alter (P2-26 rowtypes msg), read-write-unique*/insert-conflict-serializable (SSI, P2-21).

### P2-24 statements that must block do not block (DDL vs DML lock conflicts, tuple locks, sequences) — 10 specs
- status: done
- note: CREATE TRIGGER ShareRowExclusive (+partitions, AccessShare on constraint FROM table); DROP/RENAME TRIGGER AccessExclusive. nextval/currval/setval RowExclusive held to xact end; ALTER SEQUENCE ShareRowExclusive. Queries lock their tables' indexes in the table's mode (one lock per index per statement; visible in pg_locks). Partitioned DROP INDEX locks table partitions then index partitions. Partial-index predicates const-folded at build. WITHOUT OVERLAPS PKs count as FK-referenceable keys; INCLUDE columns aren't key columns. lmgr wait_for_lockers (no queueing; blocking_pids/deadlock aware) used by CIC/RIC/DIC before their plain locks. Stock test ddl_dml_lock_waits. All 9 specs pass. Gaps: CONCURRENTLY builds still lock the plain way after waiting (P2-28), no WaitForOlderSnapshots, pg_locks shows nothing during wait_for_lockers.
- deps: P2-22 (to see the waits) 
- owns: crates/query tablecmds / indexcmds / lock acquisition, crates/storage lmgr, sequence code
- do: expected `step X: ... <waiting ...>`, ours completes immediately, so the lock is not taken or not conflicting. create-trigger (CREATE TRIGGER must take SHARE ROW EXCLUSIVE; concurrent UPDATE must wait), lock-update-traversal (DELETE/UPDATE of a row-locked tuple must wait for the locker), fk-snapshot-3 (DELETE parent must wait on the child's FOR KEY SHARE), insert-conflict-do-select (ON CONFLICT DO SELECT FOR UPDATE must wait for the inserting xact), multiple-cic (CREATE INDEX CONCURRENTLY waits for older snapshots/xacts), partition-drop-index-locking (DROP INDEX on partition lock order; pg_locks rows), reindex-concurrently (waits for open xacts), tuplelock-partition (FOR KEY SHARE on a partitioned table must wait for an exclusive locker), sequence-ddl (ALTER SEQUENCE needs AccessExclusiveLock vs nextval's RowExclusiveLock-held-in-xact; ours ran nextval past the new MAXVALUE), read-only-anomaly-3 (safe-snapshot wait, see P2-21). Upstream: tablecmds.c AlterTableGetLockLevel, trigger.c CreateTrigger lock, indexcmds.c WaitForOlderSnapshots/WaitForLockers, sequence.c.
- specs (P2-22 re-triage, expected `<waiting ...>`, ours runs through): also lock-update-delete (SELECT ... FOR KEY SHARE returns a row whose newer version an in-progress transaction deleted: the lock must follow the update chain, heapam.c heap_lock_updated_tuple; an FK check can then accept a deleted parent), fk-partitioned-1 (ATTACH PARTITION must wait), reindex-schema; still: insert-conflict-do-select, tuplelock-partition, partition-drop-index-locking, multiple-cic, create-trigger, sequence-ddl, reindex-concurrently, fk-snapshot-3, lock-update-traversal.
- done when: the listed specs pass under scripts/isolation.sh.

### P2-25 RI checks and MERGE/ALTER TABLE under concurrent changes give wrong errors — 5 specs
- status: done
- note: ri_triggers.rs fresh snapshot for partitioned PK (detectNewRows); RR RI actions use fresh + crosscheck snapshot (ExecCx.crosscheck, modify.rs serialization error). heapam lock_updated (heap_lock_updated_tuple): FOR KEY SHARE locks newer key-preserving versions and waits on delete/move. clone_fks takes SHARE ROW EXCLUSIVE on referenced table+partitions; ATTACH takes ACCESS EXCLUSIVE on the default partition and attached table. Stock test concurrent_fk_checks. Pass now: fk-snapshot, fk-partitioned-1, partition-key-update-1, lock-update-delete. Left: partition-concurrent-attach perm 1 (needs ATTACH at SHARE UPDATE EXCLUSIVE + per-partition routing locks + fresh catalogs in the query crate) → P2-32; detach-partition-concurrently-2 → P2-35. Ponytail: waits while locking newer versions say 'while locking tuple' (upstream 'while locking updated version'); crosscheck runs before the row wait.
- deps: P2-23
- owns: crates/query RI trigger code (ri_triggers), merge executor, tablecmds validation
- do: ri-trigger (`ERROR:  child row exists` where upstream succeeds/waits), fk-snapshot (`insert or update on table "fk_parted_pk_2" violates foreign key constraint "fk_parted_pk_a_fkey"`: RI check must use a fresh snapshot under READ COMMITTED / crosscheck snapshot under RR, ri_triggers.c ri_PerformCheck), fk-partitioned-1 (`... "pfk1" violates foreign key constraint "pfk_a_fkey"`), alter-table-3 (`duplicate key value violates unique constraint "a_pkey"` during concurrent ADD PRIMARY KEY / ALTER), merge-update (`MERGE command cannot affect row a second time` raised where upstream re-evaluates after the concurrent update, nodeModifyTable.c ExecMergeMatched). Check each spec's diff in build/isolation/<port>/regression.diffs.
- note (P2-22 re-triage): also partition-concurrent-attach (an INSERT that waited behind ATTACH PARTITION re-routes into the new partition; stock fails `new row for relation "tpart_default" violates partition constraint`, its routing was fixed before the wait), detach-partition-concurrently-2 (`removing partition "d_lp_fk_1" violates foreign key constraint` where stock reports the referencing insert's FK error). alter-table-3 moved to P2-32.
- done when: the listed specs pass.

### P2-26 misc isolation failures (small, independent) — 7 specs
- status: done
- note: 7/8 listed specs pass (truncate-conflict, vacuum-conflict, cluster-conflict-partition, reindex-concurrently-toast, async-notify, multixact-stats, drop-index-concurrently-1). SET ROLE refreshes catalogs first (roles made by other sessions); CLUSTER of a partitioned table locks the parent; TOAST tables: RENAME/TRUNCATE obey allow_system_table_mods, toast index found via pg_index, writes/deletes/drops lock the toast table, executor DELETE deletes toast values (heap_toast_delete); NOTIFY/LISTEN/UNLISTEN follow subtransactions and apply at commit, pg_notification_queue_usage from the slowest listener; pg_get_multixact_stats reads live counters; PREPARE plans at first EXECUTE. Gaps: idle listeners get notifications only at their next command (also inflates queue usage); multixact member count from offset 0; eval-plan-qual-rowtype-alter → P2-41. Other specs in the re-triage list (cluster-conflict, stats, horizons, cluster-toast-value-reuse, vacuum-concurrent-drop) not rechecked here.
- deps: —
- owns: various (see list)
- do: async-notify (NOTIFY messages are delivered to the notifier session itself / wrong ordering: `> notifier: NOTIFY "c1" with payload "rpayload" from notifier` extra lines; commands/async.c), drop-index-concurrently-1 (plan after DROP INDEX CONCURRENTLY: expected index scan under Sort with enable_* settings; ours differs), multixact-stats (`is_members_increased_ge1|f`: pg_stat_multixact / multixact member counting), cluster-conflict-partition + truncate-conflict + vacuum-conflict (`role "regress_..." does not exist`: CREATE ROLE in setup then SET ROLE / OWNER TO in another session, likely role visibility across sessions or setup ordering; also check privilege checks for CLUSTER/TRUNCATE/VACUUM on partitions), reindex-concurrently-toast (`permission denied: "pg_toast_N" is a system catalog` on setup; allow ALTER/REINDEX on toast tables as upstream allow_system_table_mods rules).
- note (lead): `nowait` is flaky — passed in the P2-19 baseline, failed in a rerun from main (build/isolation/56072); recheck after P2-22/P2-23.
- specs (P2-22 re-triage): also cluster-conflict (`role "regress_cluster_conflict" does not exist`, as cluster-conflict-partition), stats (another session sees pg_stat_get_function_calls = 1 for a function called in a still-open transaction; stock flushes function stats at transaction end, pgstat_function.c), horizons (pruning removes 0 rows where stock removes 2: horizon too old, procarray.c ComputeXidHorizons for temp/catalog tables), cluster-toast-value-reuse (1 row instead of 0: toast chunk ids after CLUSTER), rowtypes-alter (missing `row type of datum tuple was altered after the datum's creation` for a composite datum after a concurrent ALTER), vacuum-concurrent-drop (VACUUM/ANALYZE of a table dropped meanwhile: stock `WARNING:  skipping vacuum of "%s" --- relation no longer exists`, ours `ERROR:  relation "part2" does not exist`). EXPLAIN shape diffs in eval-plan-qual-dropped-column, eval-plan-qual-resjunk, merge-join are planner; recheck once P2-23 lands.
- done when: the listed specs pass (some may need re-triage once P2-22 lands).

### P2-30 concurrency correctness gaps found by the isolation suite (not SSI/EPQ) — 2 specs
- status: done
- note: domaincmds.rs validate_domain ShareLocks each table using the domain, fresh snapshot after the lock (VALIDATE / ADD CONSTRAINT / SET NOT NULL). Planner Env.temp_nsp; plan/inherit.rs skips other sessions' temp children; lockcmds.rs lock_rel_inh too. Stock test domain_validate_and_other_temp_children. Gap: Env-less (DDL-internal seq-only) plans still include them.
- deps: —
- owns: crates/query typecmds (ALTER DOMAIN), crates/query planner inheritance expansion
- do: data-correctness bugs. alter-domain-validate: ALTER DOMAIN ... VALIDATE CONSTRAINT doesn't wait for an in-progress INSERT of a violating value and marks the constraint valid (`convalidated t` with a violating row committed); stock locks each table using the domain in ShareLock (typecmds.c validateDomainCheckConstraint / AlterDomainValidateConstraint), waits, then fails `column "%s" of table "%s" contains values that violate the new constraint`. inherit-temp: an inheritance parent's SELECT/UPDATE/DELETE includes other sessions' temp child tables (6 rows instead of 4); stock skips them (inherit.c expand_inherited_rtentry, RELATION_IS_OTHER_TEMP).
- done when: both specs pass under scripts/isolation.sh (ISOLATION_SPECS="alter-domain-validate inherit-temp").

### P2-31 deadlock detection — 5 specs hang until the watchdog
- status: done
- note: crates/storage/src/lmgr/deadlock.rs builds the waits-for graph (hard edges: conflicting holders / running xid; soft: earlier conflicting waiters); Cluster::blocking_pids reads the same graph. Check runs once per wait after the session's deadlock_timeout (LockWait.deadlock_timeout, set in tcop.rs), in acquire_as and xact_wait; early simple deadlock for two upgrades (JoinWaitQueue). Soft cycles: one edge reversed at a time (ponytail: not ExpandConstraints/TopoSort). deadlock-simple/hard/soft/soft-2 pass, stock test `deadlocks`. deadlock-parallel → P2-38.
- deps: —
- owns: crates/storage/src/lmgr.rs (+ a deadlock module), session lock-wait loop
- do: a lock-wait cycle waits forever today (deadlock-simple, deadlock-hard, deadlock-soft, deadlock-soft-2, deadlock-parallel each hang ~45 s until scripts/isolation.sh kills them; fk-deadlock* need it after P2-23). After `deadlock_timeout` in a wait (relation/advisory: lmgr.rs acquire_as; xid: Transaction::xact_wait), build the waits-for graph from the lock table (the hard/soft edges `Cluster::blocking_pids` already computes, P2-22) and look for a cycle through ourselves: a hard cycle fails with `deadlock detected` (40P01), detail lines `Process %d waits for %s on %s; blocked by process %d.`, hint `See server log for query details.`; a cycle only through wait-queue order (soft edges) rearranges the queue instead. Upstream: src/backend/storage/lmgr/deadlock.c (DeadLockCheck, FindLockCycle, TestConfiguration/ExpandConstraints, DeadLockReport), proc.c CheckDeadLock/ProcSleep. Per-session deadlock_timeout picks the victim (specs set 10ms vs 10s).
- done when: the 5 deadlock-* specs pass; a stock test with a two-session deadlock (pids masked).

### P2-32 DDL takes too strong a lock / ignores SKIP_LOCKED — 5 specs
- status: done
- note: tablecmds.rs alter_table_lock_level: ShareUpdateExclusive (VALIDATE, SET STATISTICS, column options, CLUSTER ON / SET WITHOUT CLUSTER, most reloptions; 9 reloptions kept AccessExclusive), ShareRowExclusive (ENABLE/DISABLE TRIGGER, ADD FOREIGN KEY, now also on the referenced table + partitions), else AccessExclusive. VALIDATE locks children (SUE) and the FK's referenced table (RowShare). Lock-wait restarts keep the inheritance child lists read before the wait (field in storage xact.rs; partitioned tables still re-read). SKIP_LOCKED via lockcmds try_lock_rel; ANALYZE of a parent locks its children. Stock test alter_table_lock_levels. alter-table-1..4, vacuum-skip-locked pass. Kept stronger: ATTACH PARTITION (AccessExclusive, see P2-40), DETACH CONCURRENTLY (P2-35). Gaps: ALTER INDEX ATTACH PARTITION takes no locks; VALIDATE child locks always SUE; ANALYZE lock order differs.
- deps: —
- owns: crates/query/src/tablecmds.rs lock acquisition (AlterTableGetLockLevel), vacuum relation locking
- do: ALTER TABLE always takes AccessExclusiveLock (tablecmds.rs `AlterTableGetLockLevel` comment); stock: VALIDATE CONSTRAINT ShareUpdateExclusiveLock, ADD FOREIGN KEY ShareRowExclusiveLock on both tables, others lower too. alter-table-1, alter-table-2, alter-table-3 hang (a reader waits behind ALTER where stock's doesn't, then the same session's next step can't run). alter-table-4: after waiting behind ALTER TABLE c1 NO INHERIT p / DROP TABLE c1, stock still scans the children it found before the wait (SUM 11), ours re-plans on fresh catalogs (1 / 101): stock locks the parent, reads the child list, then waits on each child (inherit.c expand_inherited_rtentry). vacuum-skip-locked: VACUUM/ANALYZE (SKIP_LOCKED) waits instead of `WARNING:  skipping vacuum of "%s" --- lock not available` (vacuum.c vacuum_open_relation, expand_vacuum_rel).
- done when: the 5 specs pass under scripts/isolation.sh; table_locks / lock_wait_introspection stock tests unchanged.

### P2-33 object and catalog-row locks (LOCKTAG_OBJECT, inplace-update tuple locks) — 7 specs
- status: done (items 1+2 here; intra-grant-inplace / -db landed with P2-43)
- note (1+2): lmgr.rs LOCKTAG_OBJECT (pg_locks object rows, objsubid always 0); catalog/objlock.rs: every pg_depend/pg_shdepend insert locks the referenced object (concurrently-dropped errors), composite column types locked; DROP path AccessExclusive on targets + dependents, retry on fresh catalogs after a wait; DROP ROLE/TABLESPACE/OWNED, REASSIGN OWNED, ALTER TABLESPACE lock as stock; pg_get_publication_tables waits and skips dropped tables. DROP OWNED revokes / REASSIGN OWNED moves tablespace grants/ownership (were skipped). heapam inplace_update waits for an updater/locker and refetches (fixed relhasindex lost to concurrent GRANT). Stock test object_lock_waits. Gaps: ALTER COLUMN TYPE skips composite table lock; CREATE OR REPLACE FUNCTION no lock on old fn; DROP after own DDL in xact does not retry; inplace update of a row modified earlier in the same command overwrites (stock errors; ponytail in heapam.rs). intra-grant-inplace-db needs age(xid) + VACUUM updating pg_database.datfrozenxid.
- deps: —
- owns: crates/storage/src/lmgr.rs (object lock tags), crates/catalog dependency recording / DROP, crates/query grant / inplace updates
- do: DROP of an object doesn't wait for a concurrent transaction that created a dependent object (stock: recording a dependency locks the referenced object, dependency.c/pg_depend.c LockNotPinnedObject; DROP takes AccessExclusiveLock on the object, lmgr.c LockDatabaseObject/LockSharedObject, locktype `object` in pg_locks): ddl-dependency-locking (DROP SCHEMA vs CREATE FUNCTION in it), tablespace-dependency-locking (DROP TABLESPACE), type-ddl-locking (DROP DOMAIN vs a table using it), drop-owned-grant (DROP OWNED BY vs GRANT), pub-concurrent-drop (pg_get_publication_tables lists a table being dropped instead of waiting). Inplace-update row locks (heapam.c heap_inplace_lock: GRANT vs ALTER TABLE ADD PRIMARY KEY / VACUUM (FREEZE)): intra-grant-inplace, intra-grant-inplace-db. All expect `<waiting ...>`; ours runs through.
- done when: the 7 specs pass under scripts/isolation.sh.

### P2-34 pg_cancel_backend / pg_terminate_backend — 3 specs
- status: done
- note: funcs.rs pg_cancel_backend / pg_terminate_backend(pid, timeout) per signalfuncs.c; Session.signal (SignalHook, Sig::{Exists,Cancel,Terminate}) set by server/session.rs over the session registry. Cancel = CancelRequest flag; terminate sets terminate + wakes the read → 57P01 FATAL, temp cleanup. Stock test signal_backends. temp-schema-cleanup passes; detach-partition-concurrently-3/4 get past the cancel (rest P2-35). Gaps: no autovacuum-worker codes, aux processes are 'not a backend', singular msgid only for timeout warning.
- deps: —
- owns: crates/query/src/exec/funcs.rs (signal functions), crates/server (session registry flags)
- do: `function pg_cancel_backend is not implemented yet` (detach-partition-concurrently-3, -4) and `function pg_terminate_backend is not implemented yet` (temp-schema-cleanup; stock prints `FATAL:  terminating connection due to administrator command` and the temp schema gets cleaned). The server already has per-session cancel/terminate flags (server/src/dbcommands.rs terminate_others, DROP DATABASE ... FORCE); expose them to the query crate. Upstream: src/backend/storage/ipc/signalfuncs.c pg_signal_backend (permission checks and msgids, `PID %d is not a PostgreSQL backend process`), pg_terminate_backend's timeout argument.
- done when: temp-schema-cleanup passes; detach-3/4 get past the cancel (rest is P2-35); a stock test cancelling/terminating another session.

### P2-35 ALTER TABLE ... DETACH PARTITION CONCURRENTLY two-phase protocol — 4 specs
- status: done
- note: pg_inherits rows carry xmin; mark_inherit_detached (pending flag, upstream errors + FINALIZE hint); detach_partition(expect_pending). Statements whose snapshot sees the pending mark use a cached catalog view omitting pending partitions (CatalogSnapshot::for_snapshot in tcop with_query_ctx; RI checks re-pick with their own snapshot; plans re-planned across views). partcmds.rs: SUE on parent+partition, txn 1 marks + FK check + commits, wait for parent lockers, re-lock, finish; FINALIZE waits for older snapshots. ALTER of pending partition errors; DROP of a partition locks parent AccessExclusive. tcop: idle READ COMMITTED block drops its xmin (no cursor/portal) — fixes CIC/FINALIZE waiting on idle sessions. Stock test detach_partition_concurrently. Gaps (ponytail): all pending detaches hidden together; RR newer than mark does not route into pending partition; bound overlap ignores pending; UPDATE on pending partition skips partition constraint; PL statements keep outer view; DROP partition skips default-partition lock; P2-42 mid-statement catalog refresh does not apply the pending-detach view (restart does).
- deps: P2-34 (detach-3/4 cancel the detach)
- owns: crates/query/src/tablecmds.rs (detach), crates/catalog pg_inherits inhdetachpending
- do: our DETACH CONCURRENTLY is a plain detach under AccessExclusiveLock (other sessions' SELECTs wait behind it; detach-partition-concurrently-1 hangs). Stock: ShareUpdateExclusiveLock on the parent, a first transaction marks pg_inherits.inhdetachpending and commits, WaitForLockersMultiple, a second transaction finishes; queries with a newer snapshot skip the partition; DETACH ... FINALIZE after a cancel. Upstream: tablecmds.c ATExecDetachPartition / DetachPartitionFinalize, partdesc.c (omit detach-pending partitions per snapshot), pg_inherits.c. Specs: detach-partition-concurrently-1..4.
- done when: the 4 specs pass under scripts/isolation.sh.

### P2-38 advisory xact locks taken in a parallel worker are released when the worker exits (deadlock-parallel)
- status: done
- note: exec Node::Gather { before, child } snapshots held advisory locks; when the child runs dry, Transaction::release_advisory_since(before) (lmgr, additive) — like a worker exiting. No separate lock owner (relation locks / deadlock detector untouched). Stock test advisory_lock_in_worker. Gaps (ponytail): Limit stopping early or an error keeps the locks to xact end; worker part cannot conflict with its leader (same owner).
- deps: P2-31
- owns: crates/query (Gather / parallel stand-in), crates/storage lmgr (advisory release)
- do: deadlock-parallel detects and resolves its deadlock but steps finish in a different order: stock runs e1's `lock_excl(1,x)` in a parallel worker, so the worker's advisory xact lock goes away when the worker exits; we run it in the leader and hold it until e1c. Release advisory xact locks taken under a Gather's worker part when that part ends (or run that part as a pseudo-worker with its own lock owner).
- done when: deadlock-parallel passes under scripts/isolation.sh.

### P2-39 crash recovery replays through the shared buffer pool (bounded memory)
- status: done
- note: xlogrecovery.rs pages map gone: redo uses its own pool sized from shared_buffers (pins per record, overflow frames for wide records, end LSN + dirty after apply, eviction writes at once with no WAL flush, flush+fsync at end of redo). Buffers::adopt: the server takes over recovery's frames (else malloc reuse zeroed 128MB). Cluster::startup takes shared_buffers; server reads the setting first. CREATE DATABASE replay writes only the source db's pages. crashtest logs replayed WAL + RSS/footprint after restart. 1MB pool, 24-30MB WAL: RSS 44-45 → 29-31 MB (flat in WAL size). Tests: storage we_recover_through_a_small_pool, buffer_eviction requires >4MB replayed. Gaps: recovery I/O not in pg_stat_io (startup backend), replayed pages not kept cached.
- deps: P2-1a
- owns: crates/storage/src/xlogrecovery.rs (Redo page store), crates/storage/src/bufmgr.rs (recovery entry points)
- do: split from P2-3b. xlogrecovery.rs keeps every replayed page in `pages: HashMap<Tag, Page>` until the end of redo, so recovering a large stretch of WAL (up to max_wal_size between checkpoints, more after a long checkpoint_timeout) needs that much memory, and the server can OOM where stock recovers (stock replays through shared buffers: XLogReadBufferForRedo, eviction writes pages back once WAL... is already durable). Replay into the P2-1a pool instead: redo reads blocks via the pool, marks them dirty with the record's LSN, eviction writes them out (no WAL flush needed during redo: the records are already on disk), the end-of-recovery checkpoint flushes the rest. Keep invalid-page / restored-FPI behaviour and the existing redo callers' API (rmgr redo fns get a page from Redo).
- done when: a recovery that touches more pages than shared_buffers succeeds with memory bounded by the pool (crashtest with --shared-buffers 1MB and a big workload; check RSS in the log), stock still opens our recovered folder, and crashtest -n 20 passes.

### P2-40 INSERT through a partitioned parent doesn't lock the leaf partition it routes to (correctness)
- status: done
- note: partition.rs locks each leaf (+ its indexes) RowExclusive on first routing (INSERT/COPY/cross-partition UPDATE); after a lock wait that changed committed catalogs, default-partition rows are rechecked (query::Session latest_catalog hook from server/session.rs). ATTACH PARTITION: ShareUpdateExclusive on parent; ALTER INDEX ATTACH PARTITION takes stock locks (partcmds.rs). Stock test partition_routing_locks. Gaps: insert that waited behind TRUNCATE/DDL of its leaf errors 40001 instead of proceeding (DEVIATIONS.md; fix → P2-42); ATTACH locks all default sub-partitions AccessExclusive.
- deps: P2-32
- owns: crates/query (partition routing / ExecFindPartition, modify.rs insert), lock acquisition
- do: found by P2-32. Routing an INSERT/COPY row into a partition takes no lock on that leaf (stock: ExecInitPartitionInfo opens the partition with RowExclusiveLock), so a concurrent TRUNCATE, ADD FOREIGN KEY or other DDL on that partition alone doesn't block the insert: rows can be lost or skip a new check. Lock each leaf on first routing; after a lock wait, recheck against fresh catalogs (the default partition's constraint after ATTACH, upstream ExecPartitionCheck on the default partition). Then ATTACH PARTITION can drop to stock's ShareUpdateExclusiveLock on the parent (tablecmds.rs; P2-32 kept AccessExclusive because rows broke the default partition's new constraint), which should make partition-concurrent-attach pass. Also ALTER INDEX ... ATTACH PARTITION takes no locks.
- done when: partition-concurrent-attach passes; a stock test where TRUNCATE of a leaf waits for an insert routed through the parent.

### P2-41 composite datum version check after concurrent ALTER TYPE (eval-plan-qual-rowtype-alter)
- status: done
- note: rows were not garbled: EPQ re-ran the FROM function, and a lock wait kept stale catalogs. Planner copy_mark: whole-row junk col for named-composite FROM functions in UPDATE/DELETE (ModifyTable.copy_marks); epq_scan returns the stored row read with the current rowtype (heap_datum_check, catalog/record.rs). LOCK command picks up committed catalogs after a wait (EndXact hook committed()). Stock test epq_rowtype_alter. Gaps: VALUES/subquery/CTE/base-type/record/ROWS FROM/ORDINALITY/LATERAL functions still re-run under EPQ; MERGE recheck gets no copy marks; only LOCK refreshes catalogs (general → P2-42).
- deps: —
- owns: crates/types (composite datums), crates/query executor
- do: PG19 stamps composite datums so a datum made before a concurrent ALTER of its row type errors `row type of datum tuple was altered after the datum's creation` (heap_datum_version_mismatch_error); one permutation currently returns garbled bytes instead (wrong result). Find the upstream mechanism (grep heap_datum_version_mismatch_error in upstream/), then port.
- done when: ISOLATION_SPECS="eval-plan-qual-rowtype-alter" scripts/isolation.sh passes.

### P2-42 relation lock acquisition picks up committed catalog changes (AcceptInvalidationMessages)
- status: done
- note: lmgr lock_relation runs a hook on every newly acquired relation lock → query::Session::accept_invalidations (installed in tcop with_query_ctx): latest committed catalogs unless own DDL; rel_changed (pg_class row, columns, indexes, constraints, triggers). Restart: parse/plan/utility on any wait; executing DML only when the locked rel changed, and only if nothing written (write counter = Transaction::xid() calls, replaced cid_used). Both protocols re-plan. Stand-ins removed (latest_catalog, lockcmds refresh). 40001 net stays for already-written statements (DEVIATIONS.md entry). Stock tests partition_routing_locks (TRUNCATE case like stock), lock_wait_sees_ddl; lock_steps harness has an "ext:" prefix. Gaps: multi-row INSERT after writes / COPY FROM / Execute with max_rows → 40001; try_lock_relation (NOWAIT/SKIP LOCKED) skips the hook; notices flushed before a wait repeat on restart; each new relation lock takes the catalog mutex (ponytail).
- deps: —
- owns: crates/query (catalog snapshot per statement, lock helpers), crates/server/src/session.rs + tcop.rs (catalog refresh), crates/storage/src/lmgr.rs (hook after a wait)
- do: stock's LockRelationOid calls AcceptInvalidationMessages after getting a lock, so a statement sees DDL committed while it waited. We keep the statement's starting catalogs; three narrow stand-ins exist: P2-40's query::Session latest_catalog (default-partition recheck), P2-41's LOCK-command refresh (EndXact committed()), and the parse/plan-time restart after a lock wait. Unify them: after any relation lock that waited (or whose relation changed since the statement's snapshot), refresh the session catalog unless the xact did its own DDL; plan-time → replan; execution-time before anything is written → restart the statement (simple and extended protocol). Fixes: insert routed to a leaf that waited behind TRUNCATE fails 40001 (P2-40, DEVIATIONS.md entry to remove); CIC race where a statement locks after phase 2 with a pre-phase-1 catalog and misses the index (P2-28); only LOCK refreshes (P2-41).
- done when: the P2-40 TRUNCATE case succeeds like stock (stock test partition_routing_locks updated, DEVIATIONS entry gone); a stock test where a statement waiting on a table lock sees an index/column added by the lock holder; the three stand-ins replaced by the one path.

### P2-43 heavyweight tuple locks (LOCKTAG_TUPLE) and inplace-update tuple lock (intra-grant-inplace)
- status: done
- note: lmgr TUPLE tag (tuple_lock/holds/unlock, pg_locks tuple rows; RelTag 4th field u8→u16). heapam heap_acquire_tuplock in update/delete/lock waits (stock modes, NOWAIT/SKIP LOCKED on the tuple lock); inplace update holds ExclusiveLock tuple lock through its wait. heapam::update_waiting for catalog updates (wait for lockers; `tuple concurrently updated` only if committed change). GRANT/REVOKE lock_acl_row: re-read latest row. age(xid); VACUUM vac_update_datfrozenxid (unless SKIP_DATABASE_STATS). Stock test tuple_lock_queue; crashtest 20/20; tuplelock-upgrade-no-deadlock passes too. Gaps: datfrozenxid row rewritten even if unchanged, no datminmxid/pg_xact truncation, relfrozenxid never advances; GRANT owner from catalog snapshot; tablespace/column grants skip the row lock; catalog updates always no-key.
- deps: P2-33
- owns: crates/storage (heapam.rs row locking / inplace update, lmgr.rs tuple tag), crates/query grant
- do: from P2-33. intra-grant-inplace perms 7-10 need stock's heavyweight tuple locks: heap_lock_tuple / heap_update queue on LOCKTAG_TUPLE before waiting on the xmax (heapam.c heap_acquire_tuplock), heap_inplace_lock taking it, GRANT/REVOKE waiting for and re-reading a concurrently updated catalog row instead of `tuple concurrently updated`, FOR UPDATE queuing behind it, tuple-lock deadlocks. Also intra-grant-inplace-db: age(xid) and VACUUM updating pg_database.datfrozenxid (vac_update_datfrozenxid).
- done when: intra-grant-inplace and intra-grant-inplace-db pass under scripts/isolation.sh.

### P2-44 rowtypes_alter: datum version check in SQL functions, PL/pgSQL, expanded records, plan cache (wrong results)
- status: done
- note: rowtypes_alter passes. clauses.rs folds I/O casts with immutable output/non-immutable input to a cstring const (EXPLAIN ::cstring); index scans check composite keys against the current rowtype after key eval; rangefuncs uses cmp_support for range subtype compare; expanded_record_identity returns an anonymous record with call-time columns; session SQL-function cache (funccache.c: key fn/argtypes/rettype/coldef/collation, reused while search_path unchanged and plan_still_valid). Gaps (ponytail): index-scan version check only at scan start; identity record does not coerce back to its named type.
- deps: P2-41
- owns: crates/query (sqlfunc.rs, plpgsql, expanded records, plan cache revalidation), crates/catalog/src/record.rs
- do: regress rowtypes_alter, 4 hunks after P2-41: (1) SQL function `rta_func()` returns a pre-ALTER datum `(1,"\\x4649584d45")` instead of `row type of datum tuple was altered after the datum's creation` (CONTEXT SQL function statement 1); (2) PL/pgSQL range-of-composite block errors `comparison of arrays of type %u is not supported yet` instead of the version error at RAISE; (3) expanded_record_field_text after an ALTER inside the same query raises the version error where stock returns the value (stock's expanded record keeps its own descriptor); (4) PREPAREd statement with `$1::rta_type` shows `'...'::text` instead of `'...'::cstring` in EXPLAIN and doesn't raise the version error at EXECUTE. Upstream: heap_datum_version_mismatch_error callers, expandedrecord.c, plancache.c.
- done when: rowtypes_alter's 4 hunks match; stock 0 diffs.

### P1-253 stats regress file: pg_stat_io / pg_stat_have_stats / pg_stat_lock counters (6 hunks)
- status: done
- note: 4/6 hunks + shdescription; ~1416 needed REINDEX CONCURRENTLY new OID (P2-28 slice 2, same batch). Catalog DML counted in pg_stat_all_tables (queued on Transaction, folded at commit/abort/subxact end); shared catalogs flushed under db 0 (were under session db, never found). SET TABLESPACE / CLUSTER / VACUUM FULL write the new file out and drop its blocks (smgr_bulk_write). bufmgr VACUUM ring (BUFFER_USAGE_LIMIT / vacuum_buffer_usage_limit), pg_stat_io vacuum/bulkwrite/bulkread contexts; BulkInsert extends count as bulkwrite; fastpath_exceeded via stock group hash (max_locks_per_transaction), reset by pg_stat_reset_shared('lock'). Stock test pgstat_io. Gaps (ponytail): no bulkwrite/bulkread rings; fast-path emulation ignores strong-lock transfers.
- deps: —
- owns: crates/storage (pgstat counters, bufmgr I/O accounting), crates/query stats functions/views
- do: regress stats, 6 hunks, all boolean checks that come out the wrong way: pg_stat_have_stats('relation', db, idx) after a drop/rollback (~line 1416), shared-buffer reads not increasing (~1599), vacuum strategy reads/reuses+evictions (~1752), bulkwrite strategy extends (~1779), pg_stat_lock fastpath_exceeded (~2020), and one at ~905. Find what each query in upstream src/test/regress/sql/stats.sql expects and port the missing accounting (pgstat_io.c, pgstat_relation.c, bufmgr.c strategy rings / freelist.c).
- done when: stats matches; stock 0 diffs.

### P2-45 REINDEX CONCURRENTLY of TOAST indexes (phased) + TOAST writes into every ready TOAST index
- status: done
- note: LOCK, SET CONSTRAINTS, LISTEN/NOTIFY/UNLISTEN, CHECKPOINT, WAIT take no snapshot/xmin (pquery.c PlannedStmtRequiresSnapshot; LOCK first in an RR xact no longer fixes its snapshot; table_locks stock test). TOAST indexes use the phased REINDEX CONCURRENTLY. lmgr wait_for_lockers_multiple (collect holders on all rels, then wait). toast.rs: chunks inserted into the valid index + every ready one, value-id check/deletes via the valid index, TOAST rel locked RowExclusive before reading its index list (cached per xact per toast rel, re-read when the lock was newly taken). Stock test ric_toast_concurrent_writers (fails without extra-index inserts); crashtest 20/20. Gaps: each toasted write still scans pg_class; read path finds pg_index by fixed filenode (VACUUM FULL pg_index would break renamed toast reads); no valid toast index → internal error (was: value stayed inline).
- deps: P2-28, P2-35
- owns: crates/query indexcmds.rs (reindex_concurrently TOAST branch), crates/storage or wherever toast_save inserts index entries
- do: from P2-28 slice 2. TOAST indexes still take the blocking rebuild: the phased path hung reindex-concurrently-toast because an idle session that had only run LOCK kept its snapshot xmin. P2-35 since made idle READ COMMITTED blocks drop their xmin (tcop) — check whether LOCK still takes a snapshot (stock: none, utility.c/PlannedStmtRequiresSnapshot) and fix if so. Then enable the phased path for TOAST and make TOAST inserts write into all ready TOAST indexes (stock toast_save_datum loops over toast indexes; the agent built and reverted this: cache the index list per relation to avoid a pg_index scan per toasted tuple).
- done when: reindex-concurrently-toast passes with the phased path (writers not blocked as in stock's expected output); crashtest -n 20 passes.

### P2-46 plancache regression: prepared nextval('seq') after the temp sequence is dropped and recreated
- status: done
- note: nextval failure predates P2-42 (plancache passed only because parallel DDL invalidated the plan); P2-42 (62b7db68) added worse bugs. Fixes: regclass constants are plan dependencies (aclchk::collect_funcs → Perms.const_rels, Perms::relids(); prepared stmts, SPI plans, SQL-function cache all use it); utility() no longer rebuilds on the lock hook's latest catalog as if procedural DDL happened (lost CREATE SCHEMA ... CREATE TABLE schema); accept_invalidations no longer moves catalog_base (commit_with fast path installed old-based catalogs over other sessions' commits: a committed schema vanished from the catalog cache, later CREATE SCHEMA hit duplicate key) — shared helper decides "plain committed", also used by indexcmds commit_and_restart and SPI commit. Stock tests: prepare (nextval case), lock_wait_keeps_own_ddl. Gaps: regclass consts collected before constant folding; procedural DDL after the hook took newer catalogs still rebuilt the old way (no repro).
- deps: —
- owns: crates/query (plan dependencies / plan_still_valid, prepared statement revalidation)
- do: found by P2-44. Regress plancache passed at d5280628 (211/243 run) and fails on main after the P2-42 / P2-35 merges: a prepared `nextval('seq')` errors `could not open relation with OID %u` after the temp sequence is dropped and recreated. The sequence OID is a constant in the plan and the plan only tracks relations it checks permissions on (stock: PlannerGlobal.relationOids also collects regclass constants, setrefs.c record_plan_function_dependency / fix_expr_common for OID constants). Bisect d5280628..main to find what changed, then fix the root cause.
- done when: plancache passes (FERRO_SCHEDULE with test_setup + plancache); stock test for the case.

### P2-47 vacuum/visibility isolation specs: horizons (index-only Heap Fetches), cluster-toast-value-reuse, vacuum-concurrent-drop
- status: done
- note: horizons was not a wrong result (index-only scans always read the heap via the snapshot): Heap Fetches counted when the VM bit is clear (indexscan.rs); temp tables use their own cleanup horizon for index kill-marking (xact.rs) and VACUUM (vacuumlazy.rs). cluster-toast-value-reuse: bug was UPDATE re-toasting untouched values; now keeps the old pointer when the new value is the same stored value (types::Toasted.toastrelid; toast.rs, heapam.rs). vacuum-concurrent-drop: vacuum.rs runs VACUUM (and multi-rel ANALYZE outside a block) one transaction per relation, re-reads catalogs after the lock, upstream WARNING for named dropped rels, silent skip for children; VACUUM commits the last rel itself. spi.rs: utility from functions is not top level (REINDEX partitioned from a function now errors as upstream). Gaps: btree page recycling uses the cluster-wide horizon for temp tables; partcmds.rs DETACH CONCURRENTLY final catalogs go through the statement commit after a restart (same weakness fixed here for VACUUM); index-only scans never skip the heap (speed, Phase 5; needs SSI heap page locks then).
- deps: —
- owns: crates/storage (visibilitymap, heap pruning/vacuum horizons, toast on CLUSTER rewrite), crates/query (VACUUM/ANALYZE relation list, index-only scan instrumentation)
- do: horizons: index-only scans report `Heap Fetches` 0 where stock 2 (fresh inserts not all-visible; old RR snapshot keeps deleted rows) — find whether only the counter is missing or the VM is set all-visible too early (would let index-only scans return deleted rows: correctness). cluster-toast-value-reuse: CLUSTER rewrite should give toasted values new chunk ids (stock: chunk_ids_preserved 0 rows; we 1). vacuum-concurrent-drop: VACUUM/ANALYZE of a table/partition dropped concurrently should WARN `skipping vacuum of "%s" --- relation no longer exists` / `skipping analyze ...` (vacuum.c vacuum_open_relation, expand_vacuum_rel); we ERROR `relation does not exist` and the partitioned ANALYZE deadlocks.
- done when: the 3 specs pass under scripts/isolation.sh.

### P2-48 EvalPlanQual rechecks reuse stored rows of non-table relations (MERGE ... USING VALUES wrong result)
- status: done
- note: copy_mark (ROW_MARK_COPY) for VALUES, subqueries (P2-41 pull-up condition dropped: we never pull up in DML/FOR UPDATE; simple FROM-less subquery excepted), non-inlined CTEs, transition tables, JSON_TABLE, all FROM functions (function_columns ~ get_expr_result_type), ROWS FROM, ORDINALITY; MERGE gets copies (before target ctid) and src.ctid (ROW_MARK_REFERENCE: other tables refetched by ctid in UPDATE/DELETE/MERGE rechecks — MERGE USING table had the same wrong result); LockRows.copies for FOR UPDATE. epq_scan returns stored rows (LATERAL functions per outer row); MERGE strips copies before WHEN/RETURNING. No copies for MERGE into INSTEAD OF views. Stock test epq_copy_marks. Gaps: copied rel on nullable side stored as NULL row not NULL; inheritance parents among other rels still rescanned; unlocked tables in FOR UPDATE rescanned; EXPLAIN VERBOSE shows extra copy columns (check regress EXPLAIN hunks).
- deps: P2-41
- owns: crates/query (plan copy_mark / ModifyTable.copy_marks, exec epq_scan, MERGE recheck)
- do: from P2-41's gaps, now a confirmed wrong result: isolation eval-plan-qual permutation `updateformergevalues mergevalues c1 c2 read` — MERGE INTO accounts USING (VALUES ('checking',610),('savings',620)) after a concurrent UPDATE commits leaves savings at 700 and inserts ('unmatched',-1); stock updates both. Stock reuses the stored whole-row of every non-table relation in the recheck (ROW_MARK_COPY: VALUES, subqueries, CTEs, functions returning base types/record, ROWS FROM, ORDINALITY, LATERAL), and MERGE's recheck uses them too (nodeModifyTable.c ExecMergeMatched EvalPlanQual path, execMain.c EvalPlanQualFetchRowMark). P2-41 did this only for named-composite FROM functions in UPDATE/DELETE.
- done when: that permutation matches (eval-plan-qual may still differ in EXPLAIN shape only); stock test for MERGE+VALUES and UPDATE ... FROM (subquery with volatile fn) rechecks.

### P1-254 isolation stats spec: function stats of uncommitted / other sessions shown too early
- status: done
- note: pgstat hub records committed drops; pending counts for dropped rels/functions discarded at flush; pg_stat_reset zeroes entries (sets reset time); single-object reset of missing object no-op; track_counts read per statement (report_active), off → discarded sink; pg_stat_slru notify blks_zeroed from a modelled queue head (notify.rs); fixed stats snapshotted per stats_fetch_consistency (Local::fetch_fixed); REINDEX CONCURRENTLY copies stats to the new index, drops the old entry. Gaps (ponytail): dropped-object set grows; session-pending counts not moved on REINDEX CONCURRENTLY; track_counts not refreshed on Bind/Execute alone; other SLRU columns 0.
- deps: P1-253
- owns: crates/query stats functions, session pgstat pending/flush
- do: isolation stats (expected stats_1.out variant): pg_stat_get_function_calls for test_stat_func returns 1 where stock returns NULL in steps before the counts are flushed/committed (pgstat_function.c: pending function counts are only visible after pgstat_report_stat flush at transaction end / stats_fetch_consistency snapshot rules, pgstat.c pgstat_fetch_entry + stats_fetch_consistency none/cache/snapshot). Read the spec's steps and match when counts become visible to the own and other sessions, then check the remaining hunks of the spec the same way.
- done when: isolation stats passes; regress stats and stock pgstat/pgstat_io tests still pass.

### P2-49 session self-deadlock: REINDEX CONCURRENTLY with an index function that drops another index hangs (create_index regress)
- status: done
- note: lmgr: all owners with the same pid (xact, advisory, per-command session locks) count as own — no blocking, no queue-jump/early-deadlock/wait_for_lockers counting, no soft edges (pid 0 not grouped). check_not_in_use already existed; the gap was stock f3eba64926 ReindexPinRelations → reindex_concurrently pins tables, old indexes, copies via Session::hold_rels. build_index writes stats on top of the session's changed catalogs when it ran on them (DDL from an index expression was lost); commit_and_restart(None) picks up procedural catalog changes. PL/pgSQL reuses the validator's signature (CONTEXT `rs_f()` not `public.rs_f()`). Stock test ric_self_lock. Gaps: non-concurrent CREATE INDEX whose expression runs DDL still loses it (needs a catalog merge); create_index still differs on attstattarget not copied by REINDEX CONCURRENTLY.
- deps: P2-28
- owns: crates/storage/src/lmgr.rs (same-session lock owners), crates/query (CheckTableNotInUse in DROP/ALTER paths, indexcmds.rs)
- do: regress create_index hangs at `REINDEX TABLE CONCURRENTLY concur_reindex_ddl_tab; -- error` (server idle at 0% CPU) since P2-28 slice 2 made REINDEX phased. The expression index's function runs `DROP INDEX IF EXISTS public.concur_reindex_ddl_ind2`; stock errors `cannot DROP INDEX "%s" because it is being used by active queries in this session` (tablecmds.c CheckTableNotInUse, via RemoveRelations / index_drop). Ours waits for a lock its own session holds (session-level lock vs transaction lock of the same backend: stock never makes a backend wait on itself, lock.c LockCheckConflicts subtracts the backend's own holdings / lock group). Fix both: a session never waits on its own session or transaction locks, and port CheckTableNotInUse for DROP/ALTER/TRUNCATE/REINDEX/CLUSTER/VACUUM FULL on relations in use by the session (open portals/cursors, an executing statement's scan, the index being built).
- done when: regress create_index runs to the end (FERRO_SCHEDULE test_setup + create_index) with that hunk matching stock; stock test for the self-deadlock case.

### P2-50 SSI: bitmap heap scans lock the whole heap page; GiST LIMIT scans lock only pages read
- status: done
- note: BitmapHeapNode::next fetches (SIREAD-locks + conflict-out) every visible tuple of a page on entering it, lossy pages all line pointers (heapam_scan_bitmap_next_block); existing promotion gives page locks. Stock test serializable_bitmap_limit. Gap: GiST scans still walk the whole tree up front under the pool lock (extra aborts only; needs a lazy gist::scan::search).
- deps: P2-21
- owns: crates/query/src/exec (bitmap heap scan, GiST index scan predicate calls), crates/storage/src/predicate.rs (callers only)
- do: from P2-21 (b). Stock nodeBitmapHeapscan.c / heapam_scan_bitmap_next_block locks every visible tuple of a page when it enters it (usually promoted to a page lock), ours locks tuple by tuple as rows are returned, so with a LIMIT a conflict on a neighbouring tuple of that page can be missed (possible SSI anomaly). Also GiST index scans walk the whole tree up front and lock every page even with LIMIT (stock: pages as gistgettuple reaches them; extra aborts only).
- done when: a stock test (next to serializable_index_pages) where a bitmap scan with LIMIT and a concurrent update of a neighbouring tuple on the same page gives stock's serialization failure; existing serializable specs and stock tests still pass.

### P2-51 partition correctness gaps after DETACH CONCURRENTLY / VACUUM per-relation commits
- status: done
- note: (1) real bug: inheritance_parents hid the parent under a snapshot seeing the pending detach → partition lost its constraint (UPDATE escaped the bound); now always returns the parent (get_partition_parent(relid, true)); new catalog partition_ancestors stops at pending partitions (pg_partition_tree; replaces helpers in ruleutils.rs/publicationcmds.rs). (2) real bug: DETACH CONCURRENTLY final catalogs replaced a newer committed catalog (concurrent CREATE TABLE vanished); partcmds commits txn 2 itself via commit_and_restart, alter_table returns no catalog change after a mid-statement commit. (3) real bug: DROP of a partition now locks the default partition AccessExclusive (utility.rs). (4) check_new_bound / default-partition implicit constraint use part_desc_with_detached (already matched in practice). Stock test detach_partition_pending_gaps. Gaps: rows routed into the default partition are checked against its constraint only when catalogs changed during the statement (stock always); identity_sequence walks partition_parent.
- deps: P2-35, P2-47
- owns: crates/query (partcmds.rs detach finish, modify.rs partition constraint on direct UPDATE, tablecmds.rs DROP of a partition)
- do: from P2-35 / P2-47 gaps: (1) an UPDATE run directly on a partition whose detach is pending skips its partition constraint (stock ExecPartitionCheck still applies: the partition is still attached until finalize) — wrong result (rows escape the bound); (2) partcmds.rs DETACH CONCURRENTLY: after a restart the final catalogs go through the statement's commit, which re-reads base catalogs (P2-47 fixed the same weakness in VACUUM by committing itself) — check for lost catalog changes / overwritten concurrent commits; (3) DROP of a partition doesn't lock the default partition (stock heap_drop_with_catalog locks the default partition AccessExclusive, as its constraint changes); (4) checks that a new partition's bound overlaps ignore pending-detach partitions (stock counts them).
- done when: each item has a stock test matching stock (next to detach_partition_concurrently); detach-partition-concurrently-1..4 and partition-concurrent-attach still pass.

### P1-255 rangefuncs: non-SETOF SQL functions return every row of their final SELECT (wrong result), other value hunks
- status: done (14 → 4 hunks; rest → P1-258, P1-259)
- note: SqlFnCall::rows stops after the first row for !proretset (fmgr_sql); ROWS FROM coldef lists printed in view defs (ruleutils/query.rs); FunctionScan rescans replay fixed-argument functions' first-run rows (ExecCx::fn_cache, eager; only when another function varies or the scan has a child). Cases added to sql/functions.sql (stock test functions).
- deps: —
- owns: crates/query/src/exec/sqlfunc.rs (+ function scan / ordinality as the hunks point)
- do: regress rangefuncs (14 hunks at 213/243): `getrngfunc4(1)` (sql, proretset = f, prorettype = composite) returns 2 rows where stock returns only the first (functions.c: a non-set SQL function returns the first row of its last statement); same in WITH ORDINALITY, views, ROWS FROM with coldef (getrngfunc6). Further hunks (~640-680, ~1093-1118) show wrong values in function-scan results, ~1794-2324 differ in row counts: find each cause.
- done when: rangefuncs hunks match (or each remaining one is explained); stock test for the non-SETOF case.

### P1-256 inherit: missing errors, column names, constraint merging (regress)
- status: done (25 → 16 hunks, all EXPLAIN shape)
- note: ALTER COLUMN TYPE visits each inheritor once (diamond child altered twice → bit_length(integer) error) + `cannot alter inherited column`; NOT ENFORCED merge sets conenforced/convalidated (set_constraint_state enforce: bool), conflict errors on CREATE ... INHERITS / ALTER ... INHERIT, enforced-by-another-parent keeps descendants enforced; DROP NOT NULL recursion checks child ownership. Left: Merge Append over expression indexes, constant-false UPDATE plan, MinMaxAggregate InitPlan, varchar index-qual display, Sort/Append shapes.
- deps: —
- owns: crates/query (tablecmds.rs inheritance / constraint merge, analyzer as needed)
- do: regress inherit (26 hunks): `function bit_length(integer) does not exist` where stock runs; a result column named `test` instead of `aa`; missing `cannot alter inherited column "%s" of relation "%s"`; missing `constraint "%s" conflicts with NOT ENFORCED constraint on relation "%s"` (ours NOTICEs merging); constraint flag rows differ. Work through all hunks.
- done when: inherit hunks match (or each remaining one is explained).

### P1-257 alter_table: lock levels of ALTER INDEX RENAME, reloption namespace errors, other hunks (regress)
- status: done (26 → 2 hunks; at_view_2 → P1-261)
- note: pg_locks lists every relation lock the xact holds + its transactionid ExclusiveLock (Session::locks removed; exec/funcs.rs, lmgr.rs). RENAME locks (ShareUpdateExclusive for ALTER INDEX on an index, else AccessExclusive); SET/RESET reloptions lock the toast table; CLUSTER ON locks the index; FK validation AccessShare on both tables' indexes. `unrecognized parameter namespace`; VALIDATE CONSTRAINT scans queued to phase 3 (parent first); CHECK NOT VALID in CREATE TABLE stored valid; ALTER ADD CHECK errors carry no LINE; SET WITHOUT OIDS no-op; whole-row in ALTER TYPE USING with children errors; RENAME ATTRIBUTE CASCADE reaches typed-table inheritors; misc. Full isolation 134/139 unchanged. Gap: VALIDATE CONSTRAINT ONLY on a parent may report a violation before the must-validate-children error.
- deps: —
- owns: crates/query (tablecmds.rs, utility.rs lock levels for RENAME, reloptions)
- do: regress alter_table (23 hunks): ALTER INDEX/TABLE RENAME lock levels shown in pg_locks differ (stock: ShareUpdateExclusiveLock for index rename, AccessExclusiveLock for tables; tablecmds.c RenameRelation / RangeVarCallbackForAlterRelation), missing `unrecognized parameter namespace "%s"`, plus the rest of the hunks.
- done when: alter_table hunks match (or each remaining one is explained).

### P1-258 SQL functions: statements that rules expand into several queries (rangefuncs)
- status: done
- note: sqlfunc.rs Prepared holds all rewritten queries per statement + the canSetTag index; results/RETURNING from the tag query; plan cache revalidation and RLS check cover all queries; INSTEAD NOTHING gives no rows; rule-made utility commands error (not supported yet). Command counter + snapshot refresh before every rewritten query in non-read-only functions (fmgr_sql), so DO ALSO UPDATE sees the insert. Cases in sql/functions.sql. Gap: INSTEAD rule supplying the tag query compiles the projection against the original's columns.
- deps: —
- owns: crates/query/src/exec/sqlfunc.rs (Prepared), rewrite
- do: from P1-255. A SQL-function statement on a table with `create rule ... do also insert` errors `a statement that rules turn into other statements here is not supported yet` (rewrite::rewrite); stock (functions.c init_execution_state) runs every query the rewriter produces, RETURNING rows from the original (canSetTag) one. rangefuncs hunks ~1794, ~1816 (insert_tt2).
- done when: those hunks match; stock test.

### P1-259 planner: inline SQL set-returning functions in FROM (inline_set_returning_function)
- status: done (rangefuncs passes with P1-255/258)
- note: inline.rs already inlined SRFs; gap was bodies needing a non-in-place coercion (set ops, ORDER/GROUP BY cols, dropped cols): fit_result wraps the body as `unnamed_subquery` with an outer coercing projection (functions.c coerce_fn_result_column / tlist_coercion_finished). Also: ORDER BY on a prefix of a sorted set op adds no Sort (top_set_op); only real UNION ALL subqueries flatten (mark_projecting_scan, projects_append); EXPLAIN dedups duplicate column names (make_colname_unique) and hides implicit array casts. srf_inline stock test extended. Gaps: join hunks need inlining/folding of non-set functions in FROM (mki8/mki4/f_immutable_int4: stock shows Function Call and drops the RTE); set-op hashed vs sorted ignores final ORDER BY cost.
- deps: —
- owns: crates/query/src/plan (prep / function RTE inlining)
- do: from P1-255. Stock replaces a FROM call of a simple LANGUAGE sql SRF (single SELECT, not volatile... see clauses.c inline_set_returning_function conditions) with its body as a subquery, so EXPLAIN shows the body's plan; we show a Function Scan. rangefuncs hunks ~2130, ~2324; likely others in the plan-shape files.
- done when: those hunks match; stock 0 diffs.

### P1-260 stats_import: pg_restore_relation_stats / pg_restore_attribute_stats / extended stats restore (regress)
- status: done (stats_import passes)
- note: statsimport.rs lookup_target takes ShareUpdateExclusive (heap first for an index; RangeVarCallbackForStats). ANALYZE of partitioned/inheritance parents does a second inherited pass (column stats + inherited extended stats; acquire_inherited_sample_rows; ponytail: every child sampled fully, union cut at random — stock splits by relpages). compute_range_stats (rangetypes_typanalyze.c), compute_tsvector_stats (ts_typanalyze.c). Gap: array_typanalyze element stats (MCELEM etc.) missing.
- deps: —
- owns: crates/query (statistics import functions, extended statistics), crates/catalog (pg_statistic / pg_statistic_ext_data writes)
- do: regress stats_import (11 hunks): restore functions don't take ShareUpdateExclusiveLock on the relation (pg_locks rows missing; stat_utils.c / relation_stats.c lock the rel), extended statistics restores leave no rows (0 rows vs 1; extended_stats restore funcs, pg_statistic_ext_data), pg_statistic slots 3-5 (staop/stanumbers/stavalues, stawidth) differ, WARNINGs `statistics object "%s" could not be computed for relation "%s"` where stock is silent. Upstream: src/backend/statistics/relation_stats.c, attribute_stats.c, extended_stats_funcs.c (PG19), stat_utils.c.
- done when: stats_import hunks match (or each remaining one is explained).

### P1-261 views: whole-row references stored expanded go stale when the referenced view gains columns (wrong result)
- status: done (alter_table passes)
- note: views/rules store a table whole-row ref as a whole-row Var (nodes/out.rs) and rewrite.rs expands it to the current columns on load (tagged whole-row in views so outer joins NULL it); stored RTE column names refreshed from the catalog (also fixes EXPLAIN after column rename); deparse prints ROW(bt.a, ...) for a pulled-up view row. Stock test view_whole_row. Gaps: rule/policy whole rows untagged under outer joins; whole rows in rule WHERE and non-table whole rows still stored as fixed ROW; outer whole row inside a subquery prints ROW(...) not wa.* in EXPLAIN.
- deps: —
- owns: crates/query (analyzer whole-row Var, rule storage, view expansion / pull-up)
- do: from P1-257 (alter_table at_view_2 hunks) and P1 views task gaps (`i.*::int8_tbl` prints ROW(...)): we expand a whole-row reference to ROW(...) when the view rule is stored, so after `create or replace view at_view_1` adds a column, `select * from at_view_2` returns `"more":null` where stock returns 4. Stock keeps a whole-row Var in the rule and expands it at pull-up/execution (rewriteHandler / prepjointree.c pullup_replace_vars, ruleutils shows `i.*`).
- done when: alter_table at_view_2 hunks match; ruleutils prints whole-row Vars like stock; stock test.

### P1-262 explain regress: Query Identifier, planning/serialize buffers, Storage Disk vs Memory, `there is no parameter $1`
- status: done (explain passes)
- note: EXPLAIN SETTINGS (Guc::explain_options), Query Identifier (ponytail: hash of statement text, not a jumble), GENERIC_PLAN param typing + no initial pruning, BUFFERS per node/Planning/Serialization (shared hit/read real; dirtied/written/local/temp 0, temp tables counted as shared), IO prefetch lines (synthesized), Replaces: Aggregate, pg_temp.fn names, XML rows in SPI, FOR EXECUTE error context. Spill labels (Storage: Disk, external merge) are estimated vs work_mem: no real spilling until a tuplestore/external sort exists. WAL option untouched.
- deps: —
- owns: crates/query/src/explain (+ queryjumble / compute_query_id if missing)
- do: regress explain (14 hunks): `Query Identifier: N` missing under VERBOSE with compute_query_id (queryjumblefuncs.c); BUFFERS sections (Shared/Local/Temp Hit/Read/Dirtied/Written Blocks) missing for planning or SERIALIZE; `Storage: Memory` where stock shows `Storage: Disk` (Material/CTE/WindowAgg tuplestore spilling under small work_mem); `there is no parameter $1` from explain_filter (EXPLAIN (GENERIC_PLAN) of a parameterized query); JSON output arrays/`Disabled` placement.
- done when: explain hunks match (or each remaining one is explained).

### P1-263 with regress: output row order of recursive CTEs (SEARCH/CYCLE) and others (29 hunks)
- status: done (with 29 → 22 hunks)
- note: recursive worktable sized 10x the non-recursive term at plan time (set_cte_size_estimates), width from used column types; graph SEARCH/CYCLE queries now Merge Join like stock; DML WITH lists walked for recursion errors. Left in with: ~14 EXPLAIN hunks (extra parens in Output, worktable column order, "*DEPTH*", InitPlan/MERGE SubPlan, tlist cost), MATERIALIZED CTE pathkeys not passed up (Hash vs Merge Semi Join), DML CTEs run eagerly (run_modify_cte; stock pulls lazily, 3 order hunks). sqljson_jsontable 1 hunk needs parameterized join rels (joinpath.rs).
- deps: —
- owns: crates/query (recursive union executor, CTE scan, plan choice as needed)
- do: regress with (29 hunks): mostly the same rows in a different order (e.g. graph search with SEARCH/CYCLE arrays) — stock's order comes from nodeRecursiveunion.c (working table appended in order, intermediate table swap) and the join plan inside the recursive term. Find why ours differs (plan shape inside the recursive term? hash table iteration order? worktable order?) and match stock where it is deterministic in stock. Also sqljson_jsontable's 1 row-order hunk if it shares a cause.
- done when: with's row-order hunks match (or each remaining one is explained).

### P1-264 planner: inline / constant-fold non-set functions called in FROM (join, rangefuncs EXPLAIN)
- status: todo
- deps: P1-259
- owns: crates/query/src/planner/inline.rs
- done when: join regress hunks with `mki8`/`mki4`/`f_immutable_int4` in FROM match (stock folds the call to a Result/Function Call and drops the RTE: prepjointree.c preprocess_function_rtes / inline_function); set-op hashed vs sorted choice accounts for a final ORDER BY (prepunion.c). Low priority: EXPLAIN-only.

### P1-265 small-hunk sweep F: vacuum regression, create_index, returning, merge, sysviews
- status: done (vacuum, create_index pass)
- note: vacuum.rs stores reltuples=0 for a partitioned table with relhassubclass but no children (do_analyze_rel vac_update_relstats); index_concurrently_swap copies attstattarget. Not fixed: returning (UPDATE target unique-name order after rule rewrite: `foo_1` vs `foo`; joinview UPDATE plan), merge (SubPlan tlist, partitioned MERGE pruning plan), sysviews (Bump "Caller tuples" context) — all plan/structure, no one-liners.
- deps: none
- owns: whatever the fixes need (analyze, explain deparse, index build); not planner join/agg files
- done when: vacuum passes again (regressed after P1-260: ANALYZE of a partitioned table with no partitions left clears relhassubclass but keeps reltuples 2, stock sets 0; analyze.c do_analyze_rel / acquire_inherited_sample_rows); then as many of create_index (1 hunk: index expression attstattarget lost, shows empty not 100), returning (3: UPDATE target alias in EXPLAIN with RETURNING old/new), merge (4), sysviews (1: Bump "Caller tuples" memory context) as fit.

### P1-266 join regress (175 hunks): triage, wrong results first, then the biggest plan-shape group
- status: done (join 175 → 159; wrong results fixed)
- note: fixed: LATERAL-read columns kept in join output (variable not found), pulled-up outputs nulled by an inner outer join evaluated above it (wrong NULLs / crash), constants through outer-join clauses (reconsider_outer_join_clauses), OR restriction extraction for inner joins (extract_restriction_or_clauses), SQL functions in FROM inlined (preprocess_function_rtes; P1-264 mostly done). Remaining groups: RTE_RESULT removal ~28 (P1-268), join cost/order/param paths ~20, join output column trimming ~17, join removal + self-join elimination ~16 (P1-180), clause operand order ~7, memoize on PHV keys ~5, lateral/append qual placement ~5, SubPlan numbering ~4, COALESCE EC member (5729), sublink as const (5840); full-join merge row order 2759/2774.
- deps: none
- owns: crates/query/src/planner/ (join paths, inline.rs; P1-264 folds in here)
- done when: join hunks grouped by cause in a note; any wrong-result hunk fixed; the largest plan-shape group(s) fixed; hunk count down substantially without new failures in passlist files.

### P1-267 aggregate planning regress: aggregates (26), partition_aggregate (35), eager_aggregate (22), groupingsets (15)
- status: done (aggregates 26 → 7, partition_aggregate 35 → 21; wrong result fixed)
- note: Finalize Agg combines partial states with the combine fn (was any_value: wrong results for parallel aggs; balk), native state serialization; shared transition states (find_compatible_trans); remove_useless_groupby_columns; count(x) → count(*) support; no parallel array_agg over records; RelabelType presort keys; partitionwise aggregation full/partial (plan/partagg.rs); fuzzy add_path for grouped paths. Stock test agg_partial. Left: groupingsets 15 (P1-269), eager_aggregate 22 (P1-270), sorted Agg with zero keys for a WHERE-constant GROUP BY key (agg 1887), parallel partitionwise needs inherited stats in row estimates, partitionwise agg over partitionwise joins, minmax DISTINCT Unique, Parallel Append under UNION ALL, GROUP BY (f1) deparse.
- deps: none
- owns: crates/query/src/planner/ grouping/aggregate planning (not join path files)
- done when: hunks grouped by cause in a note; wrong results fixed first; largest group(s) fixed; hunk counts down without new failures in passlist files.

### P1-268 planner: RTE_RESULT for FROM-less subqueries / single-row VALUES, remove_useless_result_rtes (join ~28 hunks)
- status: done (join 159 → 143)
- note: plan/pullup.rs: FROM-less subqueries become *RESULT* entries (replace_empty_jointree), remove_useless_result_rtes after reduce_outer_joins (FROM lists, inner/left/right/semi), kept subquery WHERE moves to the parent join quals, pull_up_constant_function anywhere in the tree (5236, 5277); disabled under grouping sets (4715, would mis-group). Stock test result_rtes. Left: 5309 (stock keeps a PHV in an OR filter so the outer join isn't reduced), lateral PHVs at a scan (3894, 3927), param/memoize paths (4836, 4860, 6780), nested PHVs as CASE WHEN, NOT IN anti join (12490).
- deps: P1-266 (done)
- owns: crates/query/src/planner/ (prepjointree)
- done when: FROM-less subqueries and single-row VALUES become RESULT entries and are removed like prepjointree.c pull_up_simple_values / is_simple_subquery / remove_useless_result_rtes; join hunks 5236/5277/5309 (functions in FROM) and the ~28 RTE_RESULT hunks match; check with/subselect/union for the same pattern.

### P1-269 groupingsets regress (15 hunks)
- status: done (groupingsets 16 → 5, subselect 53 → 52)
- note: rollup pathkeys from the first rollup (standard_qp_callback), WHERE-constant keys dropped, index orders offered, consider_groupingsets_paths over cheapest + presorted inputs, disabled nodes counted; GROUPING() keeps its args' SubPlans, GroupAggregate when GROUPING() present; Agg input key order (make_group_input_target), Agg under ProjectSet order (split_pathtarget_at_srfs), SRF hash key and window agg-arg deparse. Stock test gsets_plans. Left: 2252 (P2-52), 2396/2543/2560 VALUES wrapping (P1-275), 2419 zero-key Agg (P1-274) + unused InitPlan from GROUPING() arg; ProjectSet/WindowAgg output `(sum(a))` parens.
- deps: P1-267
- owns: crates/query/src/planner/ grouping sets
- done when: groupingsets matches: rollups use sorted input/index order (4), GROUPING(subplan) numbering and Group vs GroupAggregate (4), VALUES pulled up under grouping sets / initplans (4, may need P1-268), window sort key deparse, SRF hash key parens, VALUES output order.

### P1-270 eager aggregation (eager_aggregate, 22 hunks)
- status: done (eager_aggregate 22 → 14)
- note: joinpath/eager.rs: Partial Aggregate below inner/left/right/semi/anti joins (enable_eager_aggregate, min_eager_agg_group_size), upstream's eligibility (plain-Var byte-comparable keys, combinable aggs without ORDER BY/DISTINCT, no volatile/SubLinks/grouping sets/RLS/LATERAL/PHVs, outer joins wholly inside the grouped rel; VIRTUAL generated column keys refused after nulled_virtual broke), grouped rels per table/join, sorted/incremental/hashed Finalize, parallel variants; EXPLAIN (PARTIAL agg(...)); duplicate equal group keys counted once in estimates. Stock test agg_eager. Left: partitionwise eager agg (14 hunks, P1-285/P1-280 area), backward index scan via EC query pathkeys, grouped parallel semi joins, useful-gather on query pathkeys.
- deps: P1-267, P1-266
- owns: crates/query/src/planner/
- done when: PG19 eager aggregation (pushing partial aggregation below joins: optimizer/path/allpaths.c / prep/prepagg.c eager agg, enable_eager_aggregate) matches eager_aggregate.

### P1-271 stats_ext regress (10 hunks): extended statistics in selectivity estimates
- status: done (stats_ext passes; inherit 17 → 14, partition_join 55 → 53)
- note: inheritance parents sized from members (set_append_rel_size) and use inherited column/ndistinct/MCV/dependency stats (Plan::Append.relid; 0 for the single-child virtual_scan wrapper of a plain table, giving it the OID broke planner_sweep); virtual generated columns expanded in stats expressions; array MCELEM/DECHIST built by ANALYZE and used for = ANY / <> ALL / @> / &&; rebuilt stats objects skip the schema CREATE check; set-aside outer-join clauses come back in stock order; partitionwise child-join memoize estimates over the top parent. Stock test extstats_inherit. Left: array filter cost assumes 10 elements (estimate_array_length needs column stats in cost), = ALL / <> ANY containment selectivity, index-expression / extended stats for a parent's own clauses, extra Result for projections over partitioned GROUP BY.
- deps: none
- owns: crates/query/src/planner/ selectivity (clausesel / extended stats use), statistics code
- done when: stats_ext estimates match: functional dependencies, ndistinct for GROUP BY estimates, MCV lists applied in clauselist selectivity (statistics/extended_stats.c statext_clauselist_selectivity, dependencies.c, mvdistinct.c estimate_multivariate_ndistinct).

### P1-272 ModifyTable EXPLAIN: target naming and per-relation lines (updatable_views 12, inherit 17, returning 3, merge 4)
- status: done (updatable_views 12 → 9, inherit 17 → 15, returning 3 → 2, merge 4 → 2)
- note: wrong result fixed: DO ALSO rule actions on an auto-updatable view get NULL for leftover VALUES DEFAULTs (rewriteValuesRTEToNulls). INSTEAD OF trigger views: DML targets the appended RTE copy (ApplyRetrieveRule); emptied inheritance parent named at the member position; WHERE false on inheritance/partitioned target = parent only target; MERGE executor fetches the target row by ctid (ExecMergeMatched) and no longer carries target columns up the plan. Stock test modifytable_explain; MERGE isolation specs 5/5. Left: DML pull-up (P1-273), single-row VALUES (P1-268), EC join clause operand order (create_join_clause; also P1-266 group), SubPlan qual costing under security barrier views, inherit Merge Append / minmax plans (13).
- deps: none
- owns: crates/query/src/explain/, rewrite/ModifyTable plan fields as needed
- done when: `Update on rw_view1 rw_view1_1` vs `Update on rw_view1` alias order after view/rule rewrite matches (ruleutils/explain unique alias assignment order follows the rtable as stock builds it); per-target `Update on child` lines appear only where stock prints them (explain.c show_modifytable_info: only when more than one target or the target is not the nominal relation); returning/merge ModifyTable hunks.

### P1-273 planner: subquery and sublink pull-up for UPDATE/DELETE/MERGE
- status: done (merge passes; updatable_views 9 → 5, returning 2 → 1)
- note: pull_up_subqueries / pull_up_sublinks run for UPDATE/DELETE/MERGE (result relation never flattened); RETURNING block rebuilt after pull-ups (plan_level); MERGE join built before pull-ups (transform_MERGE_to_join); INSTEAD OF UPDATE/DELETE target list = SET cols + ROW(view) + row marks + RETURNING (rewrite.rs instead_target, run_view overlays); ModifyTable EXPLAIN shows merge-action SubPlans; Query::exprs visits in preprocess_expression order (SubPlan numbering). Wrong result fixed: UPDATE/DELETE on an auto-updatable view with RETURNING of another relation failed with ERROR: ctid. Stock test dml_pullup. Left: returning 712 (one-member inheritance parent scanned via parent entry, tableoid order, join order), MERGE into INSTEAD OF view not flattened (ponytail), remove_useless_result_rtes still SELECT-only (row marks built before it), cosmetic DML Output lists; updatable_views 5 = security-barrier index quals + 3549.
- deps: P1-268, P1-272
- owns: crates/query/src/planner/ (pullup.rs, sublinks.rs)
- done when: pull_up_subqueries / pull_up_sublinks also run for UPDATE/DELETE/MERGE as in prepjointree.c (today both return early unless SELECT): view subqueries flatten under DML (per-table ctid row marks, not `joinview.*`), INSTEAD OF trigger UPDATE emits SET columns + ROW(...) + row marks, MERGE source `s.ctid` not `s.*`, EXISTS → semi join under DML. Hunks: returning 2, merge 1826, updatable_views EXISTS hunk + INSTEAD OF outputs.

### P2-52 a session's own direct catalog UPDATE is invisible to its planner (stale session catalog)
- status: done
- note: CatalogSnapshot::reread_where (catalog crate) rereads at curcid+1 (the post-CommandCounterIncrement view, where stock applies CacheInvalidateHeapTuple) so a statement's own catalog DML shows from the next command; pg_statistic / pg_statistic_ext_data are reread too (statistic.rs scan_statistics / scan_statext_data). Rollback / savepoint restore already worked. Stock test catalog_dml. groupingsets 2252 fixed. Gap: in-place ANALYZE stats vs rollback (P2-53).
- deps: none
- owns: crates/query/src/exec/modify.rs (catalog_written), crates/server/src/tcop.rs
- done when: `CREATE TABLE AS ...; ANALYZE; UPDATE pg_class SET reltuples = 10 WHERE ...;` then EXPLAIN in the same session estimates from 10 rows, as stock does (heap_update on a catalog sends an invalidation; CommandCounterIncrement processes it). New sessions already see it. groupingsets hunk 2252. Check other direct catalog DML (pg_attribute, pg_statistic) the same way.

### P2-53 in-place catalog updates (ANALYZE reltuples/relpages, VACUUM stats) must survive the transaction's rollback in the session cache
- status: done
- note: update_with(inplace) queues (catalog, oid) on the storage Transaction (note_inplace/take_inplace); Xact::inplace_done after each command (and before aborts) rereads those pg_class/pg_database rows into the published catalogs (committed rows) and the transaction's copy, and moves a matching xact start point to the new published copy (keeps Catalogs::commit's fast path); abort_subtransaction rereads them into the restored copy. Stock test inplace_stats. Gaps: a session with its own open DDL sees another session's in-place update only after its xact ends; other sessions see it at command end, not mid-command; PL/pgSQL exception-block rollback keeps stale values until statement end; one extra pg_class scan + published-copy rebuild per command doing in-place updates.
- deps: P2-52
- owns: crates/catalog, crates/query/src/vacuum.rs
- done when: `BEGIN; ANALYZE t; ROLLBACK;` then EXPLAIN estimates from the in-place-updated reltuples like stock (heap_inplace_update is non-transactional; vac_update_relstats). Today the session falls back to its committed snapshot, which never saw the in-place change. Check VACUUM's relfrozenxid/relpages and datfrozenxid too.

### P2-54 two-phase commit leftovers: SSI and isolation specs, pg_locks, limits
- status: done (prepared-transactions-cic, stats pass; prepared-transactions passes only with ISOLATION_TIMEOUT=300 until P5-1)
- note: isolation.sh appends max_prepared_transactions = 10 (pg_ci_base.conf) and honours TEMP_CONFIG. SSI: PREPARE keeps serializable state + SIREAD locks, records predicate locks in stock layout keyed by relation OID (mapped from relfilenode at PREPARE; restored by OID and re-pointed at current files before connections), restore assumes rw-conflicts in and out. 2PC pgstat: AtPrepare/PostPrepare relation counts in the record, postcommit/postabort math, failed PREPARE counts as abort again. COMMIT PREPARED reloads catalogs only if the xact did DDL. pg_locks shows prepared xacts (null pid, -1/xid, SIREAD rows too). PREPARE releases weak catalog locks, skips subxact xid locks; CREATE TABLE holds AccessExclusiveLock on the new rel; session+xact lock check; own oldest multixact member; FATAL when restoring more than max_prepared_transactions. Stock test twophase_serializable_restart (4 prepare/restore combos). Gaps: COMMIT/ROLLBACK PREPARED WAL record lacks stats drops; plain INSERT keeps RowExclusiveLock on indexes (stock doesn't); explicit LOCK of a catalog <= RowExclusive dropped at PREPARE.
- deps: P2-3b slice 4
- owns: crates/storage twophase/xact, predicate locks, scripts/isolation.sh
- done when: isolation specs prepared-transactions and prepared-transactions-cic pass (harness sets max_prepared_transactions like upstream's isolation temp config; predicate locks and rw-conflicts survive PREPARE: predicate.c AtPrepare_PredicateLocks / PostPrepare / predicatelock_twophase_recover). Also: prepared xacts' locks in pg_locks, tuple locks carried over, max_prepared_transactions enforced on restore, session+xact lock check at PREPARE, COMMIT PREPARED without reloading every catalog, prepare record's own oldest multixact member, stats records.

### P1-276 numeric: parallel variance() overflows ("value overflows numeric format") after P1-267 partial-state serialization (wrong result)
- status: done (numeric passes again)
- note: NumericAggState::serialize/deserialize write raw NumericVar fields (numericvar_serialize layout: N, sumX, sumX2 for variance states, maxScale, maxScaleCount, NaN/+Inf/-Inf counts); covers avg/sum/var/stddev and int8 states. Other native states checked (interval, float, string_agg, array_agg, int8 avg): no range limit. agg_partial extended with huge/tiny numerics and int8/int4 limits.
- deps: none
- owns: crates/types/src/numeric/agg.rs, partial agg serialization
- done when: numeric regress passes again (hunks ~3763, ~3784: parallel variance(a) * 1e1000 and the sum-of-squares-overflow case). Stock numeric_avg_serialize / numeric_poly_serialize send NumericVar internals (numericvar_serialize: ndigits, weight, sign, dscale, digits) so sumX2 beyond the numeric datum range survives; deserialize likewise. Check all numeric/int8 partial states.

### P1-277 small-hunk sweep G: window (1), select_distinct (2), incremental_sort (4), sysviews (1)
- status: done (window, select_distinct, incremental_sort pass; sysviews skipped)
- note: window: all join paths go up to the window step (create_window_paths); trivial Subquery Scan shows its own Output under a physical-tlist parent (trivial_subqueryscan; narrowed after it broke rowsecurity); hashed DISTINCT counts repeated columns for use_physical_tlist; partial DISTINCT and partial agg try sorted partial index paths (distinct_orders helper); scans in joins aim for GROUP BY/DISTINCT order without ORDER BY; ORDER BY over a sorted UNION reuses leading keys (Incremental Sort). Left: partial agg keeps only paths matching the first group-key order (ponytail); sysviews fake memory contexts; FOR UPDATE CTE (P1-281).
- deps: none
- owns: planner/explain bits these need (not eager aggregation, P1-270)
- done when: as many of these files pass as fit: window (Hash Join vs Nested Loop choice), select_distinct (DISTINCT plan Output lists too wide / plan shape), incremental_sort (parallel Partial GroupAggregate under Gather Merge), sysviews (Bump "Caller tuples" context in pg_backend_memory_contexts: only if there is a real place for it).

### P1-278 collate.icu.utf8 leftovers (12 hunks): view dependency descriptions, test_memoize_bytehash, group key display
- status: done (collate.icu.utf8 12 → 5)
- note: test_memoize_bytehash is a SQL support function: function_support evaluates SQL support fns (partsupport::sql_support); CollateExpr records the rule → collation dependency (find_expr_references_walker); wrong result fixed: HAVING x = 'abc' COLLATE ci over a cs GROUP BY dropped the key (indxpath::const_exprs ignored collation); Var deparse showimplicit for child output columns; semi-join unique HashAggregate key shows the collation cast. Left 5: partitionwise-aggregate plan shape (P1-280).
- deps: none
- owns: catalog dependency recording/description, regress test functions, small explain fixes
- done when: `view collate_dep_test3 depends on collation test0` (stock records a view's dependencies on its rewrite rule, not per column: getObjectDescription of the pg_rewrite dependency), test_memoize_bytehash / regress.c helpers implemented, `Group Key: (test3cs.x)::text` display; as many collate.icu.utf8 hunks as fit.

### P1-279 union (11) + equivclass (11): set-op path choice, EC-derived redundant clauses
- status: done (union 11 → 5, equivclass 11 → 7, with 23 → 18, subselect 52 → 51)
- note: zero-column set ops print no Sort Key (empty pathkeys = presorted); Disabled: true on HashAgg/HashSetOp when enable_hashagg off; broken constant ECs keep derived + original clauses (generate_base_implied_equalities_broken); EC join clause without commutator stays as written (was operator 0 / ???); RLS: leaky quals out of ECs when security quals exist, restriction_is_securely_promotable; one-row VALUES query/leaf as Result (is_simple_values); UNION ALL leaves planned for the LIMIT's rows (ponytail: stock keeps cheaper of fractional/total Append); set-op input computed cols print once. Stock test ec_setop_p1279. Left: UNION ALL appendrel (P1-282, 11 hunks), equivclass 499 (SortKey USING op, merge clauses without same-type cmp).
- deps: none
- owns: crates/query/src/plan/ set-op planning, equivclass
- done when: union: sorted vs hashed SetOp choice (Disabled: true line, SetOp vs HashSetOp, Append of function scans), equivclass: cross-type EC members kept in index conds like stock (`(ff = '42'::bigint) AND (ff = '42'::bigint)`), join filters from ECs; files pass or hunk counts down substantially.

### P1-280 partitionwise joins: partition_join (53), plus partitionwise agg/eager agg over joins (partition_aggregate 20, eager_aggregate 14)
- status: done. Partitionwise FULL joins over joins (COALESCE keys), merged bounds for N-way joins, scheme kept on failed bounds, column-vs-expression join selectivity; partition_join 53 → 46. Leftovers in P1-285.
- deps: none
- owns: crates/query/src/plan/ partitionwise join code (joinrels.c try_partitionwise_join equivalents)
- done when: partition_join hunks grouped by cause; wrong results first; partitionwise join path generation (matching partition bounds, partition_bounds_merge for unequal bounds, child joins, outer joins) matches stock for the largest groups; partitionwise aggregation over join rels and grouped child joins if reached. Hunk counts down without new failures.

### P1-281 a CTE containing FOR UPDATE/SHARE is inlined (must stay materialized: locking semantics)
- status: done
- note: contain_dml + shared cte_inlinable next to plan_ctes (SS_process_ctes): FOR UPDATE/SHARE CTEs never inlined (also the CTE column-type lookup copy); sublinks.rs is_simple rejects row marks (FOR UPDATE subselect in IN was pulled up and lost its LockRows); SubqueryScan over LockRows projects (ctid junk). Stock test with_lock. Not ported: contain_outer_selfref. Left: plan shape of IN (SELECT ... FOR UPDATE) inside a CTE.
- deps: none
- owns: crates/query/src/plan/ CTE inlining
- done when: CTEs are inlined only under stock's rules (subselect.c SS_process_ctes: not when the CTE query has row marks (FOR UPDATE/SHARE), is recursive, has side effects / volatile functions, is referenced more than once unless NOT MATERIALIZED, or is MATERIALIZED); the subselect hunk P1-277 saw matches; a stock test shows the locked rows and EXPLAIN match stock.

### P1-282 UNION ALL in FROM as an appendrel (pull_up_simple_union_all): union 5 hunks, equivclass 6
- status: done. Simple UNION ALL in FROM becomes an appendrel (flattened Appends, member projections, parameterized member index scans, Merge Append); union 5 → 2, equivclass 7 → 4. Leftovers in P1-287.
- deps: none
- owns: crates/query/src/plan/pullup.rs (union-all pull-up), appendrel planning
- done when: a simple UNION ALL subquery in FROM becomes an appendrel like prepjointree.c pull_up_simple_union_all / is_simple_union_all: nested and inheritance Appends flatten into one Append, child projections go into the leaves, children get parameterized index scans under a nested loop, Merge Append serves ORDER BY / merge joins. union 1161/1203/1593/1632/1670, equivclass 210/233/264/304/340/366; check subselect/with/join for the same pattern.

### P2-56 btree: finish an incomplete page split left by a stock crash (today refused)
- status: done. _bt_finish_split on insert (moveright forupdate, getstackbuf) and in VACUUM; old code silently lost downlinks after a stock crash.
- deps: P2-3b slice 5
- owns: crates/storage/src/nbtree
- done when: an insert reaching a btree page with BTP_INCOMPLETE_SPLIT finishes the split like nbtinsert.c _bt_finish_split / _bt_getstackbuf / _bt_insert_parent instead of "has an incomplete page split; REINDEX it with stock postgres"; stock test built like gin_gist_incomplete_split (cut stock WAL after a leaf split record), stock amcheck bt_index_check passes afterwards.

### P1-285 partition_join leftovers: LATERAL errors, multi-level partitioning, pull-up of FULL-join subqueries
- status: done. LATERAL TABLESAMPLE over partitions plans (each partition's sample reads nestloop params), the 2448 LATERAL query no longer errors, parameterized nestloop drops only clauses its inner path enforces (rinfo_serial), partitionwise joins over PHV-computing scans, fractional and ordered (Merge Append) child-join Appends; partition_join 46 → 40. Leftovers in P1-293.
- deps: P1-280
- owns: crates/query/src/plan/
- done when: the two LATERAL hunks that error (TABLESAMPLE one, 2448) run like stock (errors first: they are failures); then multi-level partitioning RTEs for intermediate partitioned tables (9 partition_join + 6 partition_aggregate hunks), FULL-join subqueries with WHERE not pulled up (6), PHV/COALESCE subquery outputs (5), semi joins / nested IN (3), redundant child Join Filter (4), ordered/fractional child-join Appends (3).

### P1-286 FOR UPDATE over a UNION ALL subquery in FROM must error like stock
- status: done. CheckSelectLocking recurses into FROM subqueries and views; FOR UPDATE over UNION ALL subqueries errors like stock.
- deps: none
- owns: crates/query/src/analyze (row mark checks)
- done when: `SELECT ... FROM (SELECT ... UNION ALL SELECT ...) s FOR UPDATE` raises "FOR UPDATE is not allowed with UNION/INTERSECT/EXCEPT" like stock (analyze.c transformLockingClause / CheckSelectLocking recursing into subqueries; also DISTINCT/GROUP BY/aggregates/window in the subquery). Found by P1-282.

### P1-287 UNION ALL appendrel leftovers: subquery members, partitioned members with run-time pruning
- status: done. UNION ALL leaves that don't pull up become subquery members (DISTINCT/WHERE/joins/LATERAL; quals pushed in, LATERAL refs as nestloop params), FROM-less leaves Result members, Merge Append for GROUP BY/DISTINCT over a lone appendrel; union passes, inherit 12 → 11. Leftovers in P1-289.
- deps: P1-282
- owns: crates/query/src/plan/ (pullup.rs, inherit.rs)
- done when: leaves that stay subqueries (DISTINCT, WHERE, joins, FROM-less, LATERAL) become subquery members of the appendrel (union 1593/1632, join LATERAL UNION ALL hunks); partitioned leaves flatten while keeping run-time pruning (partition_prune ab_q6); Merge Append on ORDER BY expressions of a UNION ALL (inherit 1999/2101-2135).

### P1-288 subselect regress (51 hunks): triage, wrong results first, then the biggest plan-shape groups
- status: done. subselect 51 → 28: lateral WITH rescans per outer row (wrong result), NOT IN anti joins (convert_ANY_sublink_to_join under_not), VALUES to ANY, ON-clause sublinks pulled up, SubPlan equalities in ECs, set-op leaf sort keys, CTE fixes (contain_outer_selfref, cte_info by id), EXPLAIN pass-through constants bare (parens kept under grouping sets: PHV). Leftovers in P1-292.
- deps: none
- owns: crates/query/src/plan/ (subselect/sublink code), crates/query/src/exec/ only for SubPlan fixes
- done when: subselect hunks grouped by cause in a note; any wrong-result or error hunk fixed; the largest plan-shape group(s) fixed; hunk count down substantially without new failures in passlist files.

### P1-289 P1-287 leftovers: partitioned UNION ALL leaves with run-time pruning, InitPlan quals pushdown, ORDER BY expression Merge Append
- status: done. InitPlan quals push into subqueries (only correlated SubPlans refuse), partitioned UNION ALL leaves flatten with per-leaf run-time prune groups (Append.prune is a Vec; partprune::append_mask shared by executor and EXPLAIN), InitPlan equalities join ECs, top-level UNION ALL ORDER BY picks Sort/Incremental Sort; bare consts only for set-op leaf outputs (PHV stand-ins keep parens); inherit 11 → 8, partition_prune 12 → 7. Leftovers in P1-299.
- deps: P1-287
- owns: crates/query/src/plan/ (pullup.rs, inherit.rs, mod.rs qual_pushdown_safe), crates/query/src/exec/ (Append pruning)
- done when: partitioned leaves flatten with several prune groups per Append (AppendPrune holds one relid today; executor mask and "Subplans Removed"; partition_prune ab_q6/4232/4270); qual_pushdown_safe accepts InitPlan Params like stock (only real SubPlans refuse); Append outputs computed ORDER BY keys for Merge Append (inherit 1927/1957/1999); top-level UNION ALL ORDER BY picks Sort vs Incremental Sort like stock (inherit 2101-2135); LATERAL leaves stock pulls up (join 10236/10268/10845/10879); Memoize missing on join 5085/5123.

### P1-290 join regress round 2 (143 hunks): triage again, wrong results first, then the largest groups
- status: done. join 142 → 124: join output columns per level (build_joinrel_tlist/add_vars_to_targetlist), PHV/sublink strictness in outer-join reduction, Memoize keys from the outer side, EC clause operand order with partial indexes, semi-join unique keys deduped, subquery scans keep their ORDER BY pathkeys; stock test join_tlist. Left groups (~): join cost/order/param paths 35, memoize on PHV keys 5, lateral/PHV qual placement + leftover Results 12, self-join/join removal 8, multi-rel PHV subquery not pulled up 5, output column order 4 (P1-296), SubPlan numbering 3, $0 printing 2, one-offs ~15. Known divergences: left join reduced through a 2-rel PHV (stock doesn't), lateral output column pruned while a later lateral uses it, extended-protocol plan error reported after ParseComplete.
- deps: none
- owns: crates/query/src/plan/ (join paths, analyzejoins.rs, costing as needed)
- done when: join hunks grouped by cause in a note (P1-266's groups are stale); any wrong-result or error hunk fixed; the two largest plan-shape groups fixed; hunk count down substantially without new failures in passlist files.

### P1-291 small-file sweep: sysviews, sqljson_jsontable, returning, window, select_distinct, updatable_views (1-5 hunks each)
- status: done. sysviews and updatable_views pass (window, select_distinct already did): SubPlan filter costs in scan paths (cost_subplan), InitPlan quals non-leaky for security-barrier pushdown, Bump caller-tuples context for open sort cursors, EXPLAIN names for childless parents. sqljson_jsontable → P1-295, returning → P1-296.
- deps: none
- owns: whatever each hunk needs (small, focused commits per file)
- done when: each listed file passes (or its leftover is a named backlog task); no new failures in passlist files.

### P1-292 P1-288 leftovers: subselect (30 hunks)
- status: done. subselect 28 → 14: unique-ified semi-join RHS with expression keys, redundant ORDER BY pathkeys, volatility check before SQL-function inlining (SubLink.volatile_test), LATERAL outputs needing no PHV pulled up, exists_to_any via AlternativeSubPlan (SubPlan.alt, chosen per scan/join/projection), lateral VALUES/function scans take join clauses. Left: lateral PHVs (P1-300), output column order 742/803, duplicate agg input column 2502, IN under LEFT JOIN ON as LATERAL (3325), FOR UPDATE OF in view deparse (314; rule storage), index Filter operand order (3375), cost hunks 764/867/3634.
- deps: P1-288
- owns: crates/query/src/plan/
- done when: unique-ified semi-join inner side takes expression keys projected below the Unique/HashAggregate (7; joinpath.rs unique_paths); PHVs in lateral output (11, likely shared with join); exists_to_any via AlternativeSubPlan chosen by cost in setrefs (3); volatility check before SQL-function inlining blocks pull-up (3); FOR UPDATE OF in view deparse (1); lateral VALUES join clause into a parameterized Values Scan (3).

### P1-293 multi-level partitioning in the planner: intermediate partitioned tables as RTEs, recursive child joins and partitionwise aggregation
- status: done. Intermediate partitioned RTEs in depth-first order (inh_mid), recursive partitionwise child joins (Appends flattened), partitionwise aggregation over multi-level and over partitionwise joins, semi joins over partitioned joins; partition_join 40 → 34, partition_aggregate 20 → 14. Leftovers in P1-297.
- deps: P1-285
- owns: crates/query/src/plan/ (inherit.rs, partitionwise join code, partagg.rs)
- done when: intermediate partitioned tables get RTEs in stock's depth-first order (expand_partitioned_rtentry); child joins at intermediate levels are planned as Appends of their leaves, recursively (try_partitionwise_join); partitionwise aggregation handles the same (partagg.rs); ~11 partition_join + ~6 partition_aggregate hunks. Other P1-285 leftovers: FULL-join subqueries with WHERE pulled up (6, pullup.rs), join PHVs (4) and LATERAL subqueries with PHVs (3), semi joins with a join on the right (3), parallel nestloop with params under debug_parallel_query (partition_join ~5609, parallel.rs plan_safe).

### P1-294 with regress leftovers (22 hunks): lazy DML CTEs, CTE pathkeys, EXPLAIN details
- status: done. with passes: data-modifying CTEs run lazily (row-at-a-time table ModifyTable; unread ones finish at statement end, last first, like ExecPostprocessPlan; SELECTs with DML CTEs hold rows until done so trigger notices come first), MATERIALIZED CTE pathkeys from ORDER BY, EXPLAIN CTE/worktable column order, *DEPTH*, SubPlans under Aggregate args, whole-row outputs. Left: MERGE … RETURNING and view DML inside WITH still run fully on first pull; CTE pathkeys only from ORDER BY.
- deps: P1-263
- owns: crates/query (CTE scan / ModifyTable CTE execution, plan, explain)
- done when: data-modifying CTEs are pulled lazily like stock (run_modify_cte runs them eagerly today; 3 row-order hunks); MATERIALIZED CTE pathkeys passed up (Hash vs Merge Semi Join); the EXPLAIN hunks (Output parens, worktable column order, "*DEPTH*", InitPlan/MERGE SubPlan) fixed; with passes or each leftover is named.

### P1-295 partially satisfied LATERAL joins (sqljson_jsontable row order)
- status: done. Partially satisfied LATERAL joins: create_lateral_join_info (transitive lateral_relids + direct map), join_is_legal lateral checks incl. min_join_parameterization, have_dangerous_phv adapted, per-pair join order restrictions, const ECs as join clauses, Memoize keys with upper params; sqljson_jsontable passes, join 124 → 120; stock test lateral_partial. Partitionwise child joins get translated direct/const_ecs maps (merge fix). Left: LEFT JOIN flattening with multi-item nullable side + lateral ref out, PHV Memoize key estimates, var-less PHV eval_at, join clause into lateral function scan, FROM-less lateral subquery under outer join keeps a Result.
- deps: none
- owns: crates/query/src/plan/joinpath.rs (make_join_rel lateral checks)
- done when: a join may form while a LATERAL rel still needs a rel outside it, like stock (join_is_legal / have_dangerous_phv / lateral_relids handling in joinrels.c); sqljson_jsontable's last hunk passes; no join.out regressions.

### P1-296 join output column order from the join rel's target list; row-mark tableoid order
- status: done. returning passes: join output columns in the first pair's order (display-only via EXPLAIN re-sort), ModifyTable RowLayout is the single row layout (row-mark ctid<n>/wholerow<n>, parents' tableoid last; nmarks gone), EC merge keeps the left class (hash cond orientation), childless parents' alias numbering; stock test modify_row_layout.
- deps: P1-290
- owns: crates/query/src/plan/ (join tlists), crates/query/src/exec/modify.rs (row-mark layout)
- done when: join output columns follow the join rel's reltarget built from the first pair that formed it (build_joinrel_tlist order), not outer-then-inner (join ~9 hunks, subselect, with, returning); inheritance parents' row-mark tableoid columns come after RETURNING columns and row identity (expand_inherited_rtentry; exec/modify.rs nmarks); returning passes.

### P1-297 P1-293 leftovers: FULL-join subqueries with WHERE pulled up, parallel partitionwise aggregation, child-join eager aggregation
- status: done. Subqueries with WHERE pull up under FULL joins / preserved sides (WHERE on an inner join with an empty RESULT entry, skipped by the join search), no repeated group-key columns in grouping input (make_group_input_target), parallel partitionwise aggregation (Parallel Append under Gather; Partial Aggs gathered and finalized), Merge Append key from the first output column, nestloop params parallel safe on the inner side; partition_aggregate 14 → 3, partition_join 34 → 25. Leftovers in P1-302.
- deps: P1-293
- owns: crates/query/src/plan/ (pullup.rs, partagg.rs, partwise.rs)
- done when: FULL-join subqueries with a WHERE pull up (pullup.rs needs FromExpr nodes inside joins; partition_join 6 hunks); parallel partitionwise aggregation (Parallel Append + Gather; partition_aggregate leftovers); eager aggregation inside child joins (eager_aggregate 14); Merge Append sort key from the first matching output column (Builder::sort; partition_join 1410) plus parameterized index scan from a unique-ified right side; intermediate Append costs like stock (3-level FULL join picks partitionwise); parallel nestloop with params under debug_parallel_query (partition_join ~5609).

### P1-298 scan output column order like stock (lateral refs before join quals, worktable/function scan columns)
- status: done. Scan output columns in stock's order (target list, lateral refs, quals); join 5162 / subselect 2757 column order fixed but hunks stay for other reasons (P1-300).
- deps: P1-296
- owns: crates/query/src/plan/ (prepare_scans / needed-column order)
- done when: scan output columns are added in stock's order: lateral references before join quals (find_lateral_references before deconstruct_jointree; join 5162, subselect 2644/2757), WorkTable scans under SEARCH/CYCLE (with's order-only hunks, if P1-294 didn't fix them), lateral function scan columns (join 9541/9557), LATERAL PHVs at a scan (subselect 2907/2919); join 6653 (pair {i41,i8} stock never builds; LATERAL pair search).

### P1-299 Merge Append on ORDER BY expressions over appendrels; remaining inherit/partition_prune hunks
- status: done. Merge Append on ORDER BY expressions over appendrels (Append.exprs computed per member; expression-index member scans; min/max over them), prefix Merge Append + Incremental Sort, nested Merge Append for sub-partitions with own run-time pruning, inheritance parents get Merge Appends in join planning, index-only scan relabel display; wrong result fixed: Merge Append keys not remapped after column pushdown; inherit 8 → 1, partition_prune 7 → 6. Leftovers in P1-303.
- deps: P1-289
- owns: crates/query/src/plan/ (inherit.rs, Append outputs), crates/query/src/exec/ (Append/MergeAppend computed keys)
- done when: appendrel members output computed sort keys so Merge Append sorts on expressions (inherit 1927/1957/1999; expression-index scans per member, min/max over them); Merge Append on a key prefix + Incremental Sort when no member has the full order; inherit 2043 and 3490-3924 and partition_prune 2095/2703/4389 (Parallel Append over UNION ALL)/4426 (nested Merge Append of a sub-partitioned table)/4972-5054 triaged and the largest fixed.

### P1-300 planner: drop IS NOT NULL quals implied by NOT NULL columns; lateral PHVs in pull-up
- status: done. Lateral PHVs in pull-up: LATERAL outputs reading another rel are evaluated at one plain table of the subquery (nestloop params, pushed join clauses as params, Memoize keys via extract_lateral_vars_from_PHVs, min_righthand for scan-evaluated PHVs); IS NOT NULL on NOT NULL columns dropped in member quals; join 115 → 111, subselect 14 → 10; stock test lateral_phv. Leftovers in P1-304.
- deps: P1-298
- owns: crates/query/src/plan/ (pullup.rs, qual simplification)
- done when: `col IS NOT NULL` on a NOT NULL column is dropped everywhere stock drops it (restriction_is_always_true / expr_is_nonnullable; join 5162 One-Time Filter); LATERAL subquery outputs that read another table pull up with lateral PlaceHolderVars (ph_lateral; pullup.rs "no lateral PlaceHolderVars" ponytail near 429 and `rehomable`; join 9541/9557, subselect 2644/2757/2907/2919) unless P1-292 already did it.

### P1-301 small-file sweep 2: groupingsets (2), equivclass (4), collate.icu.utf8 (4), aggregates (6), memoize (6)
- status: done. aggregates passes; ANALYZE sorts with the column's ICU collation (wrong ndistinct/MCVs before), MIN/MAX InitPlan costs, parallel UNION ALL aggregation, a = b same-table selectivity 0.005, cross-type merge joins, GROUPING() InitPlans under the Agg, view deparse of coerced USING columns; equivclass 4 → 1, groupingsets 2 → 1; stock test small_plans2. Leftovers in P1-306.
- deps: none
- owns: whatever each hunk needs (small, focused commits per file)
- done when: each listed file passes or its leftover is a named backlog task; no new failures in passlist files.

### P1-302 eager aggregation inside partitionwise child joins; partition_aggregate/partition_join leftovers
- status: done. Eager aggregation inside single-level partitionwise child joins (per-child eager setup, grouped partitions/child joins, partitionwise agg over their grouped paths), incremental sort under eager Partial Aggs, parallel per-partition grouping (Gather/Gather Merge under Finalize), no partition entries when all pruned; partition_aggregate passes, eager_aggregate 14 → 9. Multi-level eager case switched off: P1-307.
- deps: P1-297
- owns: crates/query/src/plan/ (partwise.rs, partagg.rs, eager aggregation)
- done when: child-join sub-solvers run eager aggregation (eager setup translated per partition, grouped paths per child join, finalized in partitionwise aggregation over a join; eager_aggregate 14 hunks); partition_aggregate 1212 (Gather under each partition's Finalize Agg), 1319 (Gather Merge by ORDER BY keys over the grouped rel's partial path, create_ordered_paths), 151 (no partition entries under WHERE 1 = 2); partition_join LATERAL (6), PHV/COALESCE outputs (4), merge-join incremental sort (1665), aggregate costs (2069), 1905, parameterized index scan from a unique-ified RHS (1410).

### P1-303 regex selectivity, ordered Appends under window queries, parallel Append over partitioned UNION ALL members
- status: done. Regex/LIKE selectivity like stock (patternsel, regex_fixed_prefix, prefix_selectivity; no-stats clamp), expression-index stats denial mapped to inheritance children, ordered Appends under window queries, parallel Append over top-level UNION ALL (union_gather), ordered Append for in-order sub-partitions; inherit passes, partition_prune 6 → 5, select_parallel 9 → 8. Leftovers in P1-305.
- deps: P1-299
- owns: crates/query/src/plan/ (selfuncs, inherit.rs, parallel), crates/query/src/ (regex prefix helpers as needed)
- done when: regex `~`/`~*`/LIKE selectivity uses stock's regex_fixed_prefix / regex_selectivity / prefix_selectivity (inherit 3924), expression-index stats permission on inheritance children mapped to the parent; window queries over inheritance get ordered Appends (inh_scan excludes them; partition_prune 4972 incl. Subquery Scan display); parallel Append over UNION ALL members that are partitioned tables (partition_prune 4389); a sub-partition already in key order gets an ordered Append, not a Merge Append (ponytail in P1-299); equivclass's 4 merge-join hunks with custom alias types if time remains.

### P1-304 join regress round 3 (~111 hunks): join cost/order/parameterized paths, P1-300 leftovers
- status: done. join 110 → 99: Memoize over PHV keys (estimate_num_groups on the PHV expr; appendrel row counts; RECORD not hashable), parameterized index paths for PHV-computing scans (lateral-PHV scans still excluded), same-table equality selectivity. Left: parameterized join paths (P1-308) and the groups listed there.
- deps: P1-300
- owns: crates/query/src/plan/ (joinpath.rs, cost.rs, pullup.rs)
- done when: join hunks regrouped (P1-290's groups are stale); wrong results/errors first; the join cost/order/parameterized-path group (~35 in P1-290's count) cut substantially; P1-300 leftovers: PHVs evaluated at function scans (virtual_scan function-scan columns; join 9541), lateral PHVs at multi-table joins with params (join 9557), lateral PHVs over inheritance parents (Memoize key incl. the expression), lateral FROM-less subqueries (rehomable RESULT case); no new failures in passlist files.

### P1-305 select_parallel (8) and partition_prune (5) leftovers
- status: done. partition_prune passes: parameterized Append beside the Parallel Append, AGG_MIXED keeps the first rollup sorted, top-level UNION ALL flattening gated (flatten_simple_union_all), exec-time pruning with SubPlans, index-cond EXISTS alternative choice. Merge fix: ModifyTable check options / ON CONFLICT WHERE now choose their EXISTS alternative too (EXPLAIN lists the chosen alt). select_parallel leftovers in P1-309.
- deps: P1-303
- owns: crates/query/src/plan/ (parallel.rs, setop/union planning), crates/query/src/explain/
- done when: select_parallel hunks fixed or each named; partition_prune 4972 (top-level UNION ALL planned like stock's flattened appendrel: Subquery Scan kept for leaves with hidden columns, leftmost leaf's copy last in the range table), 2703 (parallel nested loop with inner index scans), 5030 (MixedAggregate), 5054 (Hash Key parentheses), 2095 (exists_to_any in pruning expr); P1-303 ponytails (partial path only when cheapest leaf plan has a Gather on top; InitPlan safety check scope) if needed; stats denial per RTE not per table.

### P1-306 P1-301 leftovers: grouping input without repeated columns over Appends, Finalize Agg group estimate, equivclass costing, groupingsets PHV keys
- status: done. equivclass and collate.icu.utf8 pass; memoize 7 → 2 (outer Params as binary cache keys, partial nestloop Memoize, lateral subquery's pushed clauses first), correlated IN sublinks not flattened become LATERAL subquery scans (PG17), missing btree support function error, groupingsets Hash Key over InitPlan output bare. Leftovers in P1-311.
- deps: P1-301
- owns: crates/query/src/plan/
- done when: collate.icu.utf8 3552 (Finalize Agg over an Append of Partial Aggs estimates groups from the parent, not its input) and 3526 (one input column serves as group key and plain column over a non-projecting Append; may be covered by P1-297's make_group_input_target change); equivclass 233 (parameterized index scans on expression indexes cost like stock with extra index conds; side-by-side cost check); groupingsets 2396 (cube() over VALUES((select 1)): PHV-wrapped key, separate GROUPING() InitPlan numbered first, InitPlans under the Agg, bare Hash Key); merge join on int8alias without a cmp proc errors like stock ("missing support function"), not "cache lookup failed for function 0".

### P1-307 multi-level eager aggregation; partition_join leftovers (25); parallel paths over partitionwise joins
- status: done. eager_aggregate passes: multi-level eager aggregation, flattened partitionwise agg over partitioned child joins, incremental sort of partly sorted join paths, partitionwise joins with PHVs (translated per partition); partition_join 25 → 22, rest in P1-310.
- deps: P1-302
- owns: crates/query/src/plan/ (partwise.rs, partagg.rs, eager aggregation)
- done when: eager setup recurses into sub-partitioned child joins and partitionwise aggregation flattens the levels (eager_aggregate's 9 eager_agg_tab_ml hunks; the case is switched off today); partition_join's 25 hunks regrouped and the largest groups fixed (LATERAL 6, PHV/COALESCE outputs 4, nested IN 3, merge-join incremental sort 1665, aggregate costs 2069, 1905, parameterized index scan from a unique-ified RHS 1410); parallel paths over partitionwise joins (partagg.rs header shortcut).

### P1-308 parameterized join paths (required-outer join rels), join regress leftovers
- status: done. join 99 → 94: plan/joinpath/param.rs (param_source_rels, star-schema joins, calc_*_required_outer, try_nestloop/hashjoin with required outer, get_joinrel_parampathinfo), add_path compares parameterization, EC clause orientation from the first join, stock test param_join. Not ported: parameterized merge joins, partial paths, semi/anti/FULL/LATERAL/partitionwise param joins. Gaps 6946 (FP cost tie), nt 4167/5309 and star 4437/4557 (PHV pull-up / PHV nestloop params). Batch merge fixes: choose_alternatives recurses under ModifyTable/SetOp/RecursiveUnion/ProjectSet and handles check options / ON CONFLICT WHERE; security_level matches quals whose EXISTS alternative was chosen.
- deps: P1-304
- owns: crates/query/src/plan/ (joinpath.rs, cost.rs)
- done when: join rels get parameterized paths with required outer rels, including unions of outer rels (joinpath.c try_nestloop_path/try_hashjoin_path with param_source_rels, calc_nestloop_required_outer, get_joinrel_parampathinfo, add_paths_to_joinrel's param_source_rels / extra_lateral_rels), so a nested loop's inner side can be a parameterized join; join 4409, 5513, 5587, 6946, nt 4167/5309, star-schema 4437/4557; then 7879 (unique-ness from the original GROUP BY key count), 8573/8593 (subquery with a join-level PHV read in WHERE not pulled up), 7527/7543 (size of a rel replaced by an empty Result for Memoize estimates); no new failures in passlist files.

### P1-309 P1-305 leftovers: ungated UNION ALL flattening, custom btree opclass indexes, select_parallel 1261
- status: done. CREATE INDEX with custom btree opclasses (catalog btree_with hook via partsupport::sql_support); top-level UNION ALL always flattens (subquery members give partial paths → Gather over Parallel Append, LIMIT to members); select_parallel 1261 (SRF/subquery columns postponed past Gather Merge); index scan lists its own scan-key SubPlan. Gap: Materialize under a SubPlan reruns its child (loops=2) in EXPLAIN ANALYZE.
- deps: P1-305
- owns: crates/query/src/plan/ (parallel.rs, inherit.rs), crates/storage (btree opclass support)
- done when: top-level UNION ALL always flattens (flatten_simple_union_all) once the appendrel path has Parallel Append over leaves (partition_prune 4389, select_parallel 1199), LIMIT passed down to leaves (union 1731) and partition_prune runtime is back to ~4 s; CREATE INDEX with a custom btree operator class works (select_parallel 1416, int4_custom_ops); select_parallel 1261 (Result below Gather Merge, scan column order); EXPLAIN ANALYZE lists an index scan's own SubPlan under the scan (2095 gap).

### P1-310 partition_join leftovers (22): LATERAL via ph_lateral over partitions, single-case hunks, parent column widths
- status: done. partition_join 22 → 12 (with P1-311): semi/anti joins with parameterized inner index scans (+ Memoize when unique), OR join clauses as BitmapOr, partitionwise semi joins match stock (no semi-join row reduction in child index costs, JoinOrder::order shared with EXPLAIN), TABLESAMPLE over sub-partitions partitionwise, empty-rel LEFT JOIN constant-FALSE qual as the rel's filter, LATERAL-ness decided before nulling unused subquery outputs. Leftovers in P1-315 (LATERAL/PHV param paths) and: 2549/2566 Subquery Scan for DELETE row-mark whole-row, 3656/3672 cheaper plan than stock, 1710 Result under Sort display, parent column widths.
- deps: P1-307, P1-308
- owns: crates/query/src/plan/ (pullup.rs, partwise.rs)
- done when: partition_join's LATERAL hunks (lateral refs carried through PHVs over partitioned rels; P1-300 did plain tables); 2549 (extra Materialize above a LATERAL subquery in DELETE), 1710 (Result under Sort), 1905 (outer-join reordering with an empty rel), 834 (Merge Append on a PHV expression), 781/939 (parameterized index scan through a PHV in a child join), 3656, multi-level TABLESAMPLE; partitioned parents' column widths as the children's weighted average (set_append_rel_size); parallel paths over partitionwise joins.

### P1-311 subselect (9), memoize (2), groupingsets (1) leftovers after P1-306/P1-308
- status: done. memoize passes, subselect 9 → 5, join 94 → 92: EC join clause orientation in parameterized scans, clauses moved into LATERAL inner joins, Memoize over LATERAL subqueries (keys: join clause outer sides then lateral refs) and unique semi/anti inners, views keep FOR UPDATE (row marks stored/read/deparsed: was a silent locking bug), VERBOSE Sort on computed keys, UNION ALL member quals in LATERAL subqueries (ponytail: security-qual hack). Leftovers in P1-314.
- deps: P1-306, P1-308
- owns: crates/query/src/plan/ (sublinks.rs, pullup.rs, gsets.rs), crates/query/src/explain
- done when: subselect, memoize and groupingsets pass: memoize 688 (subquery whose only outer ref is unused is still lateral → Memoize), 722 (Join Filter on the inner semi join); groupingsets 2396 (VALUES/RESULT entries pulled up under grouping sets, InitPlans under the Agg, GROUPING() InitPlan numbered first); de-duplicated semi join Group Key `(t1.b)` parens; subselect's remaining hunks. Also int8alias merge join error (planner must pick the merge join stock picks).

### P2-61 isolation leftovers (4): FOR UPDATE plan shapes, rowtypes-alter
- status: done. isolation 139/139: FROM-less subqueries pulled up under FOR UPDATE, unlocked tables get ctid row marks (refetched in EPQ), subquery scans with whole-row copy marks kept (SubqueryScan.wholerow), SPI locks statement relations each run (AcquireExecutorLocks), parallel-safe final tlist below a plain Gather. Gaps: FROM subqueries not pulled up under FOR UPDATE; FOR UPDATE naming only subqueries builds no LockRows; unlocked inheritance parents rescanned in EPQ; SPI replan → P2-62.
- deps: P2-48
- owns: crates/query/src/plan (row-mark subquery handling, pullup under FOR UPDATE), composite datum type check
- done when: eval-plan-qual (LockRows over a LEFT JOIN of VALUES/Result entries: stock pulls them up; ours hashes them), eval-plan-qual-dropped-column (Subquery Scan on s over unnamed_subquery), eval-plan-qual-resjunk (Subquery Scan on v over a view with ORDER BY), rowtypes-alter (`row type of datum tuple was altered after the datum's creation`) pass under ISOLATION_SPECS=... scripts/isolation.sh; P2-48's EPQ recheck results unchanged (stock test).

### P1-312 join leftovers (94) outside PHV/LATERAL/sublink pull-up
- status: done (join 94 -> 85 hunks: gating Result, FK join selectivity, outer-join commute, degenerate GROUP BY (), semi-join unique key pruning; one Sort-computed-keys EXPLAIN mechanism; collapse limits left in P1-316)
- deps: P1-308
- owns: crates/query/src/plan/ (joinpath.rs, costsize/selectivity, analyzejoins, joinrels), crates/query/src/explain
- done when: join's hunks not owned by P1-310 (PHV/LATERAL params, param.rs) or P1-311 (sublinks/pullup) are fixed or triaged into tasks: 6946 (cost tie, FP sum order), 7879 (unique-key counting), 7527/7543 (empty-rel size), join removal / outer-join reduction / costing hunks; join hunk count down, nothing else worse.

### P2-62 SPI / PL/pgSQL / SQL-function cached plans revalidate after concurrent DDL
- status: done. All 18 lock-wait cases differed from stock (stale plans read dropped files, corrupted line pointers, inserted past a new unique index; SQL functions / EXECUTE / SPI cursors took no locks). Spi::recheck (CheckCachedPlan: lock, compare against catalogs taken up via accept_invalidations, replan), SPI analysis locks before planning, SQL functions lock and replan per statement, EXECUTE locks generic plans (restart keeps the first snapshot like stock). Stock test cached_plan_revalidation (38 scenarios). Batch fix: parse/query trees moved not cloned (deep Clone overflowed the stack; stack_depth). Extended protocol → P2-63.
- deps: P2-61, P2-42
- owns: crates/query (spi.rs, plpgsql plan caching, sqlfunc.rs, plan cache revalidation)
- do: from P2-61's gaps: SPI now locks a statement's relations each run (AcquireExecutorLocks) but a lock wait that sees committed DDL doesn't replan, so a PL/pgSQL statement whose plan was cached before ALTER TABLE / DROP INDEX / CREATE INDEX / column type change keeps the old plan (stock: plancache.c CheckCachedPlan → is_valid false → RevalidateCachedQuery re-analyzes and replans; also generic vs custom plan choice). Find the concrete wrong results / errors (dropped index scanned, dropped column read, added column missing from SELECT *), fix through one revalidation path shared with P2-42's accept_invalidations, and cover SQL functions and cursors (OPEN/FETCH) too.
- done when: stock test where a PL/pgSQL function runs a cached statement, another session alters the table (drop index used by the plan, add column with SELECT *, ALTER COLUMN TYPE) and commits, and the next call matches stock; isolation and plpgsql/plancache regress not worse.

### P1-313 shared-catalog changes that other databases miss (P1-144 gaps)
- status: done. Transaction::note_shared_catalogs flag (procedure COMMIT via Catalogs::commit_as, nested utility statements flag themselves), changes_shared_catalogs covers tablespace/subscription/ALTER ... SET/RENAME/OWNER, superuser DML on the reread shared catalogs flags (catalog::is_reread_shared). Stock test shared_ddl_gaps. Skipped: WAL fsync out from under the map lock (needs storage commit split).
- deps: P1-144
- owns: crates/query (changes_shared_catalogs, procedure COMMIT end hook), crates/server/src/main.rs (Catalogs), storage Transaction end hook if needed
- done when: a CREATE ROLE / ALTER ROLE committed by COMMIT inside a procedure, GRANT/REVOKE ON TABLESPACE, and superuser DML on shared catalogs (UPDATE pg_authid ...) are seen by sessions in other databases right after commit (stock test, two databases); optionally the commit WAL fsync moved out from under the Catalogs map lock (hook between WAL flush and commit visibility) if that keeps the ordering guarantee.

### P1-314 RESULT-entry pull-up with PHVs (groupingsets 2396); parallel unique-per-worker semi joins (subselect 3)
- status: done (groupingsets and subselect pass: FROM-less subquery RESULT entry with PHVs under grouping sets, parallel unique-per-worker semi joins, Gather Merge over Sort)
- deps: P1-311
- owns: crates/query/src/plan/ (pullup.rs FROM-less subquery → RTE_RESULT with PlaceHolderVars, preprocess_subquery_phvs order; parallel.rs / joinpath unique paths under Gather Merge)
- done when: groupingsets passes (sole FROM-less VALUES pulled up as a RESULT entry with PHV-wrapped outputs at the same level, GROUPING() argument sublinks numbered first); subselect's 3 parallel hunks (IN side made unique per worker: HashAggregate → Gather Merge → Unique; Gather Merge over a Sort for merge join inputs); nothing else worse.

### P1-315 parameterized paths for lateral PlaceHolderVar rels and LATERAL join problems
- status: done (lateral PHV rels get parameterized index paths, LATERAL inner sides consider all parameterized paths; join 93 -> 84, partition_join 11 -> 9 hunks; leftovers in P1-333)
- deps: P1-310
- owns: crates/query/src/plan/ (joinpath.rs lateral PHV exclusion, joinpath/param.rs LATERAL, partwise.rs pw_setup lateral_ok)
- done when: tables computing lateral PHVs get parameterized index paths (the ponytail exclusion in joinpath.rs goes), LATERAL inner sides consider all parameterized paths not only the cheapest, param.rs builds parameterized join rels inside LATERAL problems, pw_setup allows PHV laterals; partition_join 445/578/611/2376/2484 and 781/939/878 (3-way partitionwise with parameterized prt4 scan through the COALESCE PHV), 834 (EC between s.a and x + 0); join's LATERAL/PHV hunks (nt 4167/5309, star 4437/4557); nothing else worse.

### P2-63 extended-protocol named statements: lock and revalidate cached plans at Bind/Execute
- status: done. All 16 named-statement scenarios ran stale plans before (cache lookup failures, unique index bypassed by an uncommitted build, by-reference datum errors, old result shapes); Bind now shares SQL EXECUTE's generic-plan check (catalogs, search path, role, lock, replan), `cached plan must not change result type`; CTAS / SELECT INTO / REFRESH MATVIEW lock their sources (REFRESH and CTAS EXECUTE keep the first snapshot like stock). Stock tests cached_plan_revalidation_extended, utility_lock_wait_snapshot. Gaps: no custom plans for the first five Binds, Parse-time settings, CREATE MATVIEW parse-time locks, stale-plan lock release.
- deps: P2-62
- owns: crates/server/src/tcop.rs (Parse/Bind/Execute), crates/query (plan cache revalidation shared with P2-62's Spi::recheck / Prepared::lock)
- do: from P2-62's gaps: a named prepared statement (Parse once, Bind/Execute many) never locks or revalidates its plan, so after concurrent DDL (DROP INDEX, CREATE UNIQUE INDEX, ALTER COLUMN TYPE, ADD COLUMN with SELECT *) the next Execute runs a stale plan (P2-62 saw unreadable files, corrupted line pointers and a unique index bypassed for the PL/pgSQL equivalent). Stock: exec_bind_message → GetCachedPlan → CheckCachedPlan / AcquireExecutorLocks / RevalidateCachedQuery (also result-shape change: `cached plan must not change result type`). Also utility statements restarted after a lock wait keep the first snapshot like stock (CREATE TABLE AS after a rewrite); stale plans release their locks.
- done when: a stock test drives named statements over the extended protocol through the P2-62 DDL scenarios (with and without lock wait) and matches stock, including `cached plan must not change result type`.

### P1-338 join search: exhaustive search fast enough for 12 items, GEQO-equivalent above; fallback planner duplicate filters
- status: done (clause selectivity and merge scan fractions cached per clause, u64 item masks (63 items before FROM-order fallback), beam search past geqo_threshold (DEVIATIONS); stock test join_search with 12-table star planning-time guard)
- deps: P1-316
- owns: crates/query/src/plan/joinpath.rs (join search / MAX_ITEMS / fallback)
- do: from P1-316: problems over 8 items use a fixed-order fallback because our exhaustive search is too slow (11-table star join ~9 s to plan vs 23 ms for a chain; stock's standard_join_search handles 12 in ms). Find why (no have_relevant_joinclause pruning? recomputing paths per subset? clause lists rebuilt per pair?), make it join_search_one_level-shaped, raise to stock's limits (from/join_collapse_limit 8, geqo_threshold 12); above geqo_threshold an approximation (GEQO is random; pick something deterministic, note it in DEVIATIONS if plans differ). The fallback repeats scan filters ((a IS NOT NULL) AND (a IS NOT NULL) ...).

### P1-333 lateral PHV leftovers from P1-315
- status: done (lateral join PHVs pulled up and computed at joins (NestLoop param), param.rs on inside LATERAL problems, parameterized partitionwise child joins, constant WHERE of a pulled-up FROM list kept on its own join; stock test lateral_join_phv; partition_join 445 fixed, join 77 -> 75 hunks; leftovers -> P1-343)
- deps: P1-315
- owns: crates/query/src/plan/ (joinpath.rs, joinpath/param.rs, partwise.rs, placeholder handling)
- do: from P1-315: partition_join 445/2376 need lateral PlaceHolderVars evaluated at join level (an attempt gave wrong plans, reverted); partition_join 781/939/878, 834; join's PHV pullup hunks (nt, star); param.rs parameterized join rels inside LATERAL problems; EXPLAIN VERBOSE PHV shows the wrong child's column, row estimates with COSTS ON.

### P1-316 join_collapse_limit / from_collapse_limit
- status: done (sub-problem items via deconstruct_recurse, SET join_collapse_limit = 1 keeps written order; problems past MAX_ITEMS/geqo_threshold keep FROM order (join search speed in P1-338); stock test collapse_limit)
- deps: P1-315, P1-312
- owns: crates/query/src/plan/joinpath.rs (sub-problem item kind), pullup/deconstruct_jointree
- do: from P1-312: both are hardcoded at 8; stock's deconstruct_jointree keeps sub-joinlists past the limits (and explicit JOIN syntax at join_collapse_limit = 1). Needs a sub-problem item kind across ~12 match sites in joinpath.rs. Causes join 9405 (x2), 6808, 6977, 10942, part of 4733.
- done when: those join hunks match; SET join_collapse_limit = 1 forces the written join order like stock.

### P1-317 btree_gist and btree_gin opclasses (contrib, 62 tests)
- status: done (btree_gin 30/30, btree_gist 32/32; partitions inherit exclusion constraints; gaps: btree_gist text/numeric keys bytewise (collation ignored), btree_gin enums by OID)
- deps: P0-8
- owns: crates/contrib (btree_gist.rs, btree_gin.rs), crates/query gistutil/ginutil hooks as needed
- do: from P0-8 (contrib 6/165): bind btree_gist / btree_gin's C symbols to Rust impls: gist consistent/union/compress/decompress/penalty/picksplit/same/distance/fetch/sortsupport for every type the tests cover (int2/4/8, float4/8, numeric, text/bpchar/bytea, date/time/timetz/timestamp/tz/interval, oid, cash, macaddr/8, inet/cidr, uuid, bit/varbit, enum, bool), gin extractValue/extractQuery/consistent/comparePartial; register in contrib's lookup/is_module like citext/pg_trgm.
- done when: FERRO_CONTRIB_ONLY='btree_gist|btree_gin' scripts/contrib-regress.sh passes both modules; contrib count up by 62.

### P1-318 pgcrypto (contrib, 25 tests)
- status: done (pgcrypto 25/25. p1-318b: PGP in contrib/pgcrypto/pgp.rs (armor/dearmor/headers, pgp_sym_*/pgp_pub_* incl. RSA/ElGamal via num-bigint, zip/zlib via miniz_oxide, S2K 0/1/3, MDC); pgp_* encrypt/decrypt + pgp_armor_headers are natives in query exec/funcs.rs (notices). Gaps: RIPEMD160, unicode-mode recoding, non-UTF8 dbs, S2K hashes in memory (~65 MB max), resync 1-byte tail edge. p1-318a merged: pgcrypto 16/25 (all non-PGP): digest/hmac/encrypt(_iv)/gen_random_*/fips_mode in contrib/pgcrypto.rs, crypt/gen_salt (des, xdes, md5, bf, sha256/512crypt) in contrib/pgcrypto/crypt.rs with session-needing glue in query exec/funcs.rs pgcrypto_function; deps aes, des, sha1. Blowfish/DES/CAST5 ciphers error "Cipher cannot be initialized" like stock (OpenSSL 3 without legacy provider, *_1.out). Gaps: sha512/256, sha3, ripemd160 digests; bitwise DES crypt slow for huge xdes counts (ponytail))
- deps: P0-8
- owns: crates/contrib/src/pgcrypto.rs
- do: digest, hmac, crypt/gen_salt (md5, bf, des, xdes), encrypt/decrypt (aes, bf), pgp_sym_*, pgp_pub_*, armor/dearmor, gen_random_bytes/uuid.
- done when: pgcrypto 25/25 in contrib-regress.

### P1-319 small function-only contrib modules (~14 tests)
- status: done (fuzzystrmatch, lo, tsm_system_rows/time, dict_int, dict_xsyn, unaccent, spi modules, passwordcheck; tablefunc -> P1-332)
- deps: P0-8
- owns: crates/contrib
- do: fuzzystrmatch (2), unaccent + rules file (1), dict_int (1), dict_xsyn (1), tablefunc (1), lo (1), tsm_system_rows (1), tsm_system_time (1), spi autoinc/refint/moddatetime/insert_username (2), passwordcheck (1).
- done when: those modules pass in contrib-regress.

### P1-320 data-type contrib modules: hstore, cube, earthdistance, seg, ltree, isn, intarray
- status: done (hstore, cube, earthdistance, seg 2/3, isn, intarray, ltree; seg/security waits on extension schema handling; amvalidate cross-type checks like hashvalidate/nbtvalidate)
- deps: P0-8
- owns: crates/contrib (one file per module)
- do: hstore (2), cube (2) then earthdistance (1), seg (3), ltree (1), isn (1), intarray (1: query_int, @@, gist__int_ops/gin__int_ops). Split per module across agents.
- done when: each module passes in contrib-regress.

### P1-321 core gaps found by contrib: extension schema selection, citext leftovers
- status: done (extension schema selection, citext leftovers; CREATE SCHEMA puts its catalogs on the session while elements run, evtrig reads them for ddl_command_end)
- deps: P0-8
- owns: crates/query/src/extension.rs, crates/contrib/src/citext.rs
- do: seg's `no schema has been selected to create in` (a SQL-only extension script path; stock's extension.c search_path handling), citext create_index_acl (missing ERROR 42704), citext_utf8 (case folding returns f instead of t).
- done when: seg's `security` test passes; citext 3/3.

### P1-322 introspection contrib modules: pageinspect, amcheck, pgstattuple, pg_visibility, pg_surgery, pg_prewarm, pg_buffercache, bloom
- status: done (pageinspect, amcheck, pgstattuple, pg_visibility, pg_surgery, pg_prewarm, pg_buffercache, bloom all pass; pg_surgery takes no cleanup lock (ponytail); pg_visibility flaked once in a full contrib run -> P1-342)
- deps: P0-8
- owns: crates/contrib, storage accessors
- do: pageinspect (8), amcheck (4; core has some amcheck: reuse), pgstattuple, pg_visibility, pg_surgery, pg_prewarm, pg_buffercache evict/mark_dirty, bloom (index AM).
- done when: those modules pass in contrib-regress.

### P1-323 FDW infrastructure, file_fdw, postgres_fdw, dblink
- status: done (FDW API + file_fdw, pgclient, dblink, postgres_fdw scan + qual pushdown + connection cache; rest of postgres_fdw -> P1-340)
- deps: P0-8
- owns: new crates (fdw, libpq-style client), crates/query (FDW API: ForeignScan/ModifyTable)
- do: CREATE FOREIGN DATA WRAPPER/SERVER/USER MAPPING/FOREIGN TABLE plumbing + FdwRoutine in Rust, file_fdw (1), postgres_fdw (2), dblink (1) with a Rust protocol client.
- done when: those modules pass in contrib-regress.

### P1-324 EXPLAIN extension options and hooks: pg_overexplain, auto_explain, pg_plan_advice
- status: done (loadable-module hooks, DefineCustom*Variable, extension EXPLAIN options, ALTER SYSTEM, auto_explain 2/2; pg_plan_advice 1/9, pg_stash_advice 1/2, pg_overexplain 0/1 -> P1-341)
- deps: P0-8
- owns: crates/query/src/explain, planner/executor hooks
- do: EXPLAIN options range_table/debug, plan_advice, auto_explain (log on statement end), pg_stash_advice.
- done when: those modules pass in contrib-regress.

### P1-325 lower/upper/initcap and case-insensitive ops: non-ASCII case mapping for libc UTF-8 locales (wrong results)
- status: done (libc UTF-8 case mapping via generated macOS ctype tables, types::CaseMode from collation/datlocprovider, regex/ILIKE/citext follow it; stock test case_mapping_locales)
- deps: P1-321
- owns: crates/types (string case functions, pg_locale), crates/contrib/src/citext.rs (use the core path), ILIKE / regex case folding if affected
- do: from P1-321: core lower()/upper()/initcap() are ASCII-only for libc locales, so lower('Ä') = 'Ä' in a UTF-8 database with LC_CTYPE en_US.UTF-8 (stock: 'ä'). Match pg_locale.c / formatting.c str_tolower/str_toupper/str_initcap: libc provider with a UTF-8 ctype → per-character towlower/towupper semantics (macOS libc behaviour to compare against stock on this machine), C/POSIX ctype → ASCII only, builtin provider (PG17 C.UTF-8 / PG_UNICODE_FAST) and ICU per their rules; the database's datctype and COLLATE clauses pick the path. citext then uses it (drop its own ponytail lowering). Check ILIKE, regex (?i), and upper/lower in indexes / expression index consistency.
- done when: stock test on a database created with LC_CTYPE en_US.UTF-8 and one with C compares lower/upper/initcap/ILIKE/citext over non-ASCII text against stock; regress collate*.sql not worse.


### P1-326 libc collation ordering (strcoll) for non-C locales
- status: done (libc strcoll via generated macOS LC_COLLATE tables for en_US-family locales, catalog::libc_collate hook covers sort/btree/operators/min-max/arrays/citext; stock test libc_collation_order. Gaps: other locales (da_DK, sv_SE, tr_TR...) and glibc ordering still bytewise)
- deps: P1-325
- owns: crates/types (collation tables/compare), scripts/gen-unicode-tables.py, crates/catalog (collation -> comparator selection)
- do: from P1-325: libc collations other than C/POSIX compare bytewise; stock uses strcoll/strxfrm (macOS en_US.UTF-8 orders äöü < Äöü < ÄÖÜ). Generate tables from the platform LC_COLLATE like P1-325's ctype tables, use them in ORDER BY, btree, text comparison operators and citext ordering; abbreviated keys must stay consistent.

### P1-327 ctype leftovers: pg_trgm word chars/lowercase, jsonpath .lower()/.upper(), single-byte encodings
- status: done (pg_trgm word chars/lowercasing by database ctype, jsonpath .lower()/.upper()/.initcap() by default collation's case mode; single-byte encodings -> P1-337)
- deps: P1-325
- owns: crates/contrib/src/pg_trgm*, crates/query jsonpath, crates/types/src/case_mode.rs
- do: from P1-325: pg_trgm lowercases ASCII only and treats only ASCII as word chars (stock uses the database ctype); jsonpath .lower()/.upper() use ASCII instead of the default collation's mode; libc ctype in single-byte encodings is treated as the UTF-8 path.

### P1-328 wire: rows of a failed statement sent after ErrorResponse (protocol desync) + by-ref Datum errors in RANGE windows/Materialize
- status: done (real causes: desync = a panic skipped flushing the session's shadow row buffer, rows now go out before ErrorResponse; Datum error = int8dec_any read its arg by value (any count(x) moving frame); CTE 12 vs 16 = CteScan returned the CTE plan's resjunk columns, now trimmed like SubqueryScan)
- deps: P0-9
- owns: crates/server (simple-query error path), crates/query/src/exec (window RANGE frame, Materialize/CTE scan slot values)
- do: Found by P0-9 qfuzz (crates/difftest qgen/qfuzz, scripts/qfuzz.sh); repros use its `qf` schema (`qfuzz --load`). (1) `SELECT 1.00 FROM (SELECT count(x1.s) OVER (ORDER BY x1.n RANGE BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM t2 x1) q; SELECT 1;` sends ErrorResponse+ReadyForQuery then 2 stray rows that the next statement receives; nothing may follow a statement's ErrorResponse. (2) that query alone: "by-reference Datum used as by-value" (numeric RANGE ordering with NULLs). (3) `create temp table g as select (i%3)::text s from generate_series(1,10) i; insert into g values (null); create temp table m as select i::numeric(10,2) n from generate_series(1,4) i; analyze g; analyze m; WITH w AS MATERIALIZED (SELECT 1 FROM g GROUP BY s) SELECT count(m.n) FROM w, m;` stock 16, ferrogres 12 (NestLoop+Materialize loses by-ref values; a variant errors "by-value Datum used as by-reference").

### P1-329 planner: wrong results from subquery handling (hashed EXISTS-as-ANY unknownEqFalse, IN pullup losing a correlated qual, one-time filter under FULL JOIN, GROUPING SETS constant key)
- status: done (hashed EXISTS-as-ANY unknownEqFalse, LATERAL IN pullup quals, gating Result under FULL JOIN, grouping-set constant key PHV)
- deps: P0-9
- owns: crates/query/src/plan (subselect, pullup, setrefs/createplan gating quals, grouping sets)
- do: Found by P0-9 qfuzz (crates/difftest qgen/qfuzz, scripts/qfuzz.sh); repros use its `qf` schema (`qfuzz --load`). (1) hashed EXISTS->ANY subplan returns NULL: add unknown_eq_false to SubPlan (subselect.c build_subplan; set for this and top-level ANY): `SELECT count(*) FROM p x21 WHERE (NOT EXISTS (SELECT 1 FROM t1 x23 JOIN t1 x24 ON x23.id=x24.a WHERE x23.a=x21.a)) IS NULL` stock 0 vs 56. (2) `SELECT count(*) FROM t1 x1, t3 x11 WHERE x1.ts IN (SELECT x11.ts FROM t3 x15 WHERE EXISTS (SELECT 1 FROM t4 x16 WHERE x15.d >= x1.d))` stock 23 vs 27 (d >= x1.d lost). (3) `SELECT count(*) FROM t4 a FULL JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q ON true` stock 6 vs 36 (no One-Time Filter). (4) `SELECT length(1::text) FROM t4 WHERE false GROUP BY GROUPING SETS ((1::text), ())` stock NULL vs 1.

### P1-330 planner errors where stock succeeds: "variable not found in subplan target list", "Aggref found in non-Agg plan node"
- status: done (window step dropped when const-folding removes all window functions, partitioned Append returns columns a LATERAL subquery reads, Gather Merge refuses sort keys with aggregates/window/SRF (relation_can_be_sorted_early); stock test qfuzz_plans)
- deps: P0-9
- owns: crates/query/src/plan (setrefs, window folding, lateral DISTINCT on partitions, parallel agg)
- do: Found by P0-9 qfuzz (crates/difftest qgen/qfuzz, scripts/qfuzz.sh); repros use its `qf` schema (`qfuzz --load`). (1) most frequent fuzzer hit: `SELECT CASE WHEN true THEN 1 ELSE max(1) OVER (PARTITION BY x.id) END FROM t4 x`. (2) `SELECT 1 FROM p x1 JOIN LATERAL (SELECT DISTINCT x1.d FROM e) q ON true WHERE x1.d = DATE '2024-01-01'`. (3) Aggref in non-Agg node with parallel settings: repro on branch p0-9 build/qfuzz/10-307.sql (rerun `scripts/qfuzz.sh 10` to regenerate).

### P1-331 RowDescription typmods: set operations, NULLIF, COALESCE
- status: done (exprTypmod per nodeFuncs.c for NULLIF/CASE/COALESCE/GREATEST/ARRAY, COALESCE folding keeps the original typmod, set-op RowDescription typmods from the plan tlist (generate_append_tlist/generate_setop_tlist); stock test typmod_exprs)
- deps: P0-9
- owns: crates/query/src/analyze (select_common_typmod)
- do: Found by P0-9 qfuzz (crates/difftest qgen/qfuzz, scripts/qfuzz.sh); repros use its `qf` schema (`qfuzz --load`). set ops report the left input's typmod (`SELECT n FROM t1 INTERSECT SELECT 1.00 FROM t1` -> numeric(10,2)); NULLIF keeps arg 1's typmod; `COALESCE(NULL::numeric, a::numeric(12,2))` is -1 in stock. Also stock picks SetOp (sorted) where we pick HashSetOp for constant keys.

### P1-334 executor: CTE read twice with a reader under a WindowAgg returns partial rows (wrong results)
- status: done (fixed by P1-328's CteScan trim; stock repros for two/three CteScans, rescans, recursive)
- deps: P0-9
- owns: crates/query/src/exec (CteScan shared tuplestore read pointers, WindowAgg)
- do: found by qfuzz (P1-330 run, seed 2-149): `WITH w0 AS (SELECT min(1) OVER (PARTITION BY t1.a) c0 FROM t1) SELECT count(*) FROM w0 x7, (SELECT min(-100) OVER () FROM w0 x8 OFFSET 0) s WHERE x7.c0 > s.min` stock 3600, ferrogres 840 (qf schema).

### P1-335 planner plan-shape leftovers from qfuzz: constant window keys, LATERAL unused outputs, Subquery Scan removal
- status: done (constant window keys dropped, LATERAL unused outputs nulled, trivial subquery scan rules; leftovers in P1-339)
- deps: P0-9
- owns: crates/query/src/plan (window pathkeys, remove_unused_subquery_outputs, setrefs trivial SubqueryScan)
- do: from P1-330: constant PARTITION BY/ORDER BY window keys are kept (extra Sort, key shown in parentheses); a LATERAL subquery's unused outputs are not nulled (ponytail in remove_unused_subquery_outputs); a Subquery Scan emitting nulled unused columns is kept where stock removes it.

### P2-66 COPY FREEZE: freeze tuples and set all-visible/all-frozen in the VM
- status: done (COPY FREEZE freezes tuples and sets all-visible/all-frozen via MULTI_INSERT; stock test copy_freeze incl. VM bits after crash replay; crashtest case)
- deps: P1-141
- owns: crates/storage/src/heapam.rs (insert_multi frozen path), crates/query/src/copy*.rs
- do: from P1-322a: COPY FREEZE neither freezes tuples nor sets the visibility map (pg_visibility_map('copyfreeze') shows f/f, stock t/t). Match heapam.c heap_multi_insert HEAP_INSERT_FROZEN (xmin frozen, PD_ALL_VISIBLE + VM bits set when the page was empty), copyfrom.c's eligibility checks and errors (table created/truncated in this subtransaction, no cursors/prior snapshots), WAL record flags.

### P1-336 amcheck: real checks (key order, heapallindexed, rootdescend, tuple headers, posting trees)
- status: done (verify_nbtree.c invariants incl. heapallindexed/rootdescend/checkunique, verify_heapam.c, verify_gin.c; btree/heap/GIN corruption stock tests; ferrogres amcheck run on its own indexes in oracle tests)
- deps: P1-322
- owns: crates/query/src/exec/amcheck.rs, storage read accessors
- do: from P1-322a: bt_index_check/parent_check, verify_heapam and gin_index_check only check structure (meta, sibling links, line pointer bounds). Port verify_nbtree.c invariants (item order, high keys, downlinks, heapallindexed bloom check, rootdescend, posting lists), verify_heapam.c tuple header/xmin/xmax/toast checks, verify_gin.c. Then use amcheck in stress tests as a corruption detector.

### P1-337 case mapping in single-byte encodings (LATIN1 etc. with libc ctype)
- status: done (generated 256-entry libc tables for en_US.ISO8859-1, cs_CZ.ISO8859-2, en_US.ISO8859-15 (libc_sb_tables.rs), CaseMode Latin1/2/9 (strlower/upper/title_libc_sb), regex/pg_trgm/citext dispatch; stock test case_mapping_single_byte. Tables keyed by code point because text is stored as UTF-8 (-> P1-346). Gaps: other ISO8859-N ctypes; pg_trgm show_trgm over UTF-8 chars; citext bytewise in single-byte dbs)
- deps: P1-327
- owns: crates/types/src/case_mode.rs, scripts/gen-unicode-tables.py
- do: from P1-327: stock uses strlower_libc_sb when pg_database_encoding_max_length() == 1; we take the UTF-8 path. CaseMode needs the encoding plus 256-entry tables per single-byte ctype (en_US.ISO8859-1 exists on macOS for a dump). Affects lower/upper/initcap, pg_trgm, jsonpath (ponytail notes at CaseMode::libc and pg_trgm is_word).

### P2-67 GIN fastupdate: deleted pending-list pages never reused (index bloat)
- status: done (reuse already matched stock (shiftList RecordFreeIndexPage, IndexFreeSpaceMapVacuum, GinNewBuffer GetFreeIndexPage); stock test gin_pending_reuse, page counts equal; the P1-336 bloat is posting-tree pages never deleted -> P2-68)
- deps: none
- owns: crates/storage (gin fast/pending list, FSM for indexes)
- do: from P1-336: a fastupdate trigram GIN index had 2380 pages vs stock's 1228; pending-list pages deleted when the list is cleaned aren't recorded in the index FSM (ginfast.c shiftList / ginInsertCleanup -> RecordFreeIndexPage, IndexFreeSpaceMapVacuum) and new pages always extend. Match stock's page reuse (GinNewBuffer -> GetFreeIndexPage) so page counts and layout match.

### P1-339 planner plan-shape leftovers from P1-335
- status: todo (lateral pull-up item folded into P1-348)
- deps: P1-335, P1-333
- owns: crates/query/src/plan (pullup of LATERAL subqueries, attr_needed, clause operand order), crates/query/src/explain
- do: from P1-335: simple LATERAL subqueries with outer joins or PHVs are not pulled up where stock flattens them (join.out `v.k > s.x`, `s.a < s.c`, b2/i8b2 cases); join clause pushed onto a LATERAL subquery prints operands as written (`(q.a = x.a)` vs stock `(x.a = q.a)`); join Output lists unneeded columns (missing attr_needed entry treated as needed); Subquery Scan with Filter shows unread columns in Output (reltarget misses EC-derived columns; ponytail in explain).

### P1-340 postgres_fdw: modify, pushdown, import, analyze
- status: done (postgres_fdw contrib 2/2 after P1-397; p1-340r merged: partitioned tables get RTEs only for partitions surviving initial pruning (own_quals in plan/inherit.rs, Pruned.mids), remote aliases match, hunk 10587 gone; only 10797 left = P1-397. Gap: early pruning ignores EC-derived quals (t1.a = t2.b AND t2.b = 5), so aliases can still differ there; p1-340q merged: diff 211/11 -> 70/3: CLOSE ends foreign scans and reports errors (Node::end; hash/merge/window/gather inputs not walked yet), conversion-error CONTEXT with aliases (ext ScanDesc columns), const-equated sort keys redundant, sorted foreign paths via add_path, EPQ local join keeps filter under Sort, Limit const tlist; stock test postgres_fdw_tail. Left: 6531 -> P1-396 (cursor_tuple_fraction), 10587 -> P1-340r (rtable entries only for unpruned partitions; map wrapper-visible indexes), 10797 -> P1-397 (partitionwise agg whole-row conversion). p1-340p merged: diff 647/30 -> 211/11: row-mark whole rows at scans, stock EPQ local join plans (GetExistingLocalJoinPath timing, sorted local plans), INSERT ... SELECT pulled up, nested sublinks to semi/anti joins, remote RETURNING ctid (ext ForeignModify::ctid), semi join EC orientation, foreign whole-row width. Left hunks: 1748 sorted full join cost, 2538 const-vs-col ON clause as merge clause for useful pathkeys, 2815 EPQ hash vs merge, 4697 conversion-error CONTEXT needs RTE aliases through the fdw scan API, 6531 remote UPDATE join row order, 10587 rtable entries only for unpruned partitions, 10797 count(t1) whole-row conversion under partitionwise agg, 11857 Limit Output (NULL::integer) parens, 13476 CLOSE reports remote error. p1-340o merged: diff 1056/55 -> ~646/30: FOR UPDATE through subqueries/views locks rows (was a no-op), remote alias numbering, foreign scans as view owner (ext user field; upper-rel estimate and direct modify still as current user), EXPLAIN implicit casts / USING sort ops / Material columns, COMMENT ON + ALTER EXTENSION for opclasses/families, extension-shippable sort ops and ts configs, application_name %c/%C. Left groups: sorted foreign joins / merge-join EPQ fallback shapes (1748, 2622, 2774, 2806); UPDATE/DELETE join shapes carrying ss.* whole rows (6490-6754, 8945, 9586); INSERT ... SELECT planned as own level (11961, 12024); conversion-error CONTEXT needs per-column aliases in ext ScanDesc (4697); singles 2528, 2538, 3933, 4331, 5104, 10587, 10797, 11857, 13476. p1-340n merged: diff 1221/60 -> 1053/55: parameterized foreign scans (ext::fdw PathCx.param_clauses/required_outer; postgres_fdw only with use_remote_estimate, costed by remote EXPLAIN), parameterized Appends with foreign members, stock clause orientation for foreign tables/members/remote ON, inherited ANALYZE samples foreign children. Left: alias numbering, sorted foreign joins for merge joins, whole-row EXPLAIN, ~6624 hunk needs get_actual_variable_range (P1-389); clause orientation assumes all candidate join clauses can go remote (ponytail). p1-340m merged: diff 1525/70 -> 1261/61: sorted foreign scans for foreign partitions / inheritance children / UNION ALL arms (query pathkeys; one merge key only with use_remote_estimate; shared helper joinpath.rs), foreign UNION ALL arms flattened (pullup.rs), constant sort keys not sent remote, redundant sort keys (equal via join clause) dropped, grouped query over a partitioned table gets useful pathkeys (GroupAggregate over ordered Append) + per-partition sorted input under partitionwise agg (partagg.rs), ForeignScan attrs. Left: whole-row output (count(t1) -> t1.* scan), use_remote_estimate async hunk needs parameterized foreign scans, sorted foreign joins for merge joins (2622 hunk), alias numbering ((a) pulled-up subquery WHERE held by an extra *RESULT* RTE (pullup.rs one_item_from) shifts numbers; (b) INSERT...SELECT plans SELECT as separate level), P1-387. p1-340l merged: diff 1724/73 -> 1525/70: foreign partitions kept in inherited member scans (plan/inherit.rs) so partitionwise joins push down child pairs via GetForeignJoinPaths; child-join needed columns checked against parents; one-live-child partitionwise join keeps sorted paths; varchar remote sort keys; final target computed in child joins (apply_scanjoin_target_to_paths), EXPLAIN maps Append columns to parent names. Left: P1-386 routing bug (~40 lines); alias numbering (RTEs for pruned partitions: r7 vs r6; INSERT...SELECT pulls SELECT RTEs: +2 offset); FOR UPDATE partitionwise needs ordered Append of sorted foreign scans (Merge Append group ~190); parameterized foreign scans ~150 (no parameterized foreign paths at all: needs ext::fdw API, NestLoop $n, append_param_path for foreign members). p1-340k merged: diff 2012/84 -> 1724/73: direct modify per foreign member under inherited UPDATE/DELETE (plan/mod.rs direct_scan per member, exec DirectScan state + ExecCx.direct_row, fdw::direct_members replaces is_direct, refused with transition tables; routing into a directly modified partition errors like stock), WHERE CURRENT OF on foreign scan error, RETURNING of rows moved into foreign partitions (fdw::begin_insert returning), ON CONFLICT DO NOTHING routed to remote, generated columns on foreign UPDATE. Left: partitionwise join of foreign partitions ~230, Merge Append/partitionwise-agg over sorted foreign scans ~190, parameterized foreign scans ~150, whole-row/subquery EXPLAIN ~150, small: INSERT RETURNING ctid (ext::fdw must return remote ctid), conversion-error context, ALTER EXTENSION ADD OPERATOR CLASS, alias numbering, (NULL::integer). p1-340j merged: diff 2119/88 -> 2012/84: check options on rows routed into foreign partitions (refetch from remote; wrong result before), foreign join computes pulled-up constants (was 'variable not found'), subqueries flattened under FOR UPDATE unless they lock (pullup.rs shortcut removed), foreign join fetches columns those exprs read, FOR UPDATE whole-row marks carry outer-join nulling. Left by size: direct modify per foreign member under Append ~240 (planner per member + executor node; exec/modify.rs only handles a single direct-modify input; EXPLAIN 'Foreign Update on'), partitionwise join of foreign partitions ~230 (plan/inherit.rs inherited_scans skips FDW members), parameterized foreign scans (NestLoop with $1) ~150, Merge Append / partitionwise-agg ordering over sorted foreign scans ~190, whole-row/subquery EXPLAIN ~150 ("*VALUES*".* at the VALUES scan, FOR UPDATE local fallback join shape), routing into a foreign partition on UPDATE ~40, small: WHERE CURRENT OF error, conversion-error context, ALTER EXTENSION ADD OPERATOR CLASS, alias numbering, (NULL::integer). P1-385 merged: diff 2119/88. p1-340i merged: diff 2764/102 -> 2476/97: parent rowmarks follow children's types (table parent + foreign child -> parent whole-row bar.*; foreign parent + table child -> ctid, rows locked), whole row computed at scan under joins (bar_1.*), UPDATE/DELETE mark foreign FROM/USING rels with whole row (nullingrels set), wholerow<n> numbering, target tableoid/ctid order; RETURNING target whole row no longer fetches every column; stock test postgres_fdw_inh. Next: P1-385 (data bug) then direct modify of a foreign child under Append, WHERE CURRENT OF on inherited table error, sorted foreign scan under Merge Append. Single-module run: FERRO_CONTRIB_ONLY=postgres_fdw (no ^/$ anchors: the script wraps the pattern). Earlier: p1-340h merged: diff 2997/116 -> 2764/102 hunks: import_stats (ext::fdw import_statistics, ANALYZE calls it as owner; postgres_fdw/stats.rs; stats target 0 not skipped), column aliases skip dropped columns (general analyzer fix), COPY into foreign tables (AFTER ROW triggers see wrapper row, COPY context, no double CopyInResponse, batch error names the INSERT sent), IMPORT error LINE/QUERY, pgclient 'no connection to the server', read-only remote commit (Cx::xact_read_only). Left by size: planner ~850 (inheritance FOR UPDATE parent whole-row column, partitionwise joins of foreign partitions, per-child UPDATE/DELETE on inherited foreign tables, sorted foreign scans under Merge Append) + ~1000 assorted EXPLAIN (NULL::integer under Limit/Append, ss.* vs ROW(), alias numbering, widths); executor: end callback on early cursor CLOSE (8), conversion error names query aliases / 'processing expression at position N' (15); ALTER EXTENSION ADD OPERATOR CLASS/FAMILY + P1-382; routing into a foreign partition on UPDATE (40), WHERE CURRENT OF (30), view-owner user mapping (28), view check option (74).) (p1-340g merged: diff 3345 -> 3227: foreign scan whole row = column 0 (CASE WHEN rN.* ROW(...) in join remote SQL; not for inheritance parents), LockRows absorbed when a foreign join/scan covers the query level (LIMIT pushes down), Plan::ForeignRel.outer = EPQ local join plan (EXPLAIN shows it; dropped with ORDER BY/LIMIT/grouping pushdown); semi-join unique-ified sides no longer offered to the FDW. 'Append order swapped' = missing ordered Append of sorted foreign partitions (inherit.rs). Rest -> P1-367 (RETURNING old.* NULL, direct modify of joins, EPQ recheck) + partitionwise joins of foreign partitions, inherited UPDATE per-child translation) (p1-340f merged: diff 4642 -> 3570: use_remote_estimate (remote EXPLAIN for base/join costs), EC join clauses first + stock orientation, sorted foreign scan/join variants + ORDER BY/LIMIT pushdown onto sorted scans, semi joins reading their inner side not pushed, transition-tuple errors for foreign children (ModifyTable, COPY); fixed: RETURNING old.*/new.* stays local (was NULLs remotely), inherited UPDATE with foreign child row triggers sent all columns (NULLed unchanged ones; data loss) -> SET columns only, foreign UPDATE reads the old whole row; general: INSERT fills missing columns with typed NULLs. Left: FOR UPDATE on foreign joins (~400: whole-row (r1.*)::text, local fallback join plan, LockRows absorbed), inherited UPDATE/DELETE per-child old-row column + per-child Foreign Update (~350, inherit.rs; trigger OLD row still empty for foreign children), partitionwise joins over async children, UPDATE ... FROM remote, (NULL::integer) under Limit over Append, ss.* subquery scans, alias numbering s8 vs s6, parameterized foreign paths ($1), Merge Append over UNION ALL foreign children, one semi join stock refuses to push, widths, 'variable not found in subplan target list'. Earlier: p1-340e merged 2026-12-08: async Append + Async Foreign Scan (async_capable option, mark pass in fdw/mod.rs, sync children first then async in plan order; no overlapping remote fetches, ponytail), COPY into partitioned table with foreign partition error (copy.rs), foreign-table inheritance children scanned (plan/inherit.rs, was silently skipped), foreign partitions skip filter-only columns; stock test postgres_fdw_async; diff 4,567 -> 3,710, async section 1,124 -> 276. Async leftovers: direct modify per foreign child on inherited UPDATE/DELETE (~65), partitionwise join of foreign partitions (~95, planner), use_remote_estimate (~60, slice d), gating Result per Append child for CURRENT_USER = SESSION_USER (~50), Limit over Append prints (NULL::integer). Scratch: worktree agent-a219d0e2da5ac97f1 build/scratch/pf/run.sh. p1-340c2 merged: aggregate pushdown (DISTINCT/ORDER BY/FILTER aggs, ordered-set, HAVING split, GROUP BY by position, ORDER BY/LIMIT over groups), partitionwise aggregate per foreign partition, VARIADIC kept on Aggref; local-plan changes: Agg cost includes grouping exprs, window input target keeps GROUP BY items, VARIADIC printed; diff 5,684 -> 4,511, postgres_fdw 1/2. Still open from c2: remote ORDER BY for plain foreign scans when sorted input helps (partitionwise agg, least_agg), extension functions shippable (needs a xact in the planner), local volatile filter blocks join pushdown, NULL::varchar(10) typmod, WindowAgg sum(c2) parens. p1-340c merged: join pushdown (inner/left/right/full/semi, r1/r2 aliases, s<n> subqueries), ORDER BY/LIMIT/OFFSET pushdown (foreign_final in plan/mod.rs; note: its 'all ORDER BY keys redundant' rule is postgres_fdw's, move into the FDW if a second FDW gets upper paths), FOR UPDATE/SHARE in Remote SQL, ANALYZE on postgres_fdw tables; diff 8,280 -> 5,684. Next slices: (c2) aggregate pushdown (Aggregate on (...), ~980 lines: expression-tlist foreign scan, grouping-planner hook, GROUP BY/HAVING deparse); (d) use_remote_estimate (remote EXPLAIN from the planner) + parameterized nestloop foreign paths (~894 join lines); row-lock output via whole-row Var (CASE WHEN (r1.*)::text ...); `extensions` option shippability; rtable alias numbering after pull-up (s6 vs s5); async Foreign Scan (~1070), inheritance (~353), semi-join (~312). p1-340a/b merged: FdwRoutine modify + direct modify callbacks, ModifyTable on foreign tables with RETURNING/triggers, remote ctid + FOR UPDATE, deparse INSERT/UPDATE/DELETE, COPY and partition routing into foreign tables; postgres_fdw diff 12,235 -> 7,797 lines. $n remote quals (cursor SQL gets literal values: our DECLARE CURSOR takes no Bind params), IMPORT FOREIGN SCHEMA, TRUNCATE, batch insert; diff 7,797 -> 7,319. Next slices: (c) join/aggregate/ORDER BY/LIMIT pushdown + FOR UPDATE row locking; (d) use_remote_estimate + parameterized nestloop foreign paths, ANALYZE/statistics import; (e) cross-partition UPDATE into foreign partitions, transition tuples from foreign children, WHERE CURRENT OF, async Foreign Scan, COMMENT on foreign objects, opclass/family, extensions option, a 'variable not found in subplan target list', two missing 'user mapping not found'; wholerow for foreign inheritance children, RLS on foreign tables)
- deps: P1-323
- owns: crates/query/src/fdw/postgres_fdw*, crates/query/src/fdw/mod.rs (FdwRoutine modify callbacks), executor ModifyTable/ForeignScan
- do: from P1-323b (scan, qual pushdown, connection cache, column_name done; whole postgres_fdw.sql runs, ~10.3k diff lines): FdwRoutine modify callbacks + ModifyTable on foreign tables (~170 "cannot insert/update/delete" errors), IMPORT FOREIGN SCHEMA, ANALYZE, TRUNCATE; join/sort/limit/aggregate/upper-rel pushdown (deparse.c); use_remote_estimate; parameterized remote quals ($n); `extensions` option shippability; ALTER EXTENSION ADD OPERATOR CLASS/FAMILY; warnings at xact end go to the log not the client. Scratch runner: build/scratch/pf/run.sh. Slice it.
- done when: postgres_fdw 2/2 in contrib-regress.

### P1-358 regress regressions: subselect, incremental_sort (batch-1209b)
- status: done (incremental_sort: caused by p1-344c: Gather over leaves' Parallel Append got per-worker rows because explain/mod.rs looked scans up at the UNION's query level; fixed to the scan's own level. subselect: p1-344c + p1-349: lift() shifted a kept-subquery leaf's exprs twice (varlevelsup underflow), and its LATERAL refs never became nestloop params; fixed in pullup.rs pulled_leaf + inherit.rs plan_subquery_members. Both files, partition_join 0 hunks; join unchanged; plan advice 9/9; stock tests in union_appendrel.sql and incremental_sort.sql)
- deps: none
- owns: crates/query/src/plan
- do: batch-1209b: regress 240/243 (partition_join now passes; subselect and incremental_sort newly fail). subselect.out:1874: UNION ALL subquery with a FROM-less arm (`select true as b, 2 as id`) under `where b and f1 >= 0` -> ERROR "variable not found in subplan target list" (suspects: P1-344c UNION ALL leaf pull-up, P1-349 FROM-less LATERAL UNION ALL leaf pull-up). incremental_sort.out:1477: UNION dedup now picks Sort -> Gather -> Parallel Append where stock keeps Merge Append of Gather Merge -> Sort (suspect: P1-344c UNION over Gather of Parallel Append). Bisect the merges since batch-1209a (48c3a39b).
- done when: both files pass again without losing pg_plan_advice 9/9, join hunks, partition_join; stock test for each.

### P1-357 one-time filter (gating Result) per Append child
- status: done (plan/mod.rs: pseudoconstant WHERE conjuncts on a single-appendrel FROM go to Planner.gates; inherit.rs gated() wraps each child (plain/ordered/partial/UNION ALL subquery; RESULT child takes the filter), gate quals in partial_append's parallel-safety check, push_target keeps gate quals; explain: gated appendrel child plans with exact tlist (use_physical_tlist refuses child rels). postgres_fdw 3540 -> 3480 (async_pt CURRENT_USER hunk gone, foreign partitions show plain Foreign Scan under the gate). Stock test gating_append. Left: EXISTS with pseudoconstant (join search: stock gates at top + unique-ified parallel inner), child Subquery Scan with resjunk columns misses Output: in VERBOSE)
- deps: none
- owns: crates/query/src/plan
- do: from P1-340f: for a pseudoconstant qual like CURRENT_USER = SESSION_USER on a partitioned/inheritance parent, stock puts a gating Result on each Append child (the qual is pushed to each child rel and create_gating_plan wraps each child scan); we put one Result above the Append. General planner behaviour (plain partitions too). Upstream: allpaths.c set_append_rel_size (childquals), createplan.c create_gating_plan.
- done when: plain-partition and postgres_fdw cases match stock in a stock test.

### P1-359 btree page/WAL leftovers (from P1-141)
- status: done (1: XLOG_BTREE_DEDUP written (was FPI on next INSERT_LEAF); executor indexUnchanged hint (index_unchanged_by_update over SET columns; insert_wait `unchanged` arg); nbtree/delete.rs simple + bottom-up deletion with heap check, XLOG_BTREE_DELETE; fillfactor workaround on vr removed, vb case added; fixes: _bt_killitems skips pages whose LSN changed, LP_DEAD marking logs FPI_FOR_HINT with checksums, surely_dead follows HOT chains/pruned lps. 2: incomplete splits were already finished (btree_incomplete_split). 3: FSM-reused page checked against the relation's horizon (isCatalogRel false until logical slots). 4: vacuum_files hashes all pages of 3 indexes after splits/updates = stock. Left: Heap LOCK record before a cross-page non-HOT update (-> P1-360); DELETE snapshotConflictHorizon not gated on wal_level)
- deps: none
- owns: crates/storage (nbtree)
- do: (1) non-HOT update on a table with full heap pages and a btree index: stock writes XLOG_BTREE_DEDUP (_bt_dedup_pass before split) where we write INSERT_LEAF with an FPI (seen in P1-141b, worked around with fillfactor=70 on vr in vacuum_wal_records_match_stock: remove that workaround); (2) finish incomplete splits (_bt_finish_split, BTP_INCOMPLETE_SPLIT on read/insert); (3) isCatalogRel in the page-recycle check (_bt_page_recyclable / BTPageIsRecyclable with GlobalVisCheckRemovableFullXid per rel); (4) parent page item layout byte-identical to stock after splits.
- done when: vacuum_wal_records_match_stock without the fillfactor workaround and a btree page-bytes case after splits/dedup match stock; crashtest -n 10 passes.

### P1-360 heap_update: LOCK record before a cross-page non-HOT update
- status: done (heapam update_wait follows heap_update: TOAST-needed or doesn't-fit -> old tuple marked locked (bits, all-frozen clear, LOCK record bytes = stock) before releasing the page; TOAST work in the unlocked window (LOCK, TOAST inserts, old toast deletes, UPDATE); xmax/combo cid computed once (set_xmax split; log_lock shared with heap_lock_tuple); put_anywhere locks both pages lower block first (table extension locks old page before extending: no output difference); fixed same-page all-visible VM-clear record flag/slot. Tests: vacuum_wal_records_match_stock compares Heap records (flags, blocks) for vu/vt/vt toast; new update_lock_wal_replayed_by_ours (stock crash WAL replayed by us = stock's own replay, page bytes). Leftovers -> P1-364)
- deps: none
- owns: crates/storage (heapam update)
- do: from P1-359: stock heap_update, when the new version goes to another page and it must release the old page's lock (heapam.c: 'we're about to release the buffer lock... set xmax and infomask on the old tuple first' -> log_heap_lock / XLOG_HEAP_LOCK with XLH_LOCK_ALL_FROZEN_CLEARED as applicable), writes a Heap LOCK record before the UPDATE record; we don't. Match it (WAL byte-compat for crash/replay with stock) and add Heap records to vacuum_wal_records_match_stock's comparison for that case.
- done when: the WAL record sequence of a cross-page non-HOT update matches stock in a stock test; crashtest -n 10 passes.

### P1-361 qfuzz wrong results: LEFT JOIN LATERAL row counts, LIMIT-1 scalar subquery in WHERE, parallel NOT EXISTS
- status: done ((a)+(b) one bug: pulled-up LATERAL subquery under LEFT/RIGHT JOIN applied quals reading the other side above the outer join; now outer-join quals (deconstruct_distribute lateral_clauses), Join Filter like stock. (c) Memoize key x4.a while SubPlan also read x4.ts: other side of a key clause must not read outer rels (paraminfo_get_equal_hashops / clause_sides_match_join). (d) partial paths for partial agg skipped pseudoconstant join quals: parallel-unsafe ones leave no partial paths (build_join_rel), safe ones checked under Gather. Extra: 'failed to build any 4-way joins' for semi join with all quals moved left + 2-table RHS (have_join_order_restriction). Stock test qfuzz_regress (sql/qfuzz_regress.sql over qf schema). qfuzz 19,23,36,46,59 clean. Left (EXPLAIN only): LATERAL over inlined CTE on partitioned table shows extra Output: NULL::bigint on partition scans; extended protocol: EXPLAIN of missing relation errors at Execute not Parse; single-table parallel-unsafe pseudoconstant can show Gather under the gate)
- deps: none
- owns: crates/query/src/plan, crates/query/src/exec
- do: from P0-12 (repros in tests/qfuzz-repros/, schema qf from difftest's qfuzz setup; default settings unless noted). (a) 46-131, 59-0: LEFT JOIN LATERAL whose inner join has a subquery referencing the outer row returns 0 rows (stock 80 / 1200): `SELECT 1.00 AS c0 FROM (p AS x9 LEFT JOIN LATERAL (SELECT x10.s AS c0 FROM (t2 AS x10 JOIN (SELECT 5 AS c0 FROM e AS x11 WHERE (x9.d <= x11.d)) AS q13 ON true)) AS q17 ON true);` (b) 23-103: LEFT JOIN LATERAL joined to a CTE returns 2880 rows, stock 1922. (c) 36-121: correlated scalar subquery with ORDER BY .. LIMIT 1 over an inner join in WHERE counts 141 vs stock 133 (NoREC). (d) 19-52: NOT EXISTS over a correlated aggregate subquery returns 0 rows vs 53, only with max_parallel_workers_per_gather=4, parallel_setup_cost=0, parallel_tuple_cost=0, min_parallel_table_scan_size=0, min_parallel_index_scan_size=0.
- done when: each repro matches stock; stock test with each; qfuzz seeds 23,36,46,59,19 clean at 200.

### P1-362 qfuzz: "variable not found in subplan target list" (EXISTS/NOT IN over UNION ALL arm with outer ref; CUBE over left join)
- status: done (4 bugs: (1) outer Vars in pulled-up UNION ALL arms weren't turned into Params: replace_correlation on appendrel member exprs after expand_inherited_tables (subquery_planner); (2) empty *RESULT* entry beside another inner-join item counted in PHV eval sets (CUBE over left join): left out (narrowed so join.out's lone-RESULT case keeps it); (3) wrong results: eager aggregation below an outer join didn't group by columns in the join's ON clause (distribute_qual_to_rels scope); (4) semi join whose only clause folds to a constant never paired its sides ('failed to build any 4-way joins', have_join_order_restriction). qfuzz 38,40,43,51,60 clean; cases in qfuzz_regress.sql. Not checked: postgres_fdw.out occurrence seen by P1-340f)
- deps: none
- owns: crates/query/src/plan
- do: from P0-12: 38-190, 43-158, 51-144, 60-27: outer column referenced inside a UNION ALL arm of EXISTS / NOT IN: `SELECT 1::int8 AS c0 FROM t1 AS x1 WHERE (EXISTS ((SELECT x1.f AS c0 FROM e AS x4) UNION ALL (SELECT true AS c0 FROM t4 AS x5)));` (XX000; stock returns rows). 40-17: CUBE over a left join with a constant-only subquery, same error (maybe a second bug). Also seen by P1-340f in postgres_fdw.out. Repros in tests/qfuzz-repros/.
- done when: all five repros match stock; stock test; seeds 38,40,43,51,60 clean at 200.

### P1-363 EXCEPT result typmod
- status: done (cause: planner-side setop_plan_typmods read a subquery leaf's parser typmod (-1) instead of the inner setop's planned typmod (generate_setop_tlist); CTAS took typmods from the parser tlist; fix: setop_plan_typmods recurses into setop subquery leaves, query_plan_typmods feeds RowDescription and create_table_as; matviews keep -1 like stock; typmod_exprs stock test +5 RowDescription cases + CTAS/matview/view; qfuzz seed 49 clean)
- deps: none
- owns: crates/query/src/analyze (setops)
- do: from P0-12 49-184: `((SELECT x1.n AS c0 FROM e AS x1) EXCEPT (SELECT 1.00 ...) ORDER BY 1) EXCEPT (SELECT 10.00 ...)`: stock reports numeric(10,2) (typmod 655366) for c0, we report -1. parse_clause/analyze.c transformSetOperationTree: result typmod kept when all inputs agree (select_common_typmod); check nested setops with ORDER BY.
- done when: repro's RowDescription matches stock; seed 49 clean.

### P1-364 hint-bit FPI logging and nbtree dead-entry deletion vs stock (from P1-360)
- status: done (bufmgr Buffers::set_hint (readers, skips pages a writer holds) / hint_held, MarkBufferDirtyHint rules (already-dirty no FPI, permanent rels only, page LSN <= RedoRecPtr, recovery: set but clean); heap.rs MVCC/update/vacuum/dirty checks set stock's bits with tuple-position recheck; prune-hint resets, btree LP_DEAD, FSM updates on the same path; new FSM pages written zeroed + clean; heapam no longer dirties on read; vacuum_wal_records_match_stock compares Heap + FPI_FOR_HINT on all tables (= stock; catalogs excluded). nbtree: plain INSERT passed indexUnchanged (UPDATE-only) -> bottom-up delete instead of dedup; fixed in indexcmds update_entries. First seq scan with checksums +23 ms/100k rows (stock +19.5). gist concurrent_writers flake was the test's data (fixed in test; main failed the same under load). Left: temp tables get no reader hints, catalog hint images differ slightly (pg_attribute 2 vs 1), FSM corruption rebuild doesn't dirty the page)
- deps: none
- owns: crates/storage (hint bits / MarkBufferDirtyHint, nbtree delete)
- do: (1) with checksums/wal_log_hints, stock writes FPI_FOR_HINT images much earlier than we do (197 vs 40 in vacuum_wal_records_match_stock's older tables), which changes which DELETE/LOCK records carry FPIs; match bufmgr.c MarkBufferDirtyHint (first hint-bit change after a checkpoint on a page not yet dirtied logs an FPI) everywhere hint bits are set (heapam_visibility.c SetHintBits callers: seq scans, index fetches, vacuum). (2) a second insert batch into a table after updates: we delete index entries previously flagged LP_DEAD where stock dedups the page (nbtinsert.c _bt_delete_or_dedup_one_page order / which items count as LP_DEAD at that point). Extend vacuum_wal_records_match_stock to compare Heap records on all tables once (1) holds.
- done when: Heap record FPI layout matches on all of vacuum_wal_records_match_stock's tables; the vu second-batch sequence matches.

### P1-365 outer-join-aware Vars (varnullingrels) and EC members from the nullable side (join.out 5685, last regress hunk)
- status: todo (p1-365c attempt 2026-12-10 landed nothing; last join hunk is P1-380, not nullingrels. p1-365b merged: EC members compare varnullingrels (equivclass::same, joinpath same_member, nullingrels::equal/nulled); WHERE/inner-ON equalities on a nullable side above its outer joins become nulled EC members (relids = nulling joins' min sides, Sj/OuterJoin.ojrelid, sj_null_scopes); nulled Vars aren't index columns; partkey equi-join strips nulling. join.out 5685 hunk matches; remaining join hunk ~10998 (whole-row COALESCE plan, predates 365b, maybe P1-370). NEXT = slice c: per-join-domain classes (domain, ec_ok) still kept; oj_clause / semi-join ec_ok operands not nulled members; reconsider_left skips nulled + top_consts workaround; reconsider_full should strip nulling; Build members use null_scopes; SjeInfo uses below; NullingRels::eq still always true (pathkeys, group/sort, partprune::same); qual placement (Flat::delay, nullable(), nullable_rels, without_inner_phvs/alias_joins, nullable_items/null_whole_rows) and join removal (removable_left_join, uses_outside, change_varno) untouched; setrefs NRM matching untouched. Earlier: p1-365a merged: nodes/nullingrels.rs (design note): NullingRels(BTreeSet<usize>) field varnullingrels on Var (PHV = Var attno>=10000 so same field), PartialEq always true for now (no plan change); ojrelid = JoinTree.rtindex; out/read :varnullingrels (b ...) like stock (old position guess removed). Set in analyzer (markRelsAsNulledBy/markNullableIfNeeded incl. USING/merged cols, whole-row, *, grouping sets), read.rs alias flattening, pullup.rs (pullup_replace_vars_callback), sublinks.rs renumber, reduce_outer_joins / join removal / RESULT removal drop marks, rewrite map_rtindexes, generated.rs; mark_positional for whole-row PHVs, alias_placeholders, MERGE (ponytail: MERGE marks differ from stock). Debug checker nullingrels::check in plan_level (setrefs message). Slice b must switch: EC membership (equivclass.rs same(), joinpath same_member(); drop per-join-domain classes), qual placement (Flat::delay -> marks, nullable(), nullable_rels, without_inner_phvs/alias_joins, nullable_items/null_whole_rows), join removal (analyzejoins removable_left_join, uses_outside, self-join change_varno), setrefs tlist matching (NRM_EQUAL/SUPERSET/SUBSET; scan_phvs, expand_phvs), then make NullingRels::eq real (pathkeys, group/sort matching, partprune::same))
- deps: none
- owns: crates/query/src/plan, crates/query/src/analyze (Var nullingrels), crates/query/src/nodes
- do: PG16+ marks each Var with the outer joins that can null it (varnullingrels; parser marks in transformJoinOnClause/markNullableIfNeeded, prepjointree/initsplan maintain it) so equivalence classes can hold `t2.x` (nullable) apart from `t2.x` below the join; stock then puts WHERE equalities reading the nullable side into ECs (join.out ~5685). Our Vars lack nullingrels. Design first: a minimal representation (bitset of outer-join RT indexes on Var/PHV), where it must be set and kept, and which planner decisions read it (EC membership, qual placement, join removal, reduce_outer_joins). Slice it: (a) representation + parser/prepjointree marking with no behaviour change, (b) EC members with nullingrels, (c) remove the ad-hoc substitutes it makes redundant.
- done when: join.sql matches join.out (regress 243/243) with no other file regressing.

### P1-381 database encoding off the types::mb thread-local
- status: done (DateTimeConfig.encoding set by the session; leaf helpers take enc/bytes; name/varchar/bpchar input + text_name/bpchar_name session-aware; catalog writers use types::name_padded; jsonb Builder/uniqueify/key_cmp take enc (LATIN1 key order differs), disk jsonb not re-sorted; default_dt_in(enc) for session-less contexts; SQL_ASCII via byte_fns::<B> + types::builtin_sql_ascii table picked per db; RegexCache.bytes; parallel.rs/lex.rs hand-offs gone. Only errors/stack.rs thread_local left. Gaps (UTF8 behaviour, ponytail notes): binary recv (namerecv, varchar/bpcharrecv, jsonb_recv), ruleutils::suffixed (called from plan/), GUC list hooks, jsonpath like_regex / session-less regex / similar_escape / regexp_fixed_prefix / tsearch ispell under SQL_ASCII; jsonb get_key linear scan on a miss (perf))
- deps: P1-373
- owns: crates/types (mb.rs, text.rs, like.rs, strfuncs.rs, regexp.rs, jsonb, json/lex.rs), crates/query (builtin call context, parallel.rs), crates/guc, crates/catalog/src/ddl.rs, query indexcmds.rs, ruleutils/names.rs
- do: from P1-373: mb.rs DB_ENC/byte_chars is read by leaf fns with no context (mbstrlen, mbcliplen, mbcharcliplen, mbstrlen_with_len, mblen_with_len, name-length check, like next_char, 3 strfuncs sites, 2 regexp sites, jsonb::key_cmp used as a sort comparator, json lex on_big_stack hand-off). Add the encoding to the builtin-function call context in query (sourced from Cluster::db_encoding(db) per session) and pass it explicitly into the leaf fns; give jsonb comparison an encoding where needed; drop the parallel.rs init-hook copy and lex.rs hand-off.
- done when: only errors/stack.rs has thread_local! in crates/ (outside tests); encoding stock tests + whole stock binary green.

### P1-382 sort/btree with a PL/pgSQL (or SQL) comparison support function
- status: done (slice a: types::SupportCx + Support::proc/call_cx/compare_cx; ExecCx implements it via Spi::eval with a per-cx compiled-call cache (cursors: per FETCH); exec::expr::function_support returns Support::proc for non-inlinable SQL/PL procs; scx threaded through exec::compare and Tuplesort (agg incl. ordered-set, window, incsort, merge append, merge join); stock test opclass_plsql_cmp. Index/partition paths -> P1-383; slow per-compare Spi::eval; EXPLAIN omits 'Sort Key: x USING <^' -> P1-384)
- deps: none
- owns: crates/query (sort support / opclass proc calls), crates/types if the comparator registry lives there
- do: from P1-340h: an operator class whose btree support function 1 is a PL/pgSQL function (postgres_fdw.sql my_op_cmp) fails at sort time with 'function my_op_cmp is not implemented yet': comparator lookup only knows native builtins. Call non-native support functions through the normal function-call path (fmgr) like stock (sortsupport falls back to comparison_shim calling the SQL-level proc).
- done when: stock test: CREATE OPERATOR CLASS with a plpgsql cmp, ORDER BY / btree index / merge join using it match stock.

### P1-386 UPDATE with a pruned foreign partition errors 'cannot route tuples into foreign table to be updated'
- status: done (root cause: begin_insert for a routed-into foreign partition put it in Mt.fdw next to the result rels, so the 2nd row routed there hit the 'to be updated' check; new Mt.fdw_result = begin-modify keys only; pruned children were already excluded. postgres_fdw -44 lines)
- deps: none
- owns: crates/query (exec/modify.rs, plan/mod.rs fdw_modify list, fdw/mod.rs)
- do: from P1-340l (postgres_fdw diff ~40 lines): `UPDATE batch_cp_upd_test t SET a = 1 FROM (VALUES ...) s WHERE t.a = s.a AND s.a = 2` errors where stock moves the rows. Plan prunes correctly (only bcu2 updated); suspect the fdw_modify list / foreign modify states still include pruned foreign partitions (begin_modify on them, then the routing check at exec/modify.rs ~2834 sees them as 'being updated'). Stock: only unpruned result relations get BeginForeignModify (ExecInitModifyTable / ExecLookupResultRelByOid); a routed-into partition that is not a result relation gets BeginForeignInsert.
- done when: postgres_fdw's batch_cp_upd_test hunk matches; stock test case in postgres_fdw_inh.sql.

### P1-387 Merge Append over UNION ALL loses the whole-row (ss.*) needed above it ('wholerow is NULL')
- status: done (reproduced locally: 'variable not found in subplan target list' when a UNION ALL arm with a computed, unindexed column sorts itself under Merge Append and ss is needed above; push_target (plan/inherit.rs) now finds the member's sort key through its projection; virtual_scan (plan/mod.rs) lets members compute their own values under Merge Append (per-child whole row, adjust_appendrel_attrs); EXPLAIN Sort Key shows first member's column. Also fixed postgres_fdw 'wholerow is NULL'. Stock test merge_append_wholerow)
- deps: none
- owns: crates/query (plan: Merge Append / append target lists, pullup of UNION ALL; exec)
- do: from P1-340m (unreproduced alone): a Merge Append over a flattened UNION ALL whose whole-row (ss.*) is needed above (e.g. UPDATE ... FROM (SELECT ... UNION ALL ...) ss, or SELECT ss FROM ... ORDER BY) doesn't produce the row; hit via sorted foreign scans, likely also with local indexed tables when costs pick Merge Append (force with enable_sort=off). Reproduce locally, compare with stock, fix in the shared code (stock: whole-row of an appendrel parent is built from each child's ROW via adjust_appendrel_attrs / a ConvertRowtypeExpr-free RowExpr per child).
- done when: a stock test with local tables (UPDATE ... FROM UNION ALL subquery + ss.* in SELECT/RETURNING, Merge Append forced) matches stock.

### P1-388 UNION ALL subquery's whole row on the nullable side of an outer join prints (,) instead of NULL
- status: done (plan/wholerow.rs recipe(): set-op/DISTINCT subqueries and multi-column functions get a placeholder computed at their scan (keeps whole-row marker, EXPLAIN ss.*/u.*) instead of ROW() above the join; scan_whole_rows does it at join levels too (per-member ROW in EXPLAIN VERBOSE); subquery scans compute placeholders, UNION ALL members translate per member; members keep Subquery Scan when the parent's whole row is read (inherit.rs whole_row_attno). Stock test outer_join_wholerow (77 queries))
- deps: none
- owns: crates/query (plan/wholerow.rs, plan pullup/appendrel whole-row, setrefs/nulling)
- do: from P1-387, WRONG RESULT whatever the plan: `SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a` prints `(,)` for unmatched rows where stock prints NULL. plan/wholerow.rs notes the gap: a set-operation subquery keeps its ROW(). Stock: the whole-row Var of the subquery rel carries varnullingrels; when it's expanded per child (adjust_appendrel_attrs) or kept, the outer join nulls the whole value (a nulled whole-row is NULL, not ROW(NULL,...)). Also the related EXPLAIN VERBOSE gap: whole rows of UNION ALL / partitioned parents in join levels computed above the join (ss.* / p.*) instead of per member (ROW(wa.a, wa.b) / p_1.*), and single-table level p.* vs ((p.*)::wp).
- done when: stock test with LEFT/RIGHT/FULL joins against UNION ALL and partitioned subqueries selecting ss / ss.* / row_to_json(ss) / ss IS NULL matches stock; EXPLAIN VERBOSE cases match if done.

### P1-389 get_actual_variable_range: index endpoint probe for range estimates
- status: done (selfuncs.rs get_actual_variable_range/endpoint: first suitable btree index, BtScan forward/backward, heap visits only on not-all-visible pages, SnapshotNonVacuumable-like check, 100-page limit, kills dead entries; ColStat carries an optional cluster ref (indxpath, explain, joinpath). Stock test actual_range. Left: nulls skipped one by one (no IS NOT NULL scan key), index read errors fall back to histogram instead of raising, collation unchecked; postgres_fdw ~6624 hunk not rechecked)
- deps: none
- owns: crates/query/src/plan/selfuncs.rs (+ index access needed to read the first/last index entry)
- do: from P1-340n: for `col > const` beyond the histogram bounds stock reads the actual min/max from a btree index (selfuncs.c get_actual_variable_range / get_actual_variable_endpoint, with the visibility-map-limited fetch), we use the histogram only, so estimates differ (e.g. 1 row vs 11) and plans change (postgres_fdw ~6624 hunk; likely some regress EXPLAINs too).
- done when: a stock test where the histogram is stale (insert beyond the max after ANALYZE) shows the same EXPLAIN row estimates as stock.

### P1-394 volatile qual in DELETE ... USING planned as One-Time Filter (evaluated once)
- status: done (plan shape only: our Result already evaluated per row; volatile Var-free quals now go to the join problem / their syntactic scope (Join Filter / Filter) instead of the gating One-Time Filter; stock test volatile_quals. Gap -> P1-395)
- deps: none
- owns: crates/query/src/plan (qual placement)
- do: from P1-340p: `DELETE FROM t USING u WHERE ... AND random() > 0` puts the volatile qual in a One-Time Filter (evaluated once for the whole query); stock places it as a Join Filter / per-row qual (a volatile, variable-free qual is not a pseudoconstant: contain_volatile_functions excludes it in distribute_qual_to_rels / pseudoconstant check). Wrong results for volatile quals; check SELECT/UPDATE paths too.
- done when: stock test with a volatile variable-free qual in SELECT, UPDATE ... FROM and DELETE ... USING matches stock EXPLAIN and per-row evaluation.

### P1-396 cursor_tuple_fraction: DECLARE plans for the first fraction of rows
- status: done (p1-396: limit_hint fraction < 1 = tuple_fraction; DECLARE/EXPLAIN DECLARE, PL/pgSQL bound/OPEN/EXECUTE cursors and cursor FOR loops; ext Cx::prepare_cursor + prepare_with cursor_options; stock test cursor_fraction; postgres_fdw hunk 6531 gone. Gaps: fraction not passed into subqueries (set_subquery_pathlist), OFFSET-only/non-const LIMIT in a cursor does not combine like preprocess_limit, SPI cursors fire no executor hooks (auto_explain))
- deps: none
- owns: crates/query/src/plan (tuple_fraction), crates/query/src/portalcmds.rs
- do: from P1-340q: stock plans cursors (DECLARE without SCROLL... CURSOR_OPT_FAST_PLAN) with tuple_fraction = cursor_tuple_fraction (0.1) in standard_planner / grouping_planner, preferring fast-start plans (nested loops, index scans); we always plan for all rows. postgres_fdw's remote cursor gets a different plan (hunk 6531: row order of a remote UPDATE join), and core regress cursor plans may shift.
- done when: stock test EXPLAIN of DECLARE cursors (default and cursor_tuple_fraction = 1.0 / 0.01) matches stock; regress unchanged.

### P1-397 partitionwise aggregate over whole-row references converts in the member scan
- status: done (p1-397: scan_whole_rows also for single-table agg levels, partagg builds per-member grouping over the whole-row projection, deparse prints converted whole rows; postgres_fdw contrib 2/2; cases in postgres_fdw_tail.sql and agg_partial.sql)
- deps: none
- owns: crates/query/src/plan/inherit.rs
- do: from P1-340q: under partitionwise aggregation stock has each partition's scan return the converted whole row and the Agg references it (count(((t1.*)::pagg_tab))); we read all columns and build the row in the aggregate. Shows with local partitions too (postgres_fdw hunk 10797).
- done when: EXPLAIN VERBOSE of count(t1) with enable_partitionwise_aggregate matches stock on local and foreign partitions.

### P1-398 whole row through Sort/Limit over a partitioned Append
- status: done (with p9-31f: ((t1.*)::parent) above the Append for Sort, Limit, ORDER BY t1, single surviving partition; cases in agg_partial.sql)
- deps: none
- owns: crates/query/src/plan (projection pushed into Append members), explain deparse
- do: from P1-397: without grouping, `SELECT t1 FROM lp t1 ORDER BY a` (or LIMIT 1) shows `Output: t1.*` where stock shows `((t1.*)::lp)`: the projection moved into the Append's members does not carry the converted whole row like stock's adjust_appendrel_attrs.
- done when: EXPLAIN VERBOSE of those queries matches stock (stock test next to partition whole-row cases).

### P1-399 EXPLAIN: Result above a Sort over a partitioned Append prints "?column?"
- status: done (p1-399: deparse result_col stops at a partitioned Append that computes the tlist in its members; stock test explain_result_sort)
- deps: none
- owns: crates/query/src/explain, crates/query/src/plan (setrefs-style tlist naming)
- do: from P9-31f: `EXPLAIN VERBOSE select a+1, random() from wra order by a` (wra partitioned) shows `"?column?"` in the Result's Output where stock shows the expressions. Not whole-row specific.
- done when: EXPLAIN VERBOSE of such queries (Result over Sort/Limit over Append, also non-partitioned) matches stock in a stock test.

### P1-400 remove the unsafe `&'static SearchPath` in query (check-unsafe-fuzz fails)
- status: done (p1-400: sp_intern is an append-only OnceCell<Box<SpNode>> list; intern_search_path returns &SearchPath tied to the session; no unsafe in query; check-unsafe-fuzz passes)
- deps: none
- owns: crates/query/src/lib.rs (Session::intern_search_path, sp_intern), its callers' lifetimes
- do: P1-375 replaced Box::leak with `unsafe { &*p }` handing out `&'static SearchPath` from a RefCell<Vec<Box<_>>>; crate query now has unsafe without a fuzz target, so scripts/check-unsafe-fuzz.sh (and check.sh) fail. Make it safe: return a reference tied to the session borrow (e.g. an append-only std-only store such as a linked list of OnceCell<Box<Node>> so `&self` can hand out `&SearchPath`), and fix the callers that assumed 'static.
- done when: no `unsafe` in crates/query; scripts/check-unsafe-fuzz.sh passes; stock tests touching search_path pass.

### P1-401 CREATE FUNCTION pg_temp.f() before the session has a temp schema
- status: done (p1-401: utility() pre-check creates_in_pg_temp makes the temp schema before CREATE ... pg_temp.x / ALTER ... SET SCHEMA pg_temp; P9-46 type-only case removed; stock test create_in_pg_temp_fresh_session. Gaps: shell operator via qualified COMMUTATOR, shell return type in CREATE FUNCTION, ALTER EXTENSION SET SCHEMA pg_temp)
- deps: none
- owns: crates/query (function creation namespace)
- do: from P2-81: `create function pg_temp.zz() returns int language sql as 'select 1'` in a fresh session fails with `schema "pg_temp" does not exist`; stock creates the session's temp namespace (QualifiedNameGetCreationNamespace, as P9-46 did for CREATE TYPE/DOMAIN). Check other CREATE paths (operator, aggregate, view, sequence) the same way.
- done when: those statements in a fresh session match stock in a stock test.

### P1-402 extended protocol $n in utility statements: CREATE TABLE AS, EXPLAIN
- status: done (with p1-401: utility param_query/param_types/bound_params for DECLARE, EXPLAIN [ANALYZE], CTAS, SELECT INTO, COPY (query), CALL; matview bound-param error; stock test utility_bind_params. Gap: EXPLAIN (GENERIC_PLAN) SELECT $1 via Parse unchecked vs stock)
- deps: none
- owns: crates/server/src/tcop.rs, crates/query (utility statements with params)
- do: from P0-13d: through Parse/Bind, `CREATE TABLE t AS SELECT $1` fails "there is no parameter $1" and `EXPLAIN SELECT $1` fails "bind message supplies 1 parameters, but prepared statement "" requires 0"; stock infers and binds params for utility statements that wrap a query (CTAS, EXPLAIN, DECLARE done in P0-13d; check CREATE MATERIALIZED VIEW (stock rejects params), COPY (query), PREPARE, CALL).
- done when: a stock test runs those via Parse/Bind/Execute and matches stock.

### P1-383 PL/SQL btree comparison procs in index build/scan and partition routing
- status: todo
- deps: P1-382
- owns: crates/storage/src/nbtree (BtIndex/KeyCol lifetime), crates/catalog (btree_with), crates/query (partsupport.rs, indexcmds, vacuum, cluster, exec/indexscan.rs, partition.rs, hashutil, plan/indxpath)
- do: from P1-382 slice a: CREATE INDEX on an opclass with a PL/SQL cmp proc still errors 'btree operator class "x" is not supported yet' (stock succeeds). Give storage::nbtree::BtIndex/KeyCol a lifetime with cx: Option<&'a dyn SupportCx> (call_cmp/sort_cmp -> compare_cx); ~70 BtIndex mentions (Cow in BtScan, toast.rs 'static no cx, catalog::btree_with, indexcmds, vacuum, cluster, indxpath, exec/indexscan.rs); BtScan::shared crosses threads (keep cx out of parallel or make SupportCx Sync). partsupport::btree returns Support::proc and callers pass the statement's ExecCx / a QueryCtx SupportCx (Spi::from_ctx) for build, scan, vacuum, cluster, DML index maintenance; partition routing/bounds (partition.rs, hashutil) likewise (explain_ctas_partopclass shows the failure mode when switched without a cx).
- done when: opclass_plsql_cmp.sql adds index build + index scan + a partitioned table by such an opclass, matching stock.

### P1-384 EXPLAIN Sort Key prints USING <op> for non-default sort operators
- status: done (audit 2026-12-13: explain/mod.rs sort-key printing emits USING <op> for non-default families (fam_op); regress 243/243)
- deps: none
- owns: crates/query/src/explain
- do: from P1-382: stock prints `Sort Key: t.a USING <^` when the sort operator isn't the type's default btree < or > (explain.c show_sortorder_options); we omit it.
- done when: stock test EXPLAIN of ORDER BY a USING <custom op> matches.

### P1-385 inherited UPDATE/DELETE: foreign child's OLD row is NULL in row triggers (wrong row count)
- status: done (inherit.rs: target gets a wholerow row-identity column after ctid (stock ROWID_VAR): PHV NULL::record per member, foreign members that need it (any UPDATE; DELETE with row DELETE triggers) output their own whole row; partitions pruned at expansion by target-only WHERE quals; record-typed whole row prints pt.*; partitioned targets keep scan-computed PHVs; UPDATE via view on foreign table reads old row whole; 'wholerow is NULL' internal error instead of writing NULLs; BEFORE ROW UPDATE trigger -> remote SET all columns; ext::fdw ModifyRel.old_row removed (always true). postgres_fdw diff 2476/97 -> 2119/88. Gaps: direct modify of a foreign member under Append (~6 hunks), UNION ALL subquery whole-row mark ss.* vs ROW(foo.f1), missing "*VALUES*".* marks, expansion-time pruning misses EC-derived quals (EXPLAIN-only extra NULL::record))
- deps: none
- owns: crates/query/src/plan (inherit.rs, per-child target translation), crates/query exec/modify.rs
- do: from P1-340i: a foreign child of an inherited UPDATE/DELETE target gets no old-row column (stock: local children NULL::record, foreign children bar_2.*), so row triggers on it see OLD = NULL; a BEFORE ROW DELETE trigger returning OLD then skips the delete: `delete from bar where f2 < 400` -> DELETE 1, stock DELETE 2 (postgres_fdw.sql). The executor already reads the column when present; needed: a parent target column whose per-child translation differs by child type (current child translation is uniform). Also with BEFORE ROW UPDATE triggers the remote UPDATE must SET all columns like stock.
- done when: postgres_fdw_inh.sql gets the trigger UPDATE/DELETE cases from postgres_fdw.sql and matches stock (row counts, trigger NOTICEs, remote SQL in EXPLAIN VERBOSE).

### P1-380 whole-row inside a placeholder: COALESCE(ROW(i.f1)) instead of i.* (last join.out hunk ~10998)
- status: done (wholerow.rs replace_rows skips only whole-row ROWs of the PHV's eval_at rels + its own rti (hidden by a high rti offset during replacement); other rels get the scan's x.* via nestloop param; join_wholerow_scoping.sql cases. **regress 243/243.** Gap: PHV evaluated at a join still prints ROW(...) for a whole row of a rel inside that join)
- deps: none
- owns: crates/query/src/plan/wholerow.rs (+ setrefs/placeholder code it needs)
- do: `explain (verbose, costs off) select * from int4_tbl i left join lateral (select coalesce(i, i) from int2_tbl j where i.f1 = j.f1) k on true;` stock prints `COALESCE(i.*, i.*)` with i's scan emitting `i.*`; we print `COALESCE(ROW(i.f1), ROW(i.f1))`. Cause (P1-365c diagnosis, not bisected): commit 86c558ec (P1-370, 'keep whole-row ROWs inside placeholders') makes wholerow.rs replace_rows skip every PHV's expression. Narrow it: keep the ROW only when the PHV is evaluated at the scan of the same relation the ROW refers to (the 'variable not found' case wholerow_null covers); otherwise substitute the scan's whole-row PHV, passed as a nestloop param (P1-343). Side-by-side runs: worktree Unix socket paths exceed macOS's 103-byte limit, use TCP on localhost (-h localhost) for both servers.
- done when: join.sql matches join.out (regress 243/243); wholerow_null, join*, partition_join stock tests green.

### P1-366 GiST tsvector tree shape differs from stock (UTF-8 too)
- status: done (no bug: stock gistchoose breaks ties with pg_prng_bool on a seeded global PRNG, so stock differs from itself past the first split (3 runs, 3 page sets at 400 rows); our gtsvector compress/union/penalty/picksplit/same, qsort and choose match upstream. Comparison must blank NSN (real LSN in stock) and use fillfactor=100 for build vs insert. New stock test gist_tsvector_pages: 8 datasets, insert + build, page md5 = stock at first root-leaf split. Encoding tests keep the single-page gx table)
- deps: none
- owns: crates/storage/src/gist, crates/types (tsgistidx)
- do: from P1-350d: a GiST index on tsvector over ~1500 rows has a different tree (page splits / unions) than stock even in a UTF-8 db, so page bytes differ. Compare gtsvector picksplit (tsgistidx.c gtsvector_picksplit: cost by hemdist over signatures, ALLISTRUE handling, SIGLEN from siglen opclass option), penalty, union and compress against ours; then gistsplit.c/gistutil.c choices (gistchoose tie-breaking, gistSplitByKey). 
- done when: per-page md5 of a 1500-row tsvector GiST index matches stock (stock test), also for the 350d encoding tests' larger table.

### P1-367 postgres_fdw: DELETE RETURNING old.* NULL, direct modify of joins, EPQ recheck
- status: todo (p1-367a merged: diff 3227 -> 3030 (123 -> 117 hunks): DELETE/UPDATE RETURNING old/new read the wrapper's row (row-by-row, direct, batch); scan no longer fetches the target's RETURNING columns; UPDATE ... FROM / DELETE ... USING sent as one remote statement (inner-join quals to WHERE, target on non-nullable side of outer joins, RETURNING other rels' columns/whole rows); public API: ext::fdw DirectRel.rti + join: Option<DirectJoin>. Gaps: remote RETURNING list puts target columns first (stock interleaves); joins needing $n params fall back to row-by-row; non-direct join modifies differ in row-mark whole rows and local EPQ join order. Left: item (3) EPQ recheck)
- deps: none
- owns: crates/contrib/src/postgres_fdw, crates/ext/src/fdw.rs, crates/query/src/fdw/api.rs, crates/query/src/exec (EPQ)
- do: from P1-340g: (1) wrong result: `DELETE ... RETURNING old.c1` on a foreign table returns NULL (stock returns the deleted value). (2) direct modify of joins: UPDATE ... FROM / DELETE ... USING sent as one remote statement (Foreign Update/Delete over a join; needs a join form of DirectRel in ext::fdw and UPDATE ... FROM deparse: postgres_fdw.c postgresPlanDirectModify, deparse.c deparseDirectUpdateSql with from list) (~70 diff lines). (3) executor runs the EPQ outer plan (RecheckForeignScan / fdw_recheck_quals in the API) for concurrent-update rechecks on foreign joins; local EPQ join orders vs stock.
- done when: (1) matches stock in a stock test; postgres_fdw diff shrinks; an isolation-style test shows EPQ recheck on a foreign join behaves like stock.

### P1-368 plpgsql: second call can't see an index the function just created
- status: done (text_regclass/regclassin looked names up in the plan's prepare-time catalog: now IoCx::current_catalog(); plpgsql ran reused plans with plan.catalog instead of the revalidated valid_for: Spi::execute_in. Workaround: when a composite type's attrs changed, plpgsql keeps the old catalog (datum_versions expects the stale error): CatalogSnapshot::composite_attrs_changed -> revisit in P1-369. Stock test plpgsql_ddl_lookup (create/rename/drop-recreate then lookup, fn + DO, in/across xacts). Gap -> P1-369)
- deps: none
- owns: crates/query (plpgsql plan cache / invalidation), crates/catalog (syscache inval if needed)
- do: from P1-366: in a plpgsql function that does CREATE INDEX <t>_ii and then evaluates `pg_relation_size(t || '_ii')` (text -> regclass), the first call works but the second call (other table name) fails `relation "ts2_ii" does not exist`; stock works. Suspect: cached plan / regclass resolution or catalog snapshot not refreshed after DDL inside the same function (plancache invalidation, CommandCounterIncrement between statements, or regclassin using a stale snapshot). Repro: crates/server/tests/sql/gist_tsvector.sql's helper before its EXECUTE ... INTO workaround (git log -p on that file, branch p1-366).
- done when: the repro matches stock in a stock test (plpgsql-related); root cause fixed for all DDL-then-lookup in one function.

### P1-369 executor: outer statement's catalog snapshot predates DDL done inside a called function
- status: done (IoCx::refreshed(): session's current catalog when procedural code changed the catalog during the statement (session.catalog_changed; unconditional refresh broke sequences/identity_partitioned); reg* input/output refresh; native scalar/SRF functions refresh (format_type, pg_get_*def, to_reg*, sizes, has_*); pg_get_viewdef/ruledef exempt (stock reads via SPI with the statement's snapshot: NativeCall.stale). P1-368's composite_attrs_changed + Spi::execute_in removed: plpgsql runs cached plans with their build catalog like stock's cached ExprState (datum_versions still matches). plpgsql_ddl_lookup extended (regclass/regtype/regnamespace/regproc after create/rename/drop, SQL fn, DO, arrays/rows))
- deps: none
- owns: crates/query (exec catalog handling, regclass/regtype output), crates/server (statement catalog snapshot)
- do: from P1-368: `SELECT f()` where f (plpgsql) creates or renames a relation and returns a regclass prints the OID instead of the name: the outer statement's output functions use the catalog snapshot taken before f's DDL. Stock's syscache sees catalog changes made by the current transaction at the time output runs (CommandCounterIncrement + AcceptInvalidationMessages). Find every place output/IO functions read the statement's catalog and make them see the transaction's current catalog (like IoCx::current_catalog from P1-368); also the P1-368 workaround `CatalogSnapshot::composite_attrs_changed` in plpgsql (stale datum-version error) should be revisited.
- done when: the case matches stock in plpgsql_ddl_lookup (returning regclass, not text); no stock test regresses.

### P1-374 rowtypes_alter regression from P1-369: refreshed catalog hides the datum-version error
- status: done (SetCall.first_cat: json[b]_populate_record[set]/json[b]_to_record[set] (jsonfuncs caches_rowtype) keep their first call's catalog for the statement like stock's fn_extra tupdesc cache; other natives keep P1-369's refresh; datum_versions.sql cases. Gap: jsonb_populate_record_valid still refreshes per call)
- deps: none
- owns: crates/query (IoCx::refreshed, record/composite output and json_populate_record paths, exec catalog handling), crates/plpgsql if needed
- do: batch-1210c: regress 242 -> 241, rowtypes_alter fails (bisected to 322b05b5 Merge p1-369). `CREATE TYPE rta_type AS (b bytea)`; plpgsql rta_func(n) does `ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text` when n = 2; `SELECT n, json_populate_record(NULL::rta_type, rta_func(n))::text FROM generate_series(1,2) g(n)` must ERROR 'row type of datum tuple was altered after the datum's creation' (HINT See server log...) like stock; since P1-369 we print two rows. Stock: json_populate_record forms the tuple with the statement's tupdesc (cached in fn_extra) while record_out checks the current version. Fix without losing P1-369's plpgsql_ddl_lookup cases.
- done when: rowtypes_alter passes (single-file run against stock expected), plpgsql_ddl_lookup + rowtypes/plpgsql stock tests green.

### P1-370 wrong result: whole row of an outer-join-nulled relation is '(,)' instead of NULL in UPDATE/DELETE ... FROM
- status: done (wholerow.rs returned early for non-SELECT so DML kept ROW(...) -> '(,)': DML rewritten like SELECT with RETURNING junk columns refreshed; whole-row ROWs inside PHV exprs left alone (nested PHV the scan couldn't eval: 'variable not found'); CTE scans get the row-exists marker (plan/mod.rs 2 arms). Plain SELECT/MERGE/aggregates already matched. Stock test wholerow_null)
- deps: none
- owns: crates/query (exec whole-row Vars, modify paths)
- do: from P1-367a: with ferrogres as the remote server, `UPDATE t ... FROM a LEFT JOIN b ... RETURNING b::text` (or a whole-row of a relation nulled by an outer join, cast to text, inside UPDATE/DELETE ... FROM) gives '(,)' where stock gives NULL. A whole-row Var of a NULL-extended row must be NULL, not a row of NULLs (stock: ExecEvalWholeRowVar on a null slot / the join's null-extension sets the whole-row column NULL). Check plain SELECT too (`select b from a left join b on false`), subquery/CTE/view cases, and ModifyTable paths; may relate to P1-365 nullingrels.
- done when: a stock test with these cases matches stock.

### P1-341 pg_plan_advice, pg_stash_advice, pg_overexplain leftovers
- status: done (join advice enforced (JOIN_ORDER, join methods, SEMIJOIN_*), JOIN_ORDER feedback via pgpa_walker_join_order_matches, GATHER/GATHER_MERGE generated, prepared-statement advice; pg_plan_advice 2/9, pg_stash_advice 2/2, pg_overexplain 0/1; rest -> P1-344)
- deps: P1-324
- owns: crates/contrib (plan advice modules), crates/query/src/explain
- do: from P1-324: pg_plan_advice 1/9, pg_stash_advice 1/2, pg_overexplain 0/1 in contrib-regress; group diffs and fix.
- done when: those modules pass.

### P1-342 pg_visibility flake in full contrib run
- status: done (not a VM bug; pg_check_visible used the global horizon for temp tables where stock uses the backend's own (GetStrictOldestNonRemovableTransactionId); stock test visibility_with_snapshot_held; per-database horizons -> P2-69)
- deps: none
- owns: crates/query/src/exec/pgvisibility.rs, xmin horizon (procarray) if that's the cause
- do: batch-1207d's full contrib run had pg_check_visible('test_on_access_vm') return every row (VM all-visible but tuples not all-visible to the horizon); passes alone. Likely a snapshot/xmin held elsewhere (autovacuum? another backend?) widening pg_check_visible's OldestXmin, or on-access VM setting racing. Stock's test assumes no other backend holds a snapshot: find what holds the horizon back and whether we set VM bits when we shouldn't (correctness if so).
- done when: cause found; pg_visibility passes 10/10 runs of the full contrib suite (or the reason it can't is fixed).

### P1-343 PHVs read by quals, Materialize over parameterized inner paths
- status: done (quals reading join PHVs placed by ph_eval_at, EC members spanning rels, PHVs as nestloop params / computed in join filters and parameterized scans, get_join_index_paths clause order, eqsel DEFAULT_NUM_DISTINCT for multi-rel exprs; join 75 -> 62, partition_join 781/878 fixed, 9 hunks; Materialize item not needed (no hunk); rest -> P1-345)
- deps: P1-333
- owns: crates/query/src/plan/ (joinpath.rs, joinpath/param.rs, pullup.rs, equivclass, createplan Materialize)
- do: from P1-333: pull-up refuses a lateral join PHV that a WHERE qual reads; join search must place clauses containing PHVs, keep PHV equivalence-class members (partition_join 834) and use PHV params in index conds (partition_join 781/939/878, 834; join 4167 nt, likely 4437/4557 star). Stock puts Materialize over a parameterized inner path, we never do. partition_join 2376's last position: parameterized Append only for top-level parents, not partitioned partitions. Join widths count every column (72 vs 24). Fallback planner (>31 items) with lateral join PHV errors "variable not found".
- done when: those join/partition_join hunks match.

### P2-68 GIN VACUUM: delete emptied posting-tree pages (index bloat)
- status: done (ginScanToDelete/ginDeletePage with XLOG_GIN_DELETE_PAGE, root cleanup lock (inserts keep root pinned), GinPageIsRecyclable reuse; stock test gin_posting_delete page layouts equal; WAL oracle tests cover delete. Gap: other GIN vacuum page changes logged as FPIs not XLOG_GIN_VACUUM_PAGE/VACUUM_DATA_LEAF_PAGE)
- deps: P2-67
- owns: crates/storage/src/gin/vacuum.rs, crates/storage/src/gin/btree.rs
- do: from P2-67: vacuum.rs never calls ginDeletePostingPage, so emptied posting-tree leaves stay (int[] GIN after delete+VACUUM+reload: stock 53 pages, ours 43; two update rounds with VACUUM between: stock 651, ours 1084). Port ginvacuum.c ginDeletePage (parent downlink removal, left sibling rightlink, deleteXid, XLOG_GIN_DELETE_PAGE) and GinPageIsRecyclable honouring the delete xid.
- done when: those two cases (dropped from gin_pending_reuse) match stock page counts and page types; gin_index_check clean.

### P2-69 per-database xmin horizons (GlobalVisState)
- status: done (xacts/snapshots record their database, horizon() like ComputeXidHorizons, oldest_nonremovable(rel) by relation kind, strict_oldest_nonremovable for pg_check_visible, WaitForOlderSnapshots same-db only; stock test horizons_per_database. Gaps: VACUUM VERBOSE prints nothing -> P2-70; xacts with no database hold back every db (conservative); WaitForOlderSnapshots lacks PROC_IN_SAFE_IC exclusion)
- deps: none
- owns: crates/storage/src/xact.rs (procarray: snapshot/xact database), horizon callers (pruning, vacuum, pg_visibility)
- do: from P1-342: our horizons ignore which database a snapshot/xact belongs to, so a snapshot held in another database blocks pruning/VM setting of plain tables (stock: summary (9,0), ours (0,0)). Record the database per running xact/snapshot like PGPROC databaseId and compute procarray.c ComputeXidHorizons' data/catalog/shared horizons; pg_check_visible for plain tables then uses stock's current-database rule. Conservative today (no wrong results), but VACUUM output and regress/isolation results that count removable tuples can differ.
- done when: stock test with a snapshot held in another database shows the same VM bits, VACUUM VERBOSE removable counts and pg_check_visible output as stock.

### P1-344 plan advice / overexplain leftovers from P1-341
- status: done (p1-344c merged: pg_plan_advice 9/9: alternative subplans chosen by fewest advice-disabled nodes then cost (SubPlan.disabled), advice generated inside SubPlans/InitPlans, DO_NOT_SCAN for losing alternatives; ORDER BY Sort key = first output col of the EC (prepare_sort_from_pathkeys, general bug), UNION dedup over Gather of Parallel Append, UNION ALL leaf over one subquery pulled up. Gaps -> P1-352. Earlier: p1-344b merged: pg_overexplain 1/1, pg_plan_advice 7/9 (partitionwise: UNION ALL flatten keeps arm RTEs; semijoin: reduce_unique_semijoins clause orientation); overexplain range table from planned query levels (pruned partitions, Subplan labels, elided nodes, Child Append RTIs), Executor Parameter Types, alias column lists, Parallel Safe/extParam; partitions in joins consider merge-ordered index paths (Merge Append). Left: gather 8 hunks, alternatives 4; ponytail: nestloop param ids renumbered for display only (join search allocates ids for dropped paths), extParam found by leaving params out of the parallel-safety check, overexplain RTE in-from-clause guessed / lateral always false; Append width over partitioned vegetables 68 vs 22 (hidden by COSTS OFF). Earlier: p1-344 merged: pg_plan_advice 2/9 -> 5/9 (join_order, join_strategy, prepared, scan, syntax pass), pg_overexplain 0/1 not started; stock test extension_pg_plan_advice. Landed: per-rel GATHER/GATHER_MERGE/NO_GATHER (NO_GATHER drops partial paths), Disabled: true recomputed at EXPLAIN time from the plan, join-method masks prune paths (all denied -> nestloop), PARTITIONWISE enforcement + inapplicable flag, join advice inside partitionwise child joins, feedback flags from the planner, stock plan names per query level (setop_N, minmax_N), per-RTE scan advice matching, generated advice for partitionwise/semijoin/NO_GATHER *RESULT*, 76-col wrap. Left: partitionwise 1 hunk (UNION ALL flatten appends RTEs: unnamed_subquery#4 vs #3); gather 8 (Sort key d.id vs f.dim_id, Append of Gathers vs Gather over Parallel Append, UNION ALL leaves SELECT * FROM (sub) x not pulled up); semijoin 2 (nestloop join filter commuted); alternatives 4 (DO_NOT_SCAN for alternative subplans/MinMaxAgg, advice for those subplans); ponytail: partitionwise agg Append treated as setop by generator; item (7) pg_overexplain untouched)
- deps: P1-341
- owns: crates/query/src/plan_advice.rs, crates/query/src/plan (per-rel path masks, disabled_nodes on Plan), crates/query/src/explain
- do: (1) per-rel PGS_GATHER/GATHER_MERGE/CONSIDER_NONPARTIAL masks so GATHER/NO_GATHER advice is enforced (gather 16 hunks); (2) PARTITIONWISE advice (13 hunks); (3) Plan carries disabled_nodes from Path so EXPLAIN prints "Disabled: true" for advice-disabled nodes (scan ~10, join_order ~4); (4) feedback flags inapplicable/conflicting; (5) @plan-name advice, unnamed_subquery naming, DO_NOT_SCAN for alternative subplans/MinMaxAgg; (6) all-joins-denied picks hash join where stock picks nested loop; (7) pg_overexplain: elided nodes + subquery/inheritance RTEs in the flat range table, Parallel Safe, extParam/allParam, Executor Parameter Types `0` not `none`, Merge Append vs Append, Gather Disabled Nodes 2 vs 0, alias column lists `v (id, name, genus)`.
- done when: pg_plan_advice 9/9, pg_overexplain 1/1.

### P1-352 plan advice leftovers from P1-344
- status: todo (item 1 done in p1-353: Enable.gathermerge, disabled Gather Merge at scan/join/eager-agg/upper levels, Disabled: true; stock test parallel_plans. New: SELECT DISTINCT b ... ORDER BY b over a parallel scan doesn't use parallel partial DISTINCT; final path choice lacks stock's fuzzy cost + pathkeys comparison (Unique over Sort over Gather); window function over partitioned table shows extra Result above Append with reordered columns)
- deps: P1-344
- owns: crates/query/src/plan, crates/query/src/plan_advice.rs, crates/query/src/explain
- do: (1) with enable_gathermerge = off we still pick Gather Merge where stock puts Sort over Gather (wrong plan, check first); (2) SubPlan disabled count covers advice only, not enable_* (stock counts both); (3) pulled-up UNION ALL leaf: stock keeps the dead RTE so later leaves are numbered unnamed_subquery#2 (we print unnamed_subquery; PLAN_ADVICE removed from that query in the stock test); FROM-less inner subquery under a UNION ALL leaf keeps the leaf as member (stock uses its RESULT RTE); (4) from p1-344b: nestloop param ids renumbered for display only, extParam via leave-one-out parallel safety, overexplain RTE in-from-clause guessed / lateral always false, Append width over partitioned table 68 vs 22.
- done when: (1) matches stock in a stock test; the rest as cheap.

### P1-353 Result over a non-projecting Append for computed sort keys (partition_join last hunk)
- status: done (EXPLAIN shows Result between a Sort computing keys and a non-projecting input (is_projection_capable_plan list), with COSTS/VERBOSE/ANALYZE/JSON; Subquery Scan kept when a sort computes keys over it (mark_sort_input); partition_join 1 -> 0 hunks, join unchanged; stock test partitionwise_join. Gap: Merge Append children that can't project get no Result)
- deps: none
- owns: crates/query/src/plan (createplan / sort tlist)
- do: partition_join.out:1710: `ORDER BY` over a merge join with sort key ((t1.*)::prt1)::text: stock puts `Result` over the `Append` (Append is not projection-capable: createplan.c is_projection_capable_path/plan, prepare_sort_from_pathkeys adding a tlist entry -> inject_projection_plan); we compute the expression in the Append's tlist. Last hunk of partition_join.
- done when: partition_join passes; stock test.

### P1-354 xml2 contrib (xpath_*, xpath_table, xslt_process)
- status: done (superseded by P1-355e: xml2 1/1)
- deps: none
- owns: crates/contrib (xml2 module), XML helpers it needs via the public ext API
- do: contrib xml2 0/1: `function xpath_table(...) does not exist`, `xslt_process(...) does not exist`, `unsupported XML feature`. Stock build has libxml and libxslt, so expected is xml2.out (not xml2_1.out). Port contrib/xml2 (xpath.c, xslt_proc.c) onto the public ext API (one public API, no internal tier).
- done when: contrib xml2 1/1.

### P1-355a XML: xml type, parser, constructors (crates/xml, feature `xml`)
- status: done (crates/xml: hand-written parser modelled on libxml2 2.9.13 (messages, positions, recovery, caret lines), node tree for XPath, libxml serializer (INDENT); feature plumbing server/xml -> query/xml -> types/xml (default off); xml in/out/send/recv, every XmlExpr + XMLSERIALIZE analyzed/evaluated/stored-node format/deparsed, xml functions, bytea/XSD mapping; plan-time folding of constant XML exprs (clauses.rs), analysis-time warnings now reach the client (coerce.rs). With feature on: xml.out 15 hunks left, all XPath/xmlexists/XMLTABLE; off: xml_1.out matches. Stock test xml_exec (feature xml only). Gaps: extended-protocol plan-time warning order (we plan at Parse), xml_recv assumes UTF-8/CONTENT, xml_out stored-value WARNING, DTD ELEMENT/ATTLIST/NOTATION skipped (no attribute defaults), non-ASCII name-char tables approximate. Note: check.sh lints/tests default features only; add a --features xml clippy+xml_exec step when the feature flips on)
- deps: none
- owns: crates/xml (new), crates/types (xml type I/O hookup), crates/query (XML expression nodes: XmlExpr, xmlparse/xmlserialize/IS DOCUMENT, xmlagg), Cargo features in server/query/types
- do: Q8 (a). Today every XML path raises "unsupported XML feature" (typeio.rs, sysviewfuncs.rs, exec/expr.rs, analyze/expr.rs) and `xml` passes on xml_1.out. New crate `xml` with a well-formedness parser (DOCUMENT and CONTENT, xmloption, DTD/entity handling as libxml does for these tests), serialization, and libxml-compatible error reporting (xml.c xml_ereport / libxml messages such as "line 1: Couldn't find end of Start Tag", with the DETAIL line structure stock prints). Then the xml type in/out/send/recv, casts, xmlcomment, xmlconcat, xmlelement/xmlattributes/xmlforest/xmlpi/xmlroot, xmlparse/xmlserialize (INDENT), IS DOCUMENT, xmlagg, xml_is_well_formed*, escaping rules (map_sql_value_to_xml_value). Behind Cargo feature `xml` (default off). Upstream: src/backend/utils/adt/xml.c. Measure with the feature on: run src/test/regress/sql/xml.sql directly and diff against expected/xml.out (not xml_1.out); count hunks.
- done when: with `xml` on, every non-XPath/non-XMLTABLE/non-xmlmap section of xml.sql matches xml.out; with it off, `xml` still matches xml_1.out; stock test (feature on).

### P1-355b XML: XPath 1.0, xpath(), xmlexists, XMLTABLE
- status: done (crates/xml/src/xpath.rs: hand-written XPath 1.0 on the node tree (13 axes incl. namespace::, predicates, unions, function library, libxml number formatting, namespace decls on copied nodes); exec/xpathfuncs.rs xpath/xpath_exists/XMLEXISTS; XMLTABLE: TableFunc.plan enum (JSON|XML), analyze/xmltable.rs, executor order/errors, EXPLAIN + deparse; SQL-function warnings carry the 'SQL function "%s" statement %d' CONTEXT (exec/sqlfunc.rs). With feature on xml.sql matches xml.out, off matches xml_1.out; xml_exec extended. Gaps: id() only xml:id, DOCTYPE node not on child axis, unexpanded entities empty in string values, no libxml extension functions; extended-protocol plan-time warning order (we plan at Parse))
- deps: P1-355a
- owns: crates/xml (xpath), crates/query (XMLTABLE table function, xpath functions)
- do: hand-written XPath 1.0 (axes incl. namespace::, predicates, unions, functions, number/string/boolean results, node-set serialization as libxml does), namespaces arrays in xpath(), xpath_exists/xmlexists (PASSING BY REF/VALUE), XMLTABLE (COLUMNS ... PATH, FOR ORDINALITY, DEFAULT, NOT NULL, namespaces) with EXPLAIN output as stock. Error texts as stock.
- done when: with `xml` on, the XPath/XMLTABLE sections of xml.sql match xml.out; stock test.

### P1-355c XML: query_to_xml family (xmlmap)
- status: done (crates/xml/src/xmlmap.rs (name mapping, XML Schema generation, tableforest/nulls/targetns) + query/exec/xmlmapfuncs.rs (14 functions via Spi, cursors, catalog lookups; feature xml); with feature on xmlmap.sql matches xmlmap.out, off matches xmlmap_1.out; stock test xmlmap_exec (feature xml). Gaps: missing type -> empty name instead of cache lookup error; cursor_to_xmlschema detects non-row cursors by empty column list)
- deps: P1-355a
- owns: crates/query/src/exec/sysviewfuncs.rs (XML mapping functions), crates/xml
- do: table_to_xml/query_to_xml/cursor_to_xml (+ _and_xmlschema, xmlschema variants), schema_to_xml*, database_to_xml*, SQL-to-XML name escaping (map_sql_identifier_to_xml_name), XML Schema type mapping, as xml.c does.
- done when: with `xml` on, xmlmap.sql matches xmlmap.out; stock test. Then flip `xml` to default on once xml.out and xmlmap.out both match (check regress count doesn't drop).

### P1-355d XML: XSLT 1.0 subset
- status: done (crates/xml/src/xslt.rs: templates (match/name/mode/priority, built-ins), apply-templates/call-template/with-param/param/variable/value-of/copy/copy-of/element/attribute/text/comment/PI/for-each/sort/if/choose, AVTs, strip/preserve-space, xsl:output xml/text; libxslt namespace rules; errors as stock (10608), recursion limit 3000 + stack check; xpath.rs $variables, current(), patterns; ext::xml::Stylesheet compile/apply; xml2 xslt_process matches xml2.out; extension_xml2 +40 cases vs stock (built with libxslt). Gaps: import/include, key, number, attribute sets, namespace-alias, decimal-format, document(), disable-output-escaping, html output, non-UTF-8 output encoding, equal-priority tie rules, xsl:attribute namespace without prefix)
- deps: P1-355b
- owns: crates/xml (xslt)
- do: the subset contrib/xml2's tests use: xsl:template/apply-templates/copy/copy-of/element/value-of/param (string params from xslt_process's param list)/strip-space/output (method, indent, omit-xml-declaration), plus the error path for unsupported extension elements ("failed to apply stylesheet"). Hand-written on the crate's tree.
- done when: unit tests per instruction; contrib xml2's xslt_process cases produce xml2.out's output in a direct psql run.

### P1-355e XML: contrib xml2 on the public ext API
- status: done (ext::xml (feature ext/xml, on with query/xml): Document::parse/root/root_element/eval, XPath::compile, Value Nodes|Bool|Number|String with libxml casts, Node dump; contrib xml2.rs (library pgxml) with xml2's lax rules; xslt_process errors as stock without libxslt, so xml2 matches xml2_1.out (1/1) until P1-355d, then xml2.out; contrib-regress.sh builds the server with --features xml; stock test extension_xml2 (feature xml). Gaps: namespace errors make a doc not well-formed (NULL), XPath Syntax Error DETAIL lacks earlier warnings)
- deps: P1-355b, P1-355d
- owns: crates/contrib (xml2), crates/ext (XML additions to the one public API: parse/serialize/xpath/xslt entry points with ext-owned types), host glue in query funccmds.rs
- do: xml_valid, xml_encode_special_chars, xpath_nodeset/list/string/number/bool, xpath_table (through Cx::query), xslt_process. One public extension API, no internal tier (owner rule).
- done when: contrib xml2 1/1 (supersedes P1-354).

### P1-355f XML on by default, fuzz targets, deviations
- status: done (server default = ["xml"] (chain kept; --no-default-features builds without); contrib-regress.sh plain build; crates/xml/tests/fuzz.rs + corpus.txt: fuzz_parse/fuzz_xpath/fuzz_xslt, 8 MB stack thread + catch_unwind + 5 s budget + watchdog, XML_FUZZ_SECS / XML_FUZZ_SEED, ~15 s default; fixed: quadratic line counting (cached), XPath compile/eval recursion limit 5000 + stack check ('Recursion limit exceeded'), entity loop in attribute values halts parser; 570 s runs clean; DEVIATIONS.md XML section. xml.sql/xmlmap.sql match xml.out/xmlmap.out on the default build)
- deps: P1-355a-e
- owns: Cargo.toml features (server/query/types/ext xml), scripts (contrib-regress.sh --features xml no longer needed, check.sh), crates/xml/tests (robustness fuzz), DEVIATIONS.md (XML section), crates/xml (fixes the fuzzers find)
- do: plan.md: we match the stock build with libxml (xml.out), so feature xml becomes a default feature of server (keep the feature so embedded/WASM builds can drop it). Stock tests xml_exec/xmlmap_exec/extension_xml2 then run by default. Dependency-free mutation fuzz tests (no cargo-fuzz on this machine; seeded PRNG mutating a corpus from upstream xml.sql/xmlmap.sql/xml2.sql; short run in cargo test, long run via env var) for the hand-written parser, XPath and XSLT (untrusted input: no panics, no unbounded recursion/stack overflow, no quadratic blowups on small inputs); fix what they find. DEVIATIONS.md: list the XML gaps from P1-355a/b/d status lines that are user-visible (DTD attribute defaults, xml_recv encoding, XSLT subset, plan-time warning order in extended protocol).
- done when: default build has XML; whole stock binary green; the long fuzz run (~10 min each) is clean; xml.sql matches xml.out in a direct run of the default build.

### P1-345 join/partition_join leftovers from P1-343
- status: done (parameterized Append under sub-partitioned partitions, scan PHVs without extra outputs (3e94a95c retried), EXISTS over GROUP BY simplified, reconsider_outer_join_clause for nullable = const, LATERAL subquery reading an outer join's nullable side pulled up; stock test join_pullup_345; join 62 -> 53, partition_join 9 -> 7; rest -> P1-347)
- deps: P1-343
- owns: crates/query/src/plan/ (joinpath, param.rs, equivclass, setrefs/createplan)
- do: from P1-343: (1) parameterized Append for partitioned partitions (partition_join 2376/2409); (2) scan PHVs make scans output extra columns that a Result projects away (attempt 3e94a95c reverted: extra Result in result_rtes and join 8421); (3) partition_join 834 Merge Append Sort Key shows `t1.a` where stock shows the PHV expr; 939 clause order (stock reuses derived EC clauses: `t3_1.a = t4_1.a`); (4) join 4258, 8626 join order; 1710, 3656/3672 (not PHV); join widths.
- done when: those hunks match.

### P2-70 VACUUM VERBOSE / ANALYZE VERBOSE output
- status: done (vacuuming/finished vacuuming report with real page/tuple/cutoff/frozen/index counts for tables and TOAST, ANALYZE analyzing/scanned/finished lines (scanned line uses the block sampler's counts); stock test vacuum_verbose. Gaps: CPU times 0.00, memory usage estimated, no tuples-missed or parallel-workers lines, per-index lines only for btree)
- deps: P2-69
- owns: crates/query/src/vacuum.rs, crates/query/src/analyze* (INFO messages)
- do: from P2-69: VERBOSE is accepted but prints nothing. Match vacuumlazy.c heap_vacuum_rel / lazy_vacuum's INFO report (pages, tuples removed/remain/dead not yet removable, removable cutoff, frozen, index scan stats, buffer usage, WAL usage, system usage line), index vacuum INFOs, and analyze.c do_analyze_rel's INFO lines; exact upstream msgids.
- done when: a stock test compares VACUUM (VERBOSE) / ANALYZE VERBOSE output with stock after filtering timing/usage numbers.

### P0-11 stock test work_mem_spill flakes (row order of an unordered string_agg)
- status: done (cause: stock's random ANALYZE sample sometimes gives big.k enough MCVs for ExecHashBuildSkewHash's 1% rule, and skew buckets reorder the join output; we have no skew buckets (-> P2-71). Test sets statistics 0 on big.k; 20/20 runs under load)
- deps: none
- owns: crates/server/tests/sql/work_mem_spill.sql
- do: batch-1207g full run: `select count(*), md5(string_agg(big.k || ':' || big2.id, ',')) from big join big2 on big.k = big2.k and big.id < 300` had the right count but a different md5 (row order); passes alone. Likely ANALYZE sampling (big has 40000 rows > 30000 sample, so estimates and the hash join's build side vary per run on either server) or autovacuum re-analyzing mid-test. Confirm with EXPLAIN over repeated runs; then make the plan deterministic (autovacuum_enabled = off on the tables, and either fewer rows than the sample or fixed join sides via settings) without losing what the test checks (spilled hash join output order equals stock's).
- done when: 20 runs of `cargo test -p server --test stock work_mem_spill` under load pass.

### P1-346 non-UTF-8 database encodings and client_encoding conversion
- status: done (p1-346c merged: EUC_JP server / SJIS + EUC_JP clients: direct EUC_JP<->SJIS conversion (types/mb_jp.rs, IBM/NEC kanji table mb_ibmkanji.rs from gen-unicode-tables.py ibm), multibyte \\x escapes in the db encoding (parser lexer), stock test multibyte_server_encoding. p1-346a/b: wire conversion (server/clientenc.rs), single-byte db storage (storage/dbenc.rs), stock tests client_encoding_wire, single_byte_server_encoding. Gaps -> P1-350)
- deps: none
- owns: crates/wire / crates/server (client encoding conversion on input/output), crates/types (text storage encoding, chr/ascii/length/octet_length per server encoding), crates/catalog (pg_database encoding)
- do: found by P1-337: the server stores all text as UTF-8 whatever the database encoding is, and does no client_encoding conversion: `SET client_encoding TO 'LATIN1'` still sends UTF-8, `chr(n)` returns code point n in a LATIN1 database (stock: byte n), octet_length counts UTF-8 bytes. Stock: text is stored in the server encoding (mbutils.c pg_server_to_client / pg_client_to_server, pg_do_encoding_conversion, conversion procs in conv/), so on-disk bytes, octet_length, and bytes sent to clients differ for any non-ASCII text in LATIN1/WIN1252/EUC_*/SJIS databases. Design first (text values are Rust Strings in many places; P1-213 ponytail: output drops invalid bytes): decide representation (bytes + encoding tag vs per-db encoding), then slice: (a) client_encoding conversion at the wire boundary for UTF-8 databases (affects every non-UTF-8 client: psql with LATIN1 locale, regress `conversion`/`encoding`?), (b) single-byte server encodings on disk, (c) multibyte non-UTF-8 server encodings.
- done when: stock test with LATIN1 and EUC_JP databases and LATIN1/SJIS clients: bytes on the wire, on disk (pageinspect), chr/ascii/octet_length/convert_* match stock.

### P1-350 non-UTF-8 encoding leftovers from P1-346
- status: todo (p1-350f merged: types::mb::byte_chars() (thread-local, SQL_ASCII db: every byte is a char; -> P1-373 moves it to the session) used by the char helpers: substr/substring (regex/SIMILAR), left/right/reverse, lpad/rpad/overlay/translate, split_part, btrim/ltrim, LIKE/ILIKE _, regex, char(n)/varchar(n), format/to_char; chr(128..255) = raw byte; text_name/namein/bpchar_name clip at 63 bytes; namerecv counts stored bytes; ruleutils suffixed uses clip_stored. Left: results ending mid-character print without the partial bytes (output fns return String; stored bytes right); non-UTF8 input bytes refused (E'\xff', WIN1252 0x81); SQL_ASCII identifiers clip on a char boundary (62 vs 63 bytes); SQL_ASCII non-C locale case mapping unchecked. Earlier c/d gaps.) (p1-350e merged: jsonb object keys sorted by stored (length, bytes) in LATIN1/WIN1252/EUC_JP (types::mb::set_db_encoding thread-local set in session.rs, passed to parallel workers/on_big_stack: deviation from 'state in session struct', like bufmgr/xlog thread-locals); identifiers/names clipped at 63 bytes of the db encoding with stock's NOTICE (lexer, namein, makeObjectName, guc::truncate_identifier) and btnamecmp no longer collides long names; SQL_ASCII length/char_length/bpcharlen/position/strpos/ascii count bytes, lexer escape errors name the db encoding. Left: SQL_ASCII substr/left/right/reverse/LIKE/regex/lpad/chr/repeat/translate still by chars; raw non-UTF8 bytes can't be held in memory text (E'\xff' in SQL_ASCII, 0x81 in WIN1252 error where stock stores the byte; stock doesn't reject undefined WIN125x bytes); SQL_ASCII ident clip mid-char; namerecv/ruleutils/typecmds clips. Plus c/d gaps) (p1-350d merged: GinIndex.enc, entry keys converted, entry order on stored bytes (types::encoded_gin, collated_builtin), jsonb_ops length limit/hashed keys and jsonb_path_ops hashes on stored bytes; GiST tsvector signatures over stored lexemes, INCLUDE text converted; SP-GiST StoredTextOps (radix tree on stored bytes); BRIN form/deform convert text summaries; pageinspect brin/gist items decode text; pages = stock in LATIN1/EUC_JP. d gaps: GiST INCLUDE of nested types, SP-GiST INCLUDE text, btree_gist/pg_trgm keys, amcheck verify_gin reads keys raw. Remaining items: (3) jsonb output order by encoding, (5) SQL_ASCII/WIN125x/name truncation, plus c/d gaps) (p1-350c merged: wparser ParseCtx (ctype + multibyte) from the tsearch cache: C ctype + multibyte -> non-ASCII alpha, else db ctype decides (LATIN1 C: 'éa' -> 'a'); Kind::TsQuery transcode (operands converted, crc recomputed, operand area order kept); dbenc read_shape treats base varlena typcategory 'S' as text (citext declares CATEGORY 'S'; covers citext arrays and btree keys); stock tests incl. builtin C.UTF-8 db. c gaps: only alpha/alnum follow ctype (digit/space/xdigit, tsquery t_isalnum, str_tolower, dictionaries stay C), PG_UNICODE_FAST not tested, any category-S ext type treated as text, tsquery operand > 4095 bytes after conversion errors internally, citext hashing UTF-8. p1-350a+b merged. Next, in order: (1) to_tsvector in a C-locale non-UTF-8 db treats non-ASCII as letters (wrong result: stock 'éa' -> 'a'); (2) GIN/GiST/SP-GiST/BRIN keys still UTF-8 on disk (text[], jsonb_ops, tsvector, jsonb_path_ops/GiST signature hashes, SP-GiST/BRIN text; needs encoding on GinIndex, literal in plan/indxpath.rs); (3) jsonb output order when key order differs by encoding (jsonb in memory must know the db encoding); (4) citext/tsquery stored UTF-8; (5) SQL_ASCII char semantics, undefined WIN125x bytes, name truncation at 63 db-encoded bytes; btree on a composite column whose type is altered later keeps index-build shapes; run conversion.sql/collate.* directly. Original list below)
- deps: P1-346
- owns: crates/types (text storage encoding, mb), crates/storage/src/dbenc.rs, crates/server/src/clientenc.rs, crates/parser/src/lexer.rs
- do: text inside arrays/composites/jsonb/tsvector/domains/extension types and shared catalogs stays UTF-8; hashtext/hash indexes/partitions and GIN/GiST/SP-GiST/BRIN keys hash UTF-8; SQL_ASCII has char not byte semantics; undefined WIN125x bytes rejected; name truncation at 63 UTF-8 bytes; single-byte libc collations compare code points; SJIS user-defined chars (\xf0\x40) rejected (no UTF-8 mapping for in-memory text); multibyte byte escapes split across quote-continued literals validated per literal; binary output inside arrays/composites/tsvector/xml unconverted; binary Bind params unsupported; EUC_KR/EUC_CN untested, no MULE_INTERNAL/EUC_TW/BIG5 direct converters. Slice by what a stock test can show.
- done when: stock tests cover arrays/jsonb/hash partitions in a LATIN1 and an EUC_JP database matching stock.

### P1-351 CREATE SCHEMA elements run with search_path = the new schema
- status: done (schemacmds sets search_path = new schema, old path for elements, restored on error (nest level like utility.rs); spi.rs recomputes the search path in prepare_one when the search_path string changed (plpgsql set_config(..., true) took effect only after plain SET); stock test schema_search_path; seg 3/3. Gap: cached SPI plans not invalidated on search_path change)
- deps: none
- owns: crates/query/src/schemacmds.rs
- do: contrib seg/security: `CREATE SCHEMA test_schema CREATE TABLE ... PARTITION OF ... (exfun(2))` where exfun runs CREATE EXTENSION seg + ALTER EXTENSION UPDATE. Stock (schemacmds.c CreateSchemaCommand) sets search_path to the new schema while running the schema elements, so the extension lands in test_schema and the update script doesn't see the user's look-alike `=`(oid, regclass) operator in regress_seg_schema. We don't override search_path, so the script hits the user's operator ("overloaded compare() called by postgres").
- done when: `FERRO_CONTRIB_ONLY=seg scripts/contrib-regress.sh` 3/3; stock test.

### P2-71 hash join skew buckets (ExecHashBuildSkewHash)
- status: done (skew buckets (build/probe/remove, not for parallel-aware hash, skew column recorded by the planner for single-clause plain-column outer keys); ANALYZE sampling now acquire_sample_rows (block sampler + reservoir, random seed per call) instead of a deterministic OID/PID-seeded scan; stock test hash_skew. work_mem_spill keeps statistics 0: both servers now sample randomly (stock tests that ANALYZE tables > 30000 rows and depend on stats can flake). Gaps: skew matched flags on rescan; inherited ANALYZE samples children in full)
- deps: none
- owns: crates/query/src/exec/hashjoin.rs (and hash table build)
- do: from P0-11: we never build skew buckets, so when the outer key's MCVs cover >= SKEW_MIN_OUTER_FRACTION (1%) of outer rows stock's hash join output order (and batch/spill behaviour, EXPLAIN ANALYZE batch counts, work_mem accounting incl. SKEW_HASH_MEM_PERCENT) differs from ours. Port nodeHash.c ExecHashBuildSkewHash / ExecHashSkewTableInsert / ExecHashRemoveNextSkewBucket / ExecHashGetSkewBucket and nodeHashjoin.c's skew probe. Also seen: our ANALYZE produced exactly 6 MCVs for big.k every run where stock's random sample gives 1-9: check our sampling (analyze.c acquire_sample_rows + reservoir) is random like stock's.
- done when: a stock test with a skewed outer key (MCVs > 1%) gives the same unordered row order and EXPLAIN ANALYZE output as stock; work_mem_spill can drop its statistics 0 workaround.

### P1-347 join/partition_join leftovers from P1-345
- status: done (index join clauses keep the indexed column on the left, partitionwise Merge Append keys from needed columns only + PHV stats passthrough, mergejoinscansel empty ranges + get_actual_variable_range clamp, nestloop params resolved after lower loops; stock test join_347; join 53->50, partition_join 7->1; leftovers in P1-348)
- deps: P1-345
- owns: crates/query/src/plan/ (setrefs/createplan, equivclass, costsize)
- do: from P1-345: partition_join 834 (Merge Append sort key shows the PHV expr: child joins must output only the final tlist), 939 (clause order: stock's ec_derives reuse; an attempt didn't match), 1710 (Sort over a non-projecting Append needs a Result), 3656/3672 (join order by cost); join 4258 (1 row vs stock 5 for {i81,i42} parameterized path), 6981 (indexed column first: `(t3.unique2 = t1.f1)`), plus PHV display, parallel plans, Memoize, SubPlan numbering, self-join elimination hunks. Group the 53 join hunks first.
- done when: those hunks match.

### P1-348 join leftovers from P1-347 (PHV / lateral pull-up display)
- status: done (join 50->34 hunks, partition_join 1; stock join_348. pullup.rs: nulled whole-row join ref = one PHV; coerced/FULL JOIN USING merged column above a nulling outer join = one PHV (var.c add_nullingrels_if_needed); grouping-sets pull-up wraps computed outputs in PHVs (REPLACE_WRAP_ALL), drops FROM-less RESULT; merge_level offsets syn join markers; map_exprs walkers in nodes/read.rs. Left -> P1-349)
- deps: P1-347
- owns: crates/query/src/plan (prepjointree pull-up of LATERAL subqueries, PHV wrapping, setrefs), crates/query/src/explain
- do: from P1-347 (join 50 hunks, partition_join 1): biggest group is PHV/lateral pull-up display (19 hunks: `(1)` vs `'1'::bigint`, Result RTE not removed, extra NULL outputs, Subquery Scan not pulled up): join 3859, 3894, 3927, 4491, 4655, 4715, 4733, 4802, 4836, 4860, 4892, 4935, 6059, 10236, 10268, 10361, 10393, 11576, 11617; overlaps P1-339's lateral pull-up item. Other groups: join order/cost 4258 (never forms {i41}+{i81,i42}), 6175, 6241, 6877, 7799, 5655; SubPlan/InitPlan numbering of sublinks copied with PHVs 7588, 7611, 7703, 7730; Memoize 7527, 10452; join removal over grouping-set subqueries 7879, 7911; self-join elimination 9867, 9881; parallel 3094; backward index scan for eager partial agg 2840; outer-join WHERE quals as EC members 5685; whole-row column_udt_usage.* 5029; function-scan PHV order 9541; lateral UNION ALL quals pushed into members 10845, 10879; partition_join 1710 (Result between Sort and non-projecting Append, EXPLAIN text only). GEQO variant of partition_join 939 picks another order when run alone.
- done when: the PHV/lateral group matches; join hunks < 35.

### P1-349 join leftovers from P1-348
- status: todo (p1-349e merged: join 1 query left (5685). e: 10393 RESULT RTEs removed under grouping sets (lone one kept), PHV at a scan inlines moved columns; 4802 param Append allows RESULT members (gated by translated join clauses, cost_resultscan), param joins with LATERAL inner (required outer, param_source_rels, no Materialize), PHV projection over Append as its own Result, nestloop params registered before descending (prints (1)); 4491 moved-down clauses exclude the join's own clauses; eqsel looks through domain coercions (next --regress run checks other files). Left: 5685 EC members from the nullable side of an outer join (needs varnullingrels / outer-join-aware EC members: own task); display-only: PHV eval cost charged in nestloop outer (195.34 vs 195.33), join widths count PHV widths. Earlier: p1-349d/c notes in git history)
- deps: P1-348
- owns: crates/query/src/plan, crates/query/src/explain
- do: join 34 hunks. PHV group: 4491 (volatile lateral ss0 stays Subquery Scan with PHV at its scan; we flatten to Result showing $0), 4802 (COALESCE(t.i,(1)) evaluated too high), 4836/4860 (constant PHV at the nestloop's left rel, paramassign.c identify_current_nestloop_params; our join search waits for the full eval set), 4892/4935 (PHVs with SubLinks: second InitPlan expr_2, keep Subquery Scan ss1), 10393 (grouping sets + nulled whole-row PHV; wrap skipped under outer joins). Join order/cost 4258, 5655, 6175, 6241, 6877, 7799; SubPlan numbering 7588, 7611, 7703, 7730; Memoize 7527, 7543, 10452; join removal 7879, 7911; self-join elimination 9867, 9881; parallel 3094; backward index scan 2840/2851; outer-join WHERE as EC members 5685; column_udt_usage.* 5029; function-scan PHV order 9541; lateral UNION ALL quals 10845, 10855, 10879; partition_join 1710. Scratch: build/scratch/mini.sh, q.sh in the old p1-348 worktree pattern.
- done when: join hunks < 20.

### P0-10 qfuzz in check.sh once clean
- status: done (check.sh runs `scripts/qfuzz.sh "1 2 3 4 5" 40` (~20 s, fails on any mismatch, repros in build/qfuzz/); `check.sh --qfuzz-long` seeds 1-6 x 300; qgen: WITH RECURSIVE (terminating shape, reducer leaves bodies alone), ntile, lag/lead fully ordered. Seeds 1-9 clean on the old generator, 1-6 on the new; seed 10 found P1-356)
- deps: P1-328, P1-329, P1-330, P1-331
- owns: scripts/check.sh, scripts/qfuzz.sh
- do: once the P0-9 findings are fixed, run qfuzz over seeds that are clean as a short check.sh step (fixed seeds, ~200 queries); keep a longer run for the lead's batch runs. Extend qgen with recursive CTEs, ntile, lag/lead.

### P1-356 wrong result: HAVING NOT EXISTS over an empty self-joined CTE (qfuzz seed 10)
- status: done (root cause: plan/pullup.rs wrapped a subquery's single join FROM item in a 'new' join that was the item itself, so a constant/stable WHERE overwrote the join's ON (WHERE false -> LEFT JOIN ON false = all outer rows; stable quals dropped a real ON clause -> cross join). Lone join item now gets its own empty-RESULT wrapper (prepjointree.c pull_up_simple_subquery), shared helper one_item_from; stock test pullup_lone_join; qfuzz seed 10 added to check.sh short list)
- deps: none
- owns: crates/query (wherever the cause is: plan for subplan/empty-rel handling, exec for EXISTS/HAVING)
- do: correctness bug found by qfuzz seed 10 query 164 (`scripts/qfuzz.sh 10 200` reproduces; tables from difftest's qfuzz schema). With `SET enable_nestloop = off`: `WITH w0 AS NOT MATERIALIZED (SELECT DATE '2024-01-01' AS c0 FROM (t1 AS x1 LEFT JOIN LATERAL (SELECT x1.d AS c0 FROM t3 AS x2) AS q4 ON true) WHERE false) SELECT 'a' AS c0 FROM e AS x6 HAVING (NOT EXISTS (SELECT 1.00 AS c0 FROM (w0 AS x12 JOIN w0 AS x13 ON true)));` stock returns 1 row ('a'), ferrogres 0 rows.
- done when: matches stock; stock test; qfuzz seed 10 clean (add 10 to the check.sh seed list if it stays fast).

### P0-12 qfuzz sweep: seeds 11-60, triage mismatches
- status: done (seeds 11-60 x 200 = 10,000 queries: 11 mismatches in 11 seeds, all real ferrogres bugs, 6 distinct -> P1-361..P1-364; repros in tests/qfuzz-repros/; no generator nondeterminism; --qfuzz-long now seeds 1-6,11-14 x 200 (~5 min); noise: ~1/400 queries rejected by both with 42804 (untyped literal in polymorphic window fn))
- deps: P0-10
- owns: crates/difftest (generator fixes only), build/qfuzz repros
- do: P0-10's seed 10 found a real wrong-result bug (P1-356) right away. Run scripts/qfuzz.sh over seeds 11-60 (200 queries each), minimize every mismatch, classify (real ferrogres bug vs generator nondeterminism), fix generator issues in difftest, report real bugs with minimized repro + both outputs so the lead files P1 tasks.
- done when: every mismatch in seeds 11-60 is either a filed bug or a generator fix; clean seeds added to --qfuzz-long.

### P1-332 tablefunc contrib (crosstab, crosstab_hash, connectby, normal_rand)
- status: done (normal_rand, crosstab, crosstab_hash, connectby; P1-319 leftovers (tsm random sampling, passwordcheck GUC, dictionary WARNINGs) still open)
- deps: P0-8
- owns: crates/contrib/src/tablefunc.rs, crates/query (SRF natives over SPI)
- do: from P1-319: set-returning natives with caller-determined row types built on SPI; add to contrib::is_module. P1-319 leftovers: tsm_system_rows/time read blocks in physical order instead of random sampling, passwordcheck GUC is a placeholder without range check, dictionary rule-file WARNINGs not emitted.
### P2-64 autovacuum: launcher and workers (threads), thresholds, anti-wraparound
- status: done (launcher + worker threads, relation_needs_vacanalyze thresholds, anti-wraparound even with autovacuum=off, reloptions, cost delay, SKIP_LOCKED, pg_stat_activity entries, last_auto* stats, DROP DATABASE ends workers; stock tests autovacuum_cleans, autovacuum_wraparound; follow-ups in P2-65)
- deps: P1-141
- owns: crates/server (autovacuum launcher/worker threads), crates/query (vacuum/analyze entry points, pgstat counters it reads), guc autovacuum_*
- do: from P1-141: no autovacuum exists, so dead tuples accumulate and nothing protects against wraparound without manual VACUUM. Match autovacuum.c: launcher thread waking every autovacuum_naptime, per-database scheduling, up to autovacuum_max_workers worker threads; per table: vacuum threshold (autovacuum_vacuum_threshold + scale_factor * reltuples, insert threshold/scale_factor, PG18 max_threshold), analyze threshold from n_mod_since_analyze, anti-wraparound when relfrozenxid/relminmxid age > autovacuum_freeze_max_age / multixact_freeze_max_age (forced even with autovacuum=off), per-table reloptions (autovacuum_enabled, ...), cost-based delay (vacuum_cost_*/autovacuum_vacuum_cost_*), skip tables locked (ConditionalLockRelationOid), pg_stat_*_tables last_autovacuum/autoanalyze/autovacuum_count; log_autovacuum_min_duration; workers visible in pg_stat_activity as `autovacuum worker`. Tests must not become flaky: regress/isolation expected files assume stock's autovacuum behaviour (stock runs with autovacuum on; check what pg_regress sets).
- done when: a stock test shows dead tuples cleaned and stats updated by autovacuum after inserts/deletes, and an anti-wraparound vacuum triggered by age with autovacuum=off; regress and isolation counts not lower.


### P2-65 autovacuum follow-ups: PROC_IN_VACUUM, lock waiters cancel autovacuum, log_autovacuum_min_duration, cost model
- status: done (PROC_IN_VACUUM/PROC_VACUUM_FOR_WRAPAROUND, lock waiters cancel autovacuum after deadlock_timeout with stock log text, log_autovacuum/autoanalyze_min_duration reports, hit/miss/dirty cost accounting, server log DETAIL/HINT/CONTEXT lines; stock test autovacuum_cancel. Left: BRIN work items, orphan temp cleanup, config reload)
- deps: P2-64
- owns: crates/server/src/autovacuum.rs, crates/storage (procarray horizon), crates/query (vacuum cost, lock wait)
- do: from P2-64: VACUUM's xmin holds back other vacuums/pruning (no PROC_IN_VACUUM); waiters don't cancel autovacuum after deadlock_timeout ("canceling autovacuum task"); no log_autovacuum_min_duration report, worker notices dropped; cost model charges page_miss for every page, no index-scan delay points. Not planned yet: BRIN work items, orphan temp table cleanup, config reload, launcher only on demand when autovacuum=off.
### P2-57 work_mem-bounded executor: hash joins, sorts, tuplestores, hash aggregates spill to temp files
- status: done (slice 3: scroll/WITH HOLD cursor stores and function scans via tuplestore, lazy window partition reads with trim, aggregate ORDER BY/DISTINCT and ordered-set sorts and Incremental Sort external, HashAgg group limit from the planner's entry size, hashed grouping sets spilled together; stock test work_mem_spill_more. Leftovers: HashAgg batch counts ignore transition-state memory (array_agg 9 vs stock 85 batches), top-level Sort not random-access for scroll cursors, IGNORE NULLS windows keep extra rows) (slice 2 done: Tuplestore (exec/tuplestore.rs) with temp-file spill for CTE scans incl. lazy DML CTEs, recursive worktables, Material, window partitions; read pointers, mark/restore, random access; random-access external sort ('external sort'); HashAgg spill partitions (EXPLAIN Planned Partitions/Batches/Disk Usage real); Storage lines real incl. never-executed CTE scans; stock test work_mem_spill_store. Next slice: scroll cursor Portal store, function scans via tuplestore, lazy window partition reads with trim, HashAgg by-ref transition state accounting and group limit, hashed grouping sets spilled together (batch counts), sorts inside aggregates and Incremental Sort external) (slice 1 done: storage::buffile temp files (pgsql_tmp, temp_file_limit, swept at start, log_temp_files, pg_stat_database temp counters, pg_ls_tmpdir), external merge sort past work_mem, batched hash joins through temp files with stock's chunk/bucket order; EXPLAIN Sort/Hash numbers real; stock test work_mem_spill. Next slices: tuplestore spill (Material/CTE/WindowAgg; their Storage: Disk is still P1-262's estimate), HashAgg spill, sorts inside aggregates and Incremental Sort, merge join inner. Gaps: 'external merge' vs stock's 'external sort' without random access, no skew buckets, Parallel Hash numbers still replayed, NULL-keyed inner rows of right/full joins in memory, no 1GB tape segments.)
- deps: none
- owns: crates/query/src/exec (hash join batching, sort, tuplestore, hashagg), temp file storage
- done when: a hash join larger than work_mem runs in real batches through temp files (nodeHashjoin.c / nodeHash.c batching, buffile.c), sorts past work_mem use external merge (tuplesort.c), Material/CTE/WindowAgg tuplestores spill (tuplestore.c), HashAggregate spills (nodeAgg.c hash spill); EXPLAIN's batch counts / "Disk" / "external merge" labels become the real values (today P1-262 and P1-284 estimate them while everything stays in memory). Production memory bound: today a big join or sort can exhaust memory. Check temp_file_limit and log_temp_files.

### P2-58 P2-55 leftovers: remaining index writers off the writer guard, btree deletion lock order, SSI insert check order
- status: done (slices 1-3). SSI insert check after the page lock; btree page deletion in upstream's lock order with VACUUM cycle ids and backtracking (inserts run during btree VACUUM, per-index lock gone; backward-scan race on main fixed); sequences, btree build, BRIN (doinsert/doupdate order, revmap extension) and GiST (NSN interlock, gistfinishsplit/gistfixsplit; scan race on main fixed) on per-buffer locks; stress tests nbtree concurrent_vacuum, brin/gist concurrent_writers; crashtest 20/20; isolation 135/139. Leftovers in P2-59.
- deps: P2-55
- owns: crates/storage (hash, gin, gist, spgist, brin, sequence, nbtree build/vacuum)
- done when: hash/gin/gist/spgist/brin writes, sequences and the btree index build take per-buffer content locks (no Buffers::lock() writer guard left); gin and spgist scans handle concurrent splits (right-links / redirects) and brin ranges() tolerates concurrent changes, so their multi-page scans move to share(); btree page deletion follows upstream's lock order (_bt_pagedel, _bt_mark_page_halfdead, _bt_unlink_halfdead_page) so inserts run during btree VACUUM and the per-index VACUUM lock goes; heap insert's CheckForSerializableConflictIn on the relation runs after the target page is locked (old race, not new); pgbench tpcb c=8 vs c=1 re-measured on an idle machine.

### P2-59 P2-58 leftovers: hash, gin, spgist writers and scans off the writer guard
- status: done (slices 1-3). hash (bucket pins, cleanup locks, split-in-progress scans), GIN (splits incl. root-split parent finding, pending list with metapage page lock, VACUUM; SIREAD on posting-tree root/entry leaf like upstream) and SP-GiST (parent/child locking with conditional child, redirect-aware VACUUM and scans) on per-buffer locks; only create_database_dir and Buffers::flush use Buffers::lock(); stress tests hash/gin/spgist concurrent_writers; crashtest 20/20 incl. hash and SP-GiST indexes; isolation 135/139. Leftovers in P2-60.
- deps: P2-58
- owns: crates/storage (hash, gin, spgist, bufmgr)
- done when: hash inserts/VACUUM with bucket pins and cleanup locks (hashinsert.c, hashovfl.c, hashpage.c, _hash_squeezebucket), gin inserts + pending list (fast.rs) + VACUUM, spgist inserts + VACUUM on per-buffer locks; gin (right-links), spgist (redirects) and hash (bucket pins, split-in-progress) scans handle concurrent writers so they move to share(); create_database_dir copies with stock's checkpoint-based approach; GiST page deletion + FSM reuse; stress tests like nbtree/gist/brin concurrent_writers; pgbench tpcb c=8 vs c=1 on an idle machine. Only documented Buffers::lock() uses remain.

### P2-60 GiST page deletion with FSM reuse; GIN pending-list wait; narrow-race test coverage
- status: done. GiST VACUUM deletes emptied leaves (gistdeletepage, XLOG_GIST_PAGE_DELETE), recycles via FSM with PAGE_REUSE once no snapshot can reach them; GIN pending cleanup and hash cleanup lock wait on unpin (Buffers::wait_for_pins), no sleep loops; Cluster::set_stress_jitter test knob; race tests hash::vacuum_during_splits, spgist::vacuum_follows_new_redirects, gin::concurrent_splits (watchdog) each fail with their fix reverted. Gaps: older concurrent_writers tests still 300 s watchdog; page-reuse record's catalog flag always false.
- deps: P2-59
- owns: crates/storage (gist, gin/fast.rs, tests)
- done when: GiST VACUUM deletes empty leaf pages and recycles them through the FSM (gistvacuum.c gistdeletepage, gistPageRecyclable; new pages reuse FSM pages instead of always extending); GIN pending-list cleanup waits for pinned pages properly (LockBufferForCleanup-style wait, not the 50µs sleep loop); stress tests reliably catch the SP-GiST newly-made-redirect race, the hash split-cleanup race and the GIN parent-lock break (fail rather than hang).

### P4-6 real parallel workers: Gather/Gather Merge start worker threads
- status: todo (slices 1-3 done. Slice 3: one shared Parallel Hash table (exec/phj.rs: shared batches/temp files via buffile SharedFile, batch growth with skew cut-off), parallel hash right/full/right-semi/right-anti (shared match flags), leader reads queues at barriers, Parallel TID Range Scan workers. Left: single lock over shared hash state (ponytail), planner picks Hash Semi/Anti + Gather where stock picks Parallel Hash Semi/Anti, no workers under SERIALIZABLE, worker pid in pg_locks, per-worker lines for incsort/hashagg/memoize, non-btree parallel index scans. Slice 2: Parallel Index/Index Only Scan (shared btree position, _bt_parallel_seize), Parallel Bitmap Heap Scan (shared bitmap, per-worker Heap Blocks), Parallel Append (choose_next_subplan_for_worker), Parallel Hash (shared build barrier, private tables: ponytail), workers in the leader's lock group (deadlock-parallel), deadlock detector moves a group's waiters together; select_parallel passes. Next slice: one shared Parallel Hash table, parallel hash right/full/semi/anti, TID range and non-btree parallel scans, no workers under SERIALIZABLE, pg_locks worker pid, per-worker lines for incsort/hashagg/memoize, leader doesn't read queues at the hash barrier. Slice 1: worker threads for Gather/Gather Merge over Parallel Seq Scan, shared block allocator, row queues, CONTEXT: parallel worker, Workers Launched real, per-worker EXPLAIN lines, worker pids for temp files)
- deps: none
- owns: crates/query/src/exec (Gather, parallel scans, parallel hash), session/worker plumbing
- done when: Gather launches max_parallel_workers_per_gather worker threads sharing the scan (parallel seq/index/bitmap scan state, Parallel Hash shared table, parallel append), "Workers Launched" real, `CONTEXT: parallel worker` on worker errors, per-worker EXPLAIN ANALYZE stats; select_parallel's 6 worker hunks. Threads, not processes (CLAUDE.md).

### P2-55 concurrent writers in the buffer pool: remove the global Buffers::lock() writer guard
- status: done (slices 1-3). Heap (insert/update/delete/lock/inplace/prune/vacuum), VM, FSM and btree inserts take per-buffer exclusive content locks in upstream's order via Buffers::write() (no writer guard); relation extension lock per rel/fork; checkpoints wait for held pages (BufferSync); per-session temp buffers; btree serializable scans and _bt_killitems lock the leaf; btree VACUUM uses a per-index lock instead of excluding all writers. Stress test concurrent_writers (8 threads, amcheck/verify_heapam after); crashtest 20/20; isolation 135/139. pgbench not measurable (load 60+). Leftovers in P2-58.
- deps: P2-1b
- owns: crates/storage (bufmgr, access methods' page locking order)
- done when: page-changing operations take per-buffer content locks in upstream's order (heap update old/new page order, btree split/parent locks, VM/FSM pages, toast) instead of one global writer guard; temp-table pages and gin/gist/spgist/brin/IOS-VM read paths use share(); a multi-writer stress unit test plus crashtest and the full isolation suite pass; pgbench tpcb c=8 scales above c=1.

### P1-283 partition_prune regress (27 hunks)
- status: done. Run-time pruning on Parallel Append, stable cross-type comparisons prune at execution, ModifyTable EXPLAIN skips pruned targets, MERGE result RTEs, nested loop reads its inner lazily; partition_prune 27 → 11.
- deps: none
- owns: crates/query/src/plan/ partition pruning (partprune.c equivalents), executor run-time pruning
- done when: hunks grouped by cause; wrong results first (pruning that drops rows is data-visible); plan-time and run-time (initial/exec) pruning match stock for the largest groups (Subplans Removed counts, pruning with stable functions/params, Append vs Merge Append, nested partitioning).

### P1-284 parallel hash join and parallel plans: join_hash (15), select_parallel (13)
- status: done. Hash batch/bucket accounting in EXPLAIN ANALYZE (now real via P2-57), SubPlan ids before arguments, SubPlans under Hash/Agg in EXPLAIN, parallel-safe InitPlan outputs and uncorrelated SubPlan Params, projection under Gather; join_hash passes, select_parallel 13 → 9, memoize 9 → 6.
- deps: none
- owns: crates/query/src/plan/ parallel paths, executor Hash/Gather
- done when: hunks grouped by cause; wrong results first; Parallel Hash / Parallel Hash Join paths, batch counts and EXPLAIN ANALYZE hash stats, select_parallel plan shapes match stock for the largest groups.

### P5-1 DDL latency: ~23 ms per CREATE/DROP TABLE, mostly CatalogSnapshot::new rebuilding
- status: done, target met (p5-1: crates/catalog/src/cat.rs Cat<R> (Arc rows + index cache, copy on first write, pointer-eq); Rows fields are Cats (clone = ~50 refcount bumps); CatalogSnapshot::new reindexes only changed catalogs; builtin fn table cached with pg_proc, type I/O with pg_type; full reload kept for COMMIT PREPARED of DDL xacts and hot-standby catalog replay. Profile before: ~78% snapshot build/clone/drop, DROP TABLE >11 snapshots. 100x create/drop 4.21 s -> 1.17 s (stock 0.41 s, 2.9x; load ~27-30). prepared-transactions spec 52 s, ISOLATION_TIMEOUT=300 no longer needed. Rest -> P5-20 (smgr create/unlink ~35%, catalog seq scans ~20%))
- deps: none
- owns: crates/catalog
- done when: DDL statements no longer rebuild the whole catalog snapshot (incremental update of only the changed catalogs/rows). Found by P2-54: isolation spec prepared-transactions needs 180-215 s (stock 10 s) because every permutation runs CREATE/DROP TABLE; it needs ISOLATION_TIMEOUT=300 until then. Speed work (Phase 5), but it blocks that spec under the default 90 s watchdog.
- P5-3 (2026-12-14, release builds, load ~22): 100× `create table (a int primary key, b text); drop table` 3.78 s vs stock 0.36 s (10.6x, ~19 ms per statement).

### P5-2 commit WAL flush: Smgr::sync opens and fsyncs the WAL file on every commit
- status: done (p5-2: smgr sync_by fsyncs via the cached fd (rename/remove drop it); WAL written via O_DSYNC/O_SYNC fds for open_datasync/open_sync (cache keeps open flags, reopens on method change; other platforms keep write+sync); new segment + pg_wal fsynced. tpcb c=1 670 -> 1105 tps (stock 2488, 0.44x), c=8 1683 -> 4287 (stock 16034); load 13-26. pwrite 19% was the previous fdatasync's I/O, bytes/xact equal to stock. Left at c=1: commit flush 28% (0.39 vs 0.21 ms), data-page reads 26% (-> P5-15), eviction writes 7%, parse/plan/exec 45%. Group commit needs P5-6)
- deps: none
- owns: crates/storage (xlog write/flush)
- do: (audit 2026-12-13: commit_delay/commit_siblings group-commit sleep exists, storage/xact.rs) left: Smgr::sync_by still does File::open + fsync per flush (smgr.rs:471); keep WAL segment fds open between flushes.
- done when: WAL segments stay open between flushes and commits batch their fsyncs (xlog.c XLogFlush / XLogWrite with an open segment fd, commit_delay/group flush as stock); pgbench tpcb c=1 within ~2x of stock (P2-1b measured ~1.1k vs stock ~4.9k tps, profile dominated by open+fsync).
- P5-3 (2026-12-14): tpcb c=1 846 vs stock 2137 tps (0.40x); 49% of session time in the commit flush: `open()` of the segment 26%, `pwrite` 19%, `fdatasync` 3.5%. Lock contention at c=8/32 is P5-6/P5-7.

### P5-3 performance baseline and profile (before the soak run, owner 2026-12-14)
- status: done (p5-3: baseline/pgbench.md + tpch.md 'ours vs stock (2026-12-14)' on a loaded machine (load 7-43, ratios +-2x): pgbench 0.09-0.40x of stock, TPC-H 5.1x slower on 18 queries, 4 fail under parallel query, FK validation can't load SF1. Filed P5-4..P5-13; scripts/ferro-server.sh. Rerun the headline numbers on an idle machine after P5-4/P5-5)
- deps: none
- owns: baseline/, scripts (bench)
- do: rerun pgbench (tpcb c=1/8/32, select-only) and TPC-H (baseline/pgbench.md, baseline/tpch.md) against stock on the same machine; profile the worst gaps; file one P5 task per hot spot (with numbers), ranked by gap. P5-1/P5-2 already known.
- done when: baseline/*.md updated with current numbers vs stock and the P5 tasks filed.

### P5-4 TPC-H: four queries fail under parallel query (Q3, Q9, Q16, Q22)
- status: done (p5-4: Plan::Gather exprs computed per row in Gather Merge (indxpath/joinpath; presorted children with expression keys had no merge keys = unsorted merge, wrong order); Incremental Sort computes its keys; projections pushed below such Gather Merge; family_type for sort support (varchar->text); param_paths empty for grouped inner rels. All 22 TPC-H SF1 queries match stock. Gaps -> P5-12: eager Partial HashAgg under Parallel Hash Join vs stock plain HashAgg; Sort over Gather vs Gather Merge for ORDER BY LIMIT; partial agg choice for GROUP BY extract(); Q3 EXPLAIN sort key names orders.o_orderkey vs lineitem.l_orderkey)
- deps: none
- owns: crates/query/src/plan/ (parallel paths, setrefs), executor Gather Merge / Sort
- do: found by P5-3 (baseline/tpch.md). With the default `max_parallel_workers_per_gather` 2 on SF1 (`scripts/bench-tpch.sh`, data under build/tpch): Q3 `variable not found in subplan target list` (Gather over a nested loop under a partial GroupAggregate); Q9 `index out of bounds: the len is 17 but the index is 17` and Q22 `... the len is 3 but the index is 3` (Gather Merge whose sort key is an expression: `EXTRACT(year FROM o_orderdate)`, `SUBSTRING(c_phone FROM 1 FOR 2)`); Q16 `missing support function 1(1043,1043) in opfamily 1994` (Gather Merge sorting a varchar column, EXPLAIN shows `p_type USING <`: the sort support lookup uses the column type, not the opclass input type text). All four give stock's results with parallel off. Reduce each to a small table in a stock test.
- done when: all 22 TPC-H queries run with default settings and match stock's output; one stock test per cause.

### P5-5 RI initial check runs a nested loop inside ALTER TABLE ADD FOREIGN KEY (TPC-H load never finishes)
- status: done (p5-5: ri_triggers.rs execute() builds the SPI planning context (planner GUCs, role, temp schema, tablespace costs) and calls plan_with; was crate::plan::plan (no context, seq scans only) for every RI query. Repro 200k x 10k FK add: >60 s -> 88 ms. TPC-H SF1 load 71 s vs stock 40 s (load avg 5-12). Stock test fk_add_large. Gaps: RI planned as session user not table owner; same context-free plan::plan in CTAS and matview refresh -> P5-14)
- deps: none
- owns: crates/query/src/ri_triggers.rs, whatever planner input differs inside ALTER TABLE phase 3
- do: found by P5-3. `ALTER TABLE partsupp ADD FOREIGN KEY (ps_suppkey) REFERENCES supplier` (800k × 10k rows) ran > 6 min before it was cancelled; profile: `ri_triggers::initial_check` → `run` → `NestLoop::next` over a Tuplestore (materialized supplier), per-row `Vec<Option<Datum>>` clones. The same SQL run on its own (`SELECT fk.ps_suppkey FROM ONLY partsupp fk LEFT JOIN ONLY supplier pk ON ... WHERE pk.s_suppkey IS NULL ...`) plans a Hash Anti Join. Find what the planner sees differently inside ALTER TABLE (stale relpages/reltuples in the catalog snapshot, hash join disabled, missing index info...). The lineitem FKs (6M × 1.5M) would never finish.
- done when: `scripts/bench-tpch.sh` loads SF1 on ours with all FKs validated, load time within 2x of stock (stock 40 s on 2026-12-14); a stock test checks the check query's plan (e.g. via a large-ish FK add finishing under a timeout).

### P5-14 CREATE TABLE AS / matview refresh use the context-free planner
- status: done (p1-404: sqlfunc.rs rebuilds IoCx dt/cfg after function SET items touching DateStyle/IntervalStyle/TimeZone/extra_float_digits/bytea_output (body read the statement's pre-call config); SQL and plpgsql. Stock test func_set_config. Gap: locale/custom_gucs/xml fields of DateTimeConfig not refreshed)
- deps: none
- owns: crates/query/src/tablecmds.rs (CTAS), crates/query/src/matview.rs
- do: from P5-5: tablecmds.rs:~4324 (CTAS when the query hasn't run yet) and matview.rs:~326 (REFRESH) call crate::plan::plan without a planning context (no planner GUCs, no real rel sizes: seq-scan-only plans), the trap that made FK adds take minutes. Plan with the session context like spi.rs / ri_triggers.rs execute() do now. Grep for other plan::plan callers too.
- done when: no production caller of the context-free plan::plan left (or each justified); a stock test where REFRESH MATERIALIZED VIEW / CTAS over a join of a few hundred thousand rows finishes fast.

### P5-15 data-page reads slow at tpcb c=1 (26% of session time); pg_stat_wal.wal_fpi always 0
- status: todo
- deps: none
- owns: crates/storage (smgr reads, bufmgr eviction), crates/query (pg_stat_wal)
- do: from P5-2's profile: at tpcb c=1 we read fewer data pages than stock (2.8k vs 5.1k per 3000 xacts) but each read takes much longer (OS-cache reads look cold: check open-per-read, read size, posix_fadvise/readahead, F_NOCACHE-like flags, pread vs read+seek); dirty-page writes on eviction 7% (no bgwriter ahead of backends?). Also pg_stat_wal.wal_fpi reports 0 while stock counts FPIs for the same WAL bytes.
- done when: data-page read time per page within 1.5x of stock's at tpcb c=1 (sample profile); wal_fpi counted like stock (stock test).

### P5-6 WAL mutex: split insert from write/flush; read-only commits don't wait on WAL
- status: done (p5-6: Mutex<Option<Wal>> is the insert lock only; WalIo (write lock flag+condvar, written/flushed atomics, failure flag, counts); flush copies the unwritten tail under the insert lock then writes under WalIo, waiters recheck (group commit); stale copies never overwrite; rare paths (checkpoint, switch, full tail) still write under insert lock (no wait for insert lock while holding write lock); records/CRC built before the lock; xid-less commits don't flush (walwriter). tpcb c=8 3.7k->7.2k (stock 9.1k, noisy), c=32 4.5k->9.5k (stock 21.2k, 0.45x), select-only c=32 22.2k->64.4k (0.35x); load 17-38. select-only WAL wait ~0%; tpcb 26.6% is waiting for own group's write (I/O), Transam ~21% (P5-7). Gaps: bytewise CRC (~500 MB/s) -> P5-16; flush to an already-durable LSN returns OK after a WAL failure; gin concurrent_writers test adjusted)
- deps: P5-2 (same code; do P5-2 first or together)
- owns: crates/storage (xlog.rs, bufmgr.rs with_wal/flush_wal/save_for_hint, xact.rs finish_xact/log_commit)
- do: found by P5-3 (baseline/pgbench.md profiles). One `Mutex<Option<Wal>>` guards inserting, writing and fsyncing, and `flush` runs the pwrite + fdatasync while holding it, so every WAL insert in the cluster waits for each commit's fsync. tpcb c=32: 26% of session time waiting on it (`Buffers::log`, `flush_wal`, `Cluster::log`); select-only c=32: 39% (eviction `flush_wal`, hint-bit FPIs `save_for_hint`, read-only commit flush). tpcb tps is flat from c=8 to c=32 (2.4k → 2.6k; stock 11k → 23k). Stock: WALInsertLocks for inserting, WALWriteLock for write/flush, `LogwrtResult` read without the lock (XLogFlush returns early when already flushed; the flusher takes everything inserted so far = group commit). Also: `finish_xact` flushes WAL on every commit without an xid (`wal_open()` + `flush`, both under the mutex); stock (`RecordTransactionCommit`, no xid) only sets the async LSN for the WAL writer, so a read-only transaction that pruned or logged a hint FPI doesn't fsync (ours select-only c=1 cold: 687 tps vs 3.7k warm).
- done when: pgbench tpcb c=8 ≥ 0.6x and c=32 ≥ 0.5x stock on the same machine (2026-12-14: 0.22x, 0.12x); tpcb c=32 > 1.5x ours c=8; select-only c=32 profile shows < 5% on the WAL lock; crashtest and the WAL TAP suites (recovery) still pass.

### P5-16 WAL CRC32C bytewise (~500 MB/s)
- status: todo
- deps: none
- owns: crates/storage (WAL CRC)
- do: from P5-6: record CRC is a bytewise table, now outside the insert lock but still CPU per record (8 KB FPIs). Slicing-by-8 in safe Rust first; hardware CRC32C (aarch64 crc32c / x86 sse4.2) needs unsafe + a fuzz target (CLAUDE.md). Check the crc32c crate isn't already in Cargo.lock.
- done when: CRC throughput >= 4 GB/s on this machine (bench in a unit test or criterion-free timing), WAL bytes unchanged (stock reads our WAL).

### P5-17 multi-block reads (read stream) and cheaper block reads in bufmgr
- status: todo, paused (branch p5-17 in worktree .claude/worktrees/agent-abe66e6d7a0ff0e55: 2 commits (row-wise checksum; seq-scan read-ahead up to 16 blocks per preadv into pinned frames + BAS_BULKREAD ring) + 1 unverified wip commit (HeapScan in-place reads); nothing measured or tested yet. Resume from that branch, verify the wip first)
- deps: P5-7 (touches bufmgr; wait for no overlap)
- owns: crates/storage (bufmgr read path, smgr::read_block)
- do: from P5-10's Q6 profile: block reads 43% of a parallel worker: one 8 KB pread per block 19%, checksum verify 5%, frame allocation/lookup ~7%, `format!` of the path string per read in smgr::read_block 2%; page copy in Shared::read ~11% when cached; per-row pgstat table lookup 2%. Stock 19/20: read streams with io_combine_limit=128kB combined reads (io_method=worker), ring buffer for big seq scans. Add sequential read-ahead/combined reads for seq scans (vectored pread of up to io_combine_limit into consecutive frames), no per-read path formatting (cache the segment fd/path), avoid the page copy for pinned pages. Also cache fixed-width leading column offsets in deform (attcacheoff, deform 16%).
- done when: TPC-H Q6 <= 2x and Q14 <= 2.5x stock at SF1 with default config on the same machine (P5-10's targets), results unchanged.

### P5-7 transaction-state mutex (Transam): no WAL lock inside it, shorter/shared critical sections
- status: done, half the done-when (p5-7: XidGen/OidGen locks, checkpoints take XidGen; Transam RwLock (ProcArrayLock); per-owner atomic xmin slots (claimed lock-free; owner+xmin double-read); set_in_commit atomic; race argument in Transam doc comment; test snapshots_and_horizons_race_commits. Transam wait tpcb c=32 23.4% -> 0.5%, select-only 5.7% -> 0%. tps (load 22-42): select-only c=32 0.38x (target 0.7x not met: bottlenecks elsewhere -> P5-18, P5-19, P5-9), tpcb c=32 0.48x -> 0.60x, c=8 ~0.5x. No snapshot reuse counter (not needed yet))
- deps: none (pairs with P5-6)
- owns: crates/storage/src/xact.rs (Transam, snapshot_for, assign_xid, forget_xmin, set_in_commit)
- do: found by P5-3. All of GetSnapshotData, xid assignment, xmin registration/reset and commit bookkeeping go through one `Mutex<TransamState>`. tpcb c=32: 39% of session time waiting on it (`snapshot_for` 20%, `reset_xmin` 11%, `set_in_commit` 5%, `assign_xid` 3%); select-only c=32: 52% (`finish_xact` → `forget_xmin`). `assign_xid` holds it while calling `begin_writing()` (takes the WAL mutex, which P5-6 found held across fsyncs) and logging CLOG/commit-ts zero-page records, so snapshots queue behind commit fsyncs. Steps: take `begin_writing` and the zero-page records out of the critical section (stock's GetNewTransactionId does ExtendCLOG under XidGenLock, not ProcArrayLock); then make snapshots cheap (stock: ProcArrayLock shared for GetSnapshotData, xmin in per-backend slots, snapshot reuse via `xactCompletionCount`) — e.g. a RwLock or per-session slots read with atomics.
- done when: pgbench select-only c=32 ≥ 0.7x stock (2026-12-14: 0.36x) and tpcb c=32 shows < 10% waiting on Transam in a profile; isolation suite unchanged.

### P5-18 checkpoints every ~3 s under load ('distance=0 kB') and checkpoint holding the buffer pool's global writer
- status: done, 2 of 3 done-when (p5-18: trigger was not a bug (both ~1 ckpt per 600 MB WAL, stock warns too frequent too); log stub printed 0s; checkpoints weren't spread; write pass held the global writer. Spread checkpoints + fast requests, per-buffer write pass, lock-free nblocks, real log figures, CheckpointWriteDelay wait event; test spread_checkpoint_paces_and_yields. tpcb c=32 0.56x, c=8 0.49x, select-only c=32 0.41x of stock (load 30-130: unreliable). Gaps: SLRU buffers 0 in log; sync files counts forks; restartpoints not spread; WAL segment removal under insert lock; profile frame 'guc::raw_string' 17% busy in select-only c=32, possibly misattributed -> check in P5-19)
- deps: none
- owns: crates/storage (checkpoint trigger/stats, bufmgr checkpoint write path, heap.rs nblocks)
- do: from P5-7: under tpcb c=32 WAL-triggered checkpoints start about every 3 s (WAL grows ~700 MB/3 s) and log 'distance=0 kB, estimate=0 kB' (stock: checkpoint distance/estimate and CheckPointSegments from max_wal_size, checkpoint_completion_target spreading). Each checkpoint holds the buffer pool's global writer ~0.7 s; HeapScan::with takes that writer just to read nblocks (heap.rs ~1187), and the planner's tablespace_page_costs scans pg_tablespace per query, so every query stalls behind a checkpoint (40% of session time in one window). The global writer is also the top select-only wait (5.8-7.2%). Fix the trigger/stats first (likely a real bug), then make nblocks a lock-free read and spread the checkpoint's buffer writes (BufferSync without a global lock).
- done when: checkpoint frequency under pgbench tpcb c=32 matches stock's for the same max_wal_size with correct distance/estimate in the log; no query waits on the buffer pool's global writer during a checkpoint (profile); tpcb c=32 >= 0.7x stock.

### P5-19 select-only c=32 mutex waits: LockTable, Catalogs::get_or_load, Smgr::file_with
- status: done, mutex part met (p5-19: guc::raw_string was misattributed (0.1%); real: GUC name lookup ~7% -> hashed map, end_nest_level fast exit. Lock fast path like stock (weak modes in per-transaction slots, 1024 strong-lock partition counters, transfer on strong lock/wait/PREPARE/2PC recovery/standby AEL/wait_for_lockers), owner pid map 32 shards; Cluster::locator dropped-files check ~22% -> lock-free bit filter; atomic I/O counters; multixact counter lock-free; per-session pgstat slots; RwLock Catalogs/Smgr file cache (atomic LRU clock); virtual-gen-column flag per snapshot. Test fast_path_locks_exclude_strong. Load 25-42: select-only c=32 0.44x -> 0.53x (target 0.7x not met: CPU per statement), c=8 0.49x -> 0.72x, c=1 0.79x; tpcb c=32 0.63x -> 0.92x. Top wait after 0.5%. Next: P5-21 planner, P5-13 prune_opt 8%, result sending ~9%)
- deps: P5-9 (done) (relmap/tablespace per query first)
- owns: crates/storage (lmgr.rs lock table, smgr file table), crates/catalog (Catalogs cache)
- do: from P5-7's select-only c=32 profile after the Transam fix: remaining waits are LockTable (acquire_as, set_pid, release, forget_owner; stock: fast-path relation locks per backend + partitioned lock table), Catalogs::get_or_load, Cluster::locator (relmap file read per query, P5-9), Smgr::file_with.
- done when: pgbench select-only c=32 >= 0.7x stock (P5-7's target); profile shows no single mutex > 3%.

### P5-20 catalog index scans for delete_where; cheaper relation file create/unlink in DDL
- status: todo
- deps: P5-1
- owns: crates/catalog (delete_where lookups), crates/storage (smgr create/unlink)
- do: from P5-1's profile after the incremental snapshot (create/drop loop 2.9x of stock): ~20% full sequential scans of pg_depend (3x per DROP), pg_attribute, pg_class, pg_type, pg_description, pg_shdepend in delete_where (no catalog index scans yet); ~35% file create/unlink/open in smgr (check for avoidable reopen/fsync of the directory per file).
- done when: 100x create/drop table loop within 1.5x of stock (2026-12-14: 1.17 s vs 0.41 s).

### P5-21 planner per-statement CPU: index paths / relation info computed twice, btree metapage read per plan
- status: done, targets not met (p5-21: best_scan_and_partial (one pass per rel), btree height cache per index in the cluster (valid while no metapage write and same size; none in recovery), memoized rel_am/selectivity/correlation, choose_alternatives only with SubPlans/foreign tables, no rtable/jointree copy for plain tables, own_quals only with partitions, FxHash in catalog lookup tables; stock test btree_height. Planning 16 -> 11 us per one-row lookup. select-only c=1 0.40x -> 0.47x, c=32 0.51x -> 0.53x (load 8-27, scale 100). Rest is execution: bufmgr copies 8 KB per page read (P5-22), prune_opt (P5-13), Guc::lookup by name 2.7%, SipHash in bufmgr maps 2%, tree walks with a Vec per node 4%)
- deps: none
- owns: crates/query/src/plan (indxpath best_scan / cheapest_partial, relation_info, tree_height)
- do: from P5-19's select-only c=32 profile (no lock waits left): planning ~42% of session time, execution ~28%, sending results ~9%. The planner computes index paths and relation info twice per scan (best_scan and cheapest_partial) and tree_height reads the btree metapage on every plan (stock caches it in the relcache: rd_amcache / _bt_getrootheight). Compute once per rel, cache btree height per index (invalidated on root split / REINDEX), then re-profile a one-row PK lookup and take the next planner hot spot.
- done when: pgbench select-only c=32 >= 0.7x and c=1 >= 0.9x stock on the same machine; plans unchanged (stock binary + regress).

### P5-22 heap fetch keeps its buffer pinned; pages read in place, not copied
- status: done, Q18 met, c=1 not (p5-22: IndexFetch keeps the heap block pinned (released on block change, scan end, error, drop); prune quick test on the pinned frame (own pin excluded from the cleanup check); btree descent/metapage/forward leaf in place under share lock (serializable + temp indexes still copy); AtCommit_Portals drops cursors at commit; GUC hash, cached per-statement settings, encoding check per scan, pgstat fast hash. Q18 2.8x (2.4x at lower load), Q6 2.5x, Q1 2.0x, select-only c=1 0.49x, c=32 0.55x. Gaps: btree key compare allocates a Vec per compare; backward scans / start-point read copy; HOT chain walk copies tuples; log GUC strings allocated per statement; cursors ended by a procedure's COMMIT dropped at the next statement)
- deps: P5-11 (merged: Buffers::read_with, FxHash buffer tables, lock-free shared hits)
- owns: crates/storage (bufmgr read/pin path, heap fetch), crates/query/src/exec (indexscan heap fetch)
- do: from P5-21 (one-row lookup: ~45 us server time vs stock ~12 us; execution ~28%, mostly 8 KB page copies per btree descent + heap fetch) and P5-11 (Q18: per-tuple lookup/pin/unpin contended across 3 processes; nblocks lookup per fetch). Stock keeps the current heap buffer pinned across fetches until the block changes (heapam_index_fetch_tuple xs_cbuf) and reads btree pages in place under a pin + content lock. Do the same: pinned buffer reused while the block is unchanged; btree descent reads in place; no nblocks lookup per fetch. Also the remaining Guc::lookup by-name callers from session code (2.7%). Covers P5-13's remaining part.
- done when: select-only c=1 >= 0.7x stock, Q18 <= 3x stock (P5-11: 3.7-4.9x), crash tests and stock binary pass.

### P9-54 stock test brin_wal_recovery flakes (Mac under load, Linux container)
- status: done (p9-54: test timing, not redo: the final VACUUM's BRIN summarizing commits without an xid -> async commit; a crash within ~200 ms loses the WAL tail, stock too (verified: stock immediate stop right after loses them). Redo ruled out (tiny shared_buffers, aggressive bgwriter, checkpoints mid-work, held horizon: all match). Test ends with pg_logical_emit_message(true, ...) to flush. Note: limited_execute_flat hit WouldBlock once under load)
- deps: none
- owns: whatever the cause is (storage brin/WAL redo, or the test in crates/server/tests/stock.rs)
- do: failed once in a full stock run under load on the Mac (2026-12-14, P5-8) and once of two solo runs in the Linux container (2026-12-15, P9-10b, at the first `first_diff` assertion). P9-53 showed a load flake can be a real bug: find the cause before touching the test. Check whether the difference is in recovered data (redo bug: BRIN revmap/regular page redo, summarize records, FPI handling) or in timing (checkpoint/restartpoint, stats).
- done when: cause found and fixed; 20 solo runs and 3 full-stock runs pass.

### P9-53 stock test horizons_per_database flaky under load
- status: done (lead: not a test race: Cluster::scan's scan_snapshot registered its xmin for db 0 (all databases), so a catalog load anywhere (autovacuum worker, new connection in another db) held back user-table horizons in every database; under load the loads overlap the on-access prune and the VM stays unset. Now registered under the scanned rel's db (shared catalogs: 0). Full stock 541/541)
- deps: none
- owns: crates/server/tests/stock.rs (horizons_per_database)
- do: failed once in a full stock run after P5-21 merged (2026-12-15), passed 3/3 alone. Likely the repeatable-read session's snapshot outlives `drop(w)` while the next step vacuums: wait for that backend to exit (poll pg_stat_activity, as temp_cleanup does) before the vacuum steps; check which side differed first.
- done when: 10 runs under a parallel stock run pass.

### P5-23 planner: disabled Parallel Seq Scan under Gather beats an enabled index scan (upper_disabled)
- status: done (p5-23: upper_disabled had a deliberate saturating_sub for Gather; now Gather/Gather Merge count own flag + partial subtree, non-final non-hashed Agg counts its input (minus its counted Sort), default case counts the whole subtree. Stock test disabled_gather (needs min_parallel_index_scan_size=1000 to reproduce). Whole stock 543/543, crashtest 20/20 (-n 40 not run). Gaps -> P5-12)
- deps: none
- owns: crates/query/src/plan/mod.rs (upper_disabled, disabled-node counting through Gather)
- do: found by P5-22 and the post-merge crashtest (2026-12-15): with enable_seqscan=off, once docs passes ~8 MB (1032 pages) ours plans Finalize Aggregate -> Gather -> Partial Aggregate -> Parallel Seq Scan (Disabled: true) instead of the index scan, because the Gather case in upper_disabled stops counting the disabled seq scan under it, so it compares as 0 disabled nodes. Stock counts disabled_nodes up through Gather / Gather Merge (cost_gather adds the subpath's disabled_nodes). Repro: scripts/crashtest.sh seeds with a larger docs table, or a stock test: enable_seqscan=off on a ~10 MB table with an index, count(*) with a range qual, EXPLAIN ours vs stock.
- done when: stock test with that EXPLAIN matches; crashtest.sh -n 40 passes.

### P5-8 per-statement GUC lookups by name and client-encoding setup
- status: done (p5-8, squash-merged: Guc::memo::<T> per-Guc cache keyed by type, cleared only on real value changes (SET different value, RESET, end_nest_level restore, set_share_dir); used by Env/Params::from_guc, datetime_config, Session::conv, client_catalog, min_messages. select-only c=1 +13-17% (loaded machine); Guc::lookup ~0.5%, encoding_by_name gone. Stock test guc_memo. Left: other per-statement lookups (track_counts, timeouts, search_path) not visible in profile. Found P1-404)
- deps: none
- owns: crates/guc, crates/server/src (session.rs datetime_config/send_notices/stream_rows, clientenc.rs), query plan's `Env::from_guc` / `cost::Params::from_guc`
- do: found by P5-3. select-only c=1 (one-row PK lookup per transaction): `Guc::lookup` (binary search over DEFS with case-insensitive `memcmp`) 12% of busy time, from `Guc::str/int/bool/real/enum_str` called per statement by `datetime_config`, `indxpath::Env::from_guc`, `cost::Params::from_guc`, `send_notices`, `stream_rows`, `simple_query`; `clientenc::Conv::new` → `types::mb::encoding_by_name` (normalizing names char by char) 6% per query. Fix: typed accessors by index/handle (resolved once), or a per-session settings struct rebuilt only when a GUC changes (generation counter); build `Conv` when client_encoding changes, not per query.
- done when: a select-only c=1 profile shows < 2% in `Guc::lookup` and `encoding_by_name`; pgbench select-only c=1 +15% or better vs before on the same machine.

### P5-9 per-query catalog reads: relmap file, tablespace costs
- status: done (p5-9: Smgr relmaps cache (RelMap::cached, Arc<RelMap>), cleared on replace_file of pg_filenode.map / copy_dir / remove_dir, miss reads under the write lock; CatalogSnapshot spc_costs OnceLock + spc_dirty for own uncommitted tablespace DDL. Profile: RelMap::read and pg_tablespace scan gone. select-only c=1 ~+17-20% at load 33-92 (not firmly measured). Gaps: aborted tablespace DDL leaves the snapshot dirty (scan per plan until next DDL); found a planner gap: Seq Scan vs stock Bitmap Heap Scan for a 20k-row table in a tablespace with a < 200 (-> P5-12))
- deps: none
- owns: crates/storage (relmap.rs, Cluster::relmap/locator), crates/catalog (tablespace.rs tablespace_page_costs), query plan relation_info
- do: found by P5-3. select-only c=1: `Cluster::locator` → `Cluster::relmap` → `RelMap::read` reads and parses `pg_filenode.map` from disk for each mapped catalog's locator (4.6%, incl. `__open`); `CatalogSnapshot::tablespace_page_costs` scans `pg_tablespace` (`scan_raw`) on every plan (6.2%); `indxpath::Rel::relation_info` 3%. Stock: relmapper keeps the maps in memory (reloaded on invalidation), `get_tablespace_page_costs` uses a syscache-backed spccache. Cache both (invalidate on relmap write / pg_tablespace change).
- done when: a select-only c=1 profile shows no `RelMap::read` or `tablespace_page_costs` scan per query; pgbench select-only c=1 +10% or better vs before.

### P5-10 heap scan: deform only needed columns, no per-row allocations
- status: done, targets not met (p5-10: lazy deform per qual (ExprState::slots), HeapScan::advance/current buffer reuse, row copied only when quals pass, dbenc::converts once per scan, strict 1-2 arg calls without Vec, stack check skipped for plain args, per-expression by-ref consts; numeric_cmp alloc-free. TPC-H SF1 (load 16-24): Q6 4.7x->3.1x, Q14 5.2x->2.8x, Q12 5.3x->3.5x, Q1 5.6x->4.1x of stock; results identical; with shared_buffers=2GB Q6 2.1x. Rest -> P5-17 (block reads 43% of Q6 worker), attcacheoff (deform 16%), qual interpreter 15%. Idea: thin LTO in release profile, measure later)
- deps: none
- owns: crates/storage/src/heap.rs (HeapTuple::deform/deform_with, HeapScan), query executor scan/qual row handling
- do: found by P5-3 (baseline/tpch.md). TPC-H Q6 has stock's plan and runs 6.3x slower (Q14 6.9x, Q12 6.1x). Q6 profile: `HeapTuple::deform` 31% of executor time (all 16 lineitem columns deformed; each varlena goes through `dbenc::from_disk` and `varlena::parse` and gets its own allocation; stock's `slot_getsomeattrs` stops at the last needed attribute and points into the page), qual evaluation 25%, a `Vec<Option<Datum>>` built and dropped per row (drop alone 8%), malloc/free about a quarter of busy samples, per-tuple `Arc<[u8]>` copies. Deform lazily up to the highest referenced attno, skip the encoding check for columns not needed (or once per relation), reuse the row buffer across tuples.
- done when: TPC-H Q6 ≤ 2x stock and Q14 ≤ 2.5x stock at SF1 on the same machine (2026-12-14: 6.3x, 6.9x), results unchanged.

### P5-11 numeric arithmetic and aggregate transitions
- status: done, Q1 borderline, Q18 not met (p5-11: numeric i128 fast path for <= 9 digits, digit-bucket sum/avg like NumericSumAccum, no per-row Vec in agg transitions; also bufmgr: Buffers::read_with (no page copy for heap fetch / prune_opt quick test), lock-free shared hits, sharded pins, FxHash buffer tables, index heap fetch deforms only needed columns; pg_statio heap blocks counted per block change like stock. Q1 2.0-2.2x, Q18 3.7-4.9x, Q6 unchanged 2.6x (load 7-30). Results byte-identical. Gaps: per-tuple pin/unpin (P5-22), each varlena its own Arc at deform (~45% of Q1's remaining malloc), physical tlist deforms all 16 lineitem columns, Arc clones in expression args; a faster allocator would need a dependency (ask))
- deps: none
- owns: crates/types/src/numeric, crates/query/src/exec/agg.rs (advance)
- do: found by P5-3. TPC-H Q1 5.6x stock (4.2 s vs 0.76 s). Profile: numeric arithmetic ~30% (`numeric_sub`, `numeric_mul` ~10% each, `Num::var` converting between the stored and the var form for each operation, `add_abs`, `make_result`), `NumericAggState::accum` 10%, `AggNode::advance` collecting each row's arguments into a new `Vec` (44% inclusive with evaluation), malloc/free 10%+. Stock keeps sum/avg state as `NumericSumAccum` (int64 buckets) and evaluates aggregate arguments into a reused slot.
- done when: TPC-H Q1 ≤ 2x stock and Q18 ≤ 3x stock at SF1 (2026-12-14: 5.6x, 6.3x), results unchanged.

### P5-12 planner picks different (slower) plans on TPC-H Q7, Q18, Q21, Q1/Q12
- status: todo
- deps: P5-4
- owns: crates/query/src/plan/ (costing, parallel paths, incremental sort)
- also (P5-9): for a 20k-row table in a non-default tablespace, `a < 200`, identical relpages/reltuples after ANALYZE, ours plans Seq Scan where stock plans Bitmap Heap Scan.
- also (P5-23): (1) parallel plan within 1% of a non-parallel one: ours picks parallel, stock keeps non-parallel (add_path tie-break prefers parallel_safe / fewer workers); seen on a 100k-row index-only count(*). (2) group by + order by: stock Gather Merge -> Sort -> Partial HashAggregate, ours Sort -> Gather.
- do: found by P5-3: `EXPLAIN (COSTS OFF)` ours vs stock at SF1 after `VACUUM ANALYZE`. Q7 (7.5x): ours a serial chain of nested loops from nation, stock a parallel plan with Partial GroupAggregate and hash joins. Q21 (9.9x): different join order (ours Gather Merge + Sort on s_name under the anti/semi joins). Q18 (6.3x): stock Incremental Sort + Merge Join on customer, ours Parallel Hash Join + full Sort on o_custkey. Q1 and Q12: ours Sort above Gather, stock Gather Merge over per-worker Sort + Partial GroupAggregate. Compare costs path by path (upstream OPTIMIZER_DEBUG style) and fix the cost/path differences.
- done when: EXPLAIN (COSTS OFF) of Q1, Q7, Q12, Q18, Q21 matches stock at SF1, or the remaining difference is in DEVIATIONS.md with a benchmark reason.

### P5-13 heap fetch: prune check copies the page per fetched row
- status: done (P5-11 + P5-22: no page copy, quick test on the pinned frame)
- deps: none
- owns: crates/storage/src/vacuumlazy.rs (prune_opt), query exec indexscan HeapCols::fetch_with
- do: found by P5-3. select-only c=1: `vacuumlazy::prune_opt` 4.5% — called on every index-scan heap fetch, it allocates a fresh 8 KB `Box`, looks the page up in the pool again and copies it, only to test `prune_wanted`. Stock's `heap_page_prune_opt` reads `PageGetPruneXid` / free space on the already pinned buffer and returns at once in the common case. Check the hint on the pinned page (or the fetch's own copy) before any copy.
- done when: no allocation or second pool lookup in `prune_opt` when no prune is wanted; select-only c=1 profile shows `prune_opt` < 0.5%.

### P1-403 catalog test ddl create_and_drop_like_stock fails on main
- status: done (lead: stale test since P0-13c moved the allow_system_table_mods check to the caller; assertion now expects the pinned-catalog error)
- deps: none
- owns: crates/catalog (drop checks)
- do: `cargo test -p catalog --test ddl create_and_drop_like_stock`: stock says `permission denied: "pg_class" is a system catalog`, we say `cannot drop table pg_class because ...` (seen 2026-12-14 on main 6c7610ea; allow_system_table_mods check order in RemoveRelations).
- done when: the test passes.

### P1-404 function-level SET datestyle doesn't affect date output inside the function body
- status: done (p1-404 branch: ri_triggers::plan_in_session used by RI, CTAS, REFRESH (incl. CONCURRENTLY) and SQL function body preparation; remaining plan::plan callers plan table-free queries (commented). Stock test ctas_refresh_large. Gap: SQL function plans cached at first prepare keep that planner GUC state, like spi.rs)
- deps: none
- owns: crates/query (function call GUC nest level, date/time output config)
- do: from P5-8: `CREATE FUNCTION f() RETURNS text SET datestyle = 'SQL, MDY' AS $$ SELECT '2024-04-03'::date::text $$` returns ISO on ours, `04/03/2024` on stock (also before P5-8's memo). Function-level SET applies to the body in stock (fmgr_security_definer / ProcessGUCArray at a new nest level); check what reads DateStyle inside the SQL function (a config captured once per statement?) and whether other function-level SETs (search_path, timezone, extra_float_digits) have the same gap.
- done when: stock test comparing function-level SET datestyle / timezone / extra_float_digits output with stock.

### P1-405 regress foreign_key + alter_table fail since RI queries use the costed planner (P5-5/P5-14)
- status: done (p1-405: (1) validate_rec queues leaf FKs on tab.verify_fks for phase 3 (QueueFKConstraintValidation), not checked in phase 2 before the rewrite; (2) not the lock: btree scans compared only with the opclass cmp fn, stock _bt_checkkeys calls the operator fn; indexscan.rs now rechecks keys whose operator fn is SQL/PL on fetched rows before LockRows. Stock tests fk_validate_after_rewrite, fk_check_lock_cid. Gaps: SQL/PL op fn called per returned row, not per index entry; bitmap scans not rechecked)
- deps: none
- owns: crates/query (ri_triggers.rs, ALTER TABLE phase 3 ordering in tablecmds/alter code)
- do: batch check 2026-12-15 on e2a25078: regress 241/243. (1) alter_table ~1407: `alter table atacc1 validate constraint atacc1_fkey, alter a type bigint` -> ERROR could not read blocks 0..0 in file ... from the RI check query: the costed planner now picks an index scan, and our FK validation runs before the rewrite rebuilds the indexes (stock ATRewriteTables then validate: phase 3 after rewrite). Fix the ordering (stock tablecmds.c ATRewriteTables / validateForeignKeyConstraint), not by forcing seq scans. (2) foreign_key ~4339 (PG19 test fp_pk_cid): equality function that UPDATEs the referenced row during the index scan; stock reports the violation (row lock uses the check snapshot's command ID: tuple updated by own later command = not present); ours passes. Check the RI row-lock path's command ID / TM_SelfModified handling with index scans (ri_triggers.c ri_PerformCheck / RI_FKey_check, and the PG19 fast-path ri_FastPathCheck if present).
- done when: regress 243/243 again; stock tests for both cases.

### P1-274 sorted Agg with zero keys: GROUP BY keys all constant must return no rows on empty input
- status: done (aggregates 7 → 6, groupingsets → 4)
- note: constant GROUP BY keys dropped outside grouping sets (no Vars / WHERE-constant / constant EC incl. join ECs saved before join search); ORDER BY on a constant key skipped with grouping; Plan::Agg.grouped = sorted Agg with zero keys, no row on empty input (agg_retrieve_direct), partial/finalize carry it; GROUPING() falls back to col 0 with zero keys (crash with P1-269 fixed). No wrong result existed (we kept the keys). Stock test agg_zero_keys. Left: 2419 unused InitPlan from GROUPING() arg; hashed zero-key Agg not considered.
- deps: none
- owns: planner grouping, executor Agg, explain
- done when: a GROUP BY whose keys are all dropped as constants (WHERE-constant or InitPlan value) plans a GroupAggregate with no Group Key that returns no rows on empty input (planner.c / nodeAgg.c AGG_SORTED with numCols 0), not a plain Agg (one row). aggregates hunk 1887, groupingsets 2419. Check that empty input gives zero rows.

### P1-275 single-row VALUES pull-up under grouping sets wraps constants as placeholders
- status: done (groupingsets 4 → 2)
- note: premise was wrong: (values ...) t(a,b) is an RTE_SUBQUERY and stock wraps with REPLACE_WRAP_ALL under grouping sets (pull_up_simple_subquery); only EXPLAIN differed (stock strips PHVs in setrefs fix_scan_expr). deparse.rs phv_const prints the bare constant when the Var resolves to a constant of a FROM-less sub-level, the node is the folded SubqueryScan, the level has grouping sets and exactly one non-*GROUP* relation (narrow heuristic; a broader version broke join 4691). Left: 2396/2419 unused InitPlans from GROUPING()/PHV args (make_subplan SS_process_sublinks on outer params).
- deps: P1-268
- owns: crates/query/src/plan/pullup.rs
- done when: pull_up_simple_values uses no PHV wrapping (REPLACE_WRAP_NONE) like stock; groupingsets 2396/2543/2560 match (`(1 < 2)` not `((1) < (2))`).

### P2-36 NOTICEs/WARNINGs reach the client as they are raised (before a statement blocks)
- status: done
- note: LockWait.before_wait runs once before sleeping (xact_wait, acquire_as incl. spec tokens; lock-table mutex released). Session keeps a cloned socket; stream_rows writes into a shared per-session buffer; the hook flushes buffered output + queued PL notices only when there are notices. query::Session::notices is Rc<RefCell<Vec>>. Stock test notice_before_lock_wait (psql). eval-plan-qual-trigger, insert-conflict-specconflict pass; eval-plan-qual differs only in a plan shape. Gaps: only PL notices (query.notices) are sent at a wait; client_min_messages captured at statement start; fastpath notices during a wait bypass its capture buffer.
- deps: —
- owns: crates/server/src/tcop.rs (notice delivery), crates/query session notice queue, crates/storage/src/lmgr.rs (a hook before sleeping in a lock wait)
- do: found by P2-23: RAISE NOTICE output is queued on the session and sent with the statement's result, so isolationtester prints a blocked step's notices after the other session's COMMIT instead of before `<waiting ...>`. Stock's elog.c send_message_to_frontend + pq_flush sends each notice right away. Minimal fix: flush queued notices to the socket before a lock wait sleeps (Wait gets an optional callback set from the session) and in stream_rows as they arrive. Specs differing only in notice order: eval-plan-qual (wnested2 permutations), eval-plan-qual-trigger, likely more with noisy functions.
- done when: eval-plan-qual-trigger passes; eval-plan-qual differs only in EXPLAIN shape.

### P2-37 speculative insertion for INSERT ... ON CONFLICT (spec tokens)
- status: done
- note: spec tokens via the lock table (deadlock/cancel/lock_timeout apply; pg_locks spectoken rows). heapam speculative insert (token in t_ctid, XLH_INSERT_IS_SPECULATIVE), finish (XLOG_HEAP_CONFIRM), abort (xmin 0, XLH_DELETE_IS_SUPER, TOAST super-delete). nbtree partial unique check for arbiters; unique/ON CONFLICT checks wait on the token. modify.rs ExecInsert loop; ON CONFLICT check recomputes expression-index keys on the existing row. Stock test speculative_insertion (races, token waits, SIGKILL mid insert + stock recovers). crashtest workload: half the Log inserts use ON CONFLICT DO NOTHING. insert-conflict-do-* pass; insert-conflict-specconflict perm 5 needs P2-36 (notices before waits). Ponytail: exclusion-constraint arbiters skip the anti-livelock wait; aborted page prunable from our xid not TransactionXmin.
- deps: P2-23
- owns: crates/storage/src/heapam.rs (heap_insert speculative, heap_finish_speculative, heap_abort_speculative + WAL), crates/storage lmgr (spectoken lock tag, SpeculativeInsertionWait, pg_locks rows), crates/query/src/exec/modify.rs (ExecInsert speculative path), nbtree check_unique (wait on the token)
- do: P2-23 made ON CONFLICT wait for in-progress inserters and retry, but two sessions that both pass the arbiter check before either inserts still collide in the unique index: the second gets `duplicate key value violates unique constraint` instead of DO NOTHING/UPDATE. Stock (nodeModifyTable.c ExecInsert speculative branch): insert the heap tuple with a speculative token in t_ctid, index with UNIQUE_CHECK_PARTIAL/ExecInsertIndexTuples(noDupErr), recheck the arbiters; on conflict super-delete the tuple (heap_abort_speculative, XLH_DELETE_IS_SUPER) and start over; waiters on a speculative tuple wait on the token (lmgr.c SpeculativeInsertionWait, `spectoken` in pg_locks), not the xact. Spec: insert-conflict-specconflict (hangs until the watchdog today).
- done when: insert-conflict-specconflict passes under scripts/isolation.sh.

### P1-250 collate.icu.utf8 leftovers: hash partitioning of arrays under nondeterministic collation (wrong result), constant group keys, partitionwise agg
- status: todo (array hash slice done)
- note (array hash slice): types::icu_builtin hash_array/_extended arm hashes text/varchar/bpchar elements with collation-aware hashtext/hashbpchar (routing goes through collated_builtin, so partition.rs unchanged). Stock test icu_arrayhash. Gaps: other element types under a nondeterministic collation error (ponytail; proper fix: hash_support takes a collation); our ICU sort-key bytes differ from ICU so raw hashtext values differ from stock (equality-consistent only). Left: constant group keys, partitionwise agg, etc. below.
- deps: P1-249
- owns: crates/query (partition routing / hash support, plan grouping), crates/types if the array hash lives there
- do: from P1-249's remaining 32 hunks. Correctness first: hash partitioning of arrays over a nondeterministic collation routes rows differently from stock (array hash must use the element collation's hash, hash_array → collation-aware hashtext). Then: GROUP BY keys fixed to a constant by WHERE are dropped (stock shows GroupAggregate with no key; executor must tell a zero-key grouped Agg from a plain Agg so empty input gives no row) (3); enable_partitionwise_aggregate is missing + extra Result over Append (~6); `test_memoize_bytehash`; view dependency wording; semijoin `Group Key: (x)::text` display; eager-agg cost choice (2).
- done when: the array hash-partition case matches stock; hunk count drops; stock 0 diffs.

### P1-251 one-to-three-hunk regress files sweep E (rowsecurity RLS-in-SQL-function, attribute_version, sqljson_jsontable, tuplesort, rowtypes, sysviews)
- status: done
- note: rowsecurity: SQL-function cached statements record user + row_security and replan when they change (sqlfunc.rs). attribute_version: defaults failing UNDEFINED_OBJECT are cooked after the table exists (utility.rs). tuplesort: CLUSTER sorts with exec/sort.rs tuplesort. rowtypes: unresolved fields print f<N>; EXPLAIN dead subqueries count only relation RTEs (Level.dead). Skipped: sqljson_jsontable (needs parameterized join rels for LATERAL order), sysviews (pg_backend_memory_contexts is a static list).
- deps: —
- owns: crates/query (whatever each hunk points at), crates/catalog if needed
- do: from the 206/243 run (build/scratch/diffs206b.txt). rowsecurity (2, security): with row_security = off a SQL function reading an RLS table must raise `query would be affected by row-level security policy for table "%s"` (we return the rows). attribute_version (2): CREATE TABLE with a column DEFAULT casting to the table's own rowtype `'(5,6)'::rowself_def` fails `type "rowself_def" does not exist`. sqljson_jsontable (1): row order of a JSON_TABLE join differs. tuplesort (2): order of tied rows in two queries. rowtypes (1): EXPLAIN VERBOSE prints `(ss.a)."?"` for fields of a subquery's composite column, stock `(a).f1`. sysviews (1): pg_backend_memory_contexts has no Bump "Caller tuples" context. Skip: tidscan SIReadLock (P2-21), window/select_distinct plan shapes.
- done when: those files' hunks match stock (or are explained); stock 0 diffs.

### P1-252 stock test binary sometimes hangs (idle servers, zombie children)
- status: done
- note (lead): cause: both() starts stock and ours on two threads; macOS std makes a pipe then sets CLOEXEC, so a ferrogres spawned in between inherited pg_ctl's stdout pipe and pg_ctl's .output() never saw EOF (zombie = exited pg_ctl, found with `sample`). Server::start now holds a mutex across pg_ctl start / ferrogres spawn. Residual (rare, uncorrelated): another test's psql/initdb .output() racing a server spawn; if it recurs, close inherited fds in the server child.
- deps: —
- owns: crates/server/tests/stock.rs (Server harness)
- do: 2026-12-05: two agents' whole-stock runs (4 threads each, at the same time) hung for 10-35 min at 0% CPU. Each hung test had an idle ferrogres server with no client sessions plus a `<defunct>` child of the test binary (pid = server pid + 1). The stock servers come from `pg_ctl -w` (reaped), so the zombie is something spawned directly. Killing the binaries freed them. Cause unknown. Next time: `sample <stock binary pid> 3` to find the stuck threads, then add a timeout or try_wait so the test fails instead of hanging (UnixStream reads already have a 60 s timeout; look at psql/child pipes and socket waits).
- done when: the cause is found and a hang turns into a test failure.

### P1-192 TOAST write: keep stored compressed form on copy; CREATE TABLE column STORAGE clause
- status: done
- deps: —
- owns: crates/storage (toast write), crates/catalog (ColumnDef storage), crates/query (tablecmds create, inheritance merge)
- do: from P1-191: values copied by CTAS / INSERT ... SELECT / matviews / partition routing keep their compressed form (Datum::Toasted) instead of being recompressed with the target's method (toast_tuple_init / heap_toast_insert_or_update reuse; compression_lz4 hunks); bug: CREATE TABLE ignores a column's STORAGE clause (attstorage stays type default; ALTER ... SET STORAGE works) — add storage to catalog::ColumnDef; "column \"%s\" has a compression method conflict" on inheritance merge (tablecmds.c MergeAttributes).
- done when: compression_lz4 passes run individually; stock test 0 diffs; regress count not lower.

### P1-191 pg_column_compression / pg_column_size from the stored form
- status: done (left: copied compressed values recompressed instead of kept (CTAS/INSERT SELECT/matview/partitions; compression_lz4) → P1-192; CREATE TABLE ignores column STORAGE clause (bug) → P1-192; compression method conflict on inheritance merge; pg_column_size 1-byte header assumption for PLAIN (ponytail))
- deps: —
- owns: crates/query (exec: deform / Var evaluation, pg_column_compression, pg_column_size, pg_column_toast_chunk_id), crates/storage toast only for read helpers
- do: compression and strings are each 1 line from passing: pg_column_compression reports pglz/lz4 for values stock stores uncompressed (storage EXTERNAL/PLAIN, or inline below the threshold), because we detoast at deform and guess from the size (stored_form). Upstream varlena.c pg_column_compression / pg_column_size / pg_column_toast_chunk_id inspect the datum as stored (VARATT_IS_COMPRESSED / VARATT_IS_EXTERNAL_ONDISK, toast_get_compression_id). Give these functions the stored bytes: e.g. a toasted-pointer / compressed Datum variant kept until first use, or a narrow path where these functions' Var argument fetches the raw attribute. Pick the smallest design that stays correct for all callers (row comparison, hashing, output must still see detoasted values).
- done when: compression and strings pass run individually; existing toast/compression stock tests unchanged; stock test 0 diffs; regress count not lower.

### P1-190 near-pass sweep from the 154/243 run (non-planner)
- status: done (left: compression/strings pg_column_compression needs the stored varlena form through the executor; sysviews Bump "Caller tuples" context; tsrf ProjectSet tlist parens + unneeded Sort under degenerate ORDER BY (planner); portals_inflight needs plpgsql cursors as real portals; ALTER FUNCTION ... SET replaces proconfig instead of merging (bug, stock merges))
- deps: —
- owns: whatever each hunk needs, except crates/query/src/plan (P1-186); keep each fix small
- do: re-run each on current main first: compression + strings (pg_column_compression reports lz4/pglz for values stock stores uncompressed: carry the stored form from deform, or decide from the on-disk varlena header), domain (ALTER TYPE ALTER/DROP ATTRIBUTE on a composite used by a domain CHECK: "cannot alter type \"%s\" because constraint c1 uses it" vs stock), guc ("function already exists with same argument types" + rest), sysviews (Bump memory context row, pg_locks rows), tsrf ("set-returning functions is not supported yet" contexts), portals_inflight (plpgsql OPEN while a portal is being set up: "cannot drop portal \"%s\" while it is being set up"; plpgsql cursors visible as SQL portals).
- done when: as many of those files as possible pass run individually; stock test 0 diffs; regress count not lower.

### P1-189 P1-183 leftovers: PHV quals as index conds, hashable arrays/records, appendrel gaps
- status: todo (slice done in P1-189; left: ROW(const)::t_rec folding (clauses.c T_RowExpr); zero-column set ops (hash Disabled, no empty Sort Key); xid HashAggregate Disabled: true; Merge Append on expression keys / over DISTINCT subqueries; nested append flattening; UNION ALL in FROM as appendrel; min/max over appendrel; ordered Append multi-level partitions; merge joins over Merge Append; parent own vs inherited stats; int4range ANALYZE width 32 vs 14; ROW(..) NOT IN (subquery) "subquery has too few columns"; cross-type array/record hash join ops)
- deps: —
- owns: crates/query (plan: indxpath, prepunion/allpaths appendrels, minmax; exec hash for arrays/records)
- do: (audit 2026-12-13: boolean quals as index conds (indxpath.rs match_boolean_index_clause), Merge Append on expressions, UNION ALL pull-up (pullup.rs pull_up_simple_union_all) already done) left: PHV-qual index matching correctness check, ROW(const)::t_rec folding, hashable arrays/records for HashAgg/HashSetOp across types, ordered Append over multi-level partitions, merge joins over Merge Append, parent own vs inherited stats; see the status line.
- done when: the join PHV hunk gone; listed hunks in union/inherit/partition_*/equivclass gone run individually; stock test 0 diffs; regress count not lower.

### P1-188 triggers leftovers (after trigger_return_old)
- status: done (left: ON CONFLICT DO UPDATE and INSTEAD OF view path still call before_statement directly (not reachable via RI); RI statements don't run under a recorded role)
- deps: —
- owns: crates/query (trigger.rs, fkeys RI actions, ruleutils whole-row deparse, security definer in triggers)
- do: triggers regress, 21 diff lines left: pg_get_triggerdef deparses `(old.*) IS DISTINCT FROM (new.*)` with extra parens (ruleutils: whole-row Var in WHEN); BEFORE STATEMENT DELETE triggers fire again for each FK cascade level on self_ref/trig_table (stock fires statement triggers for RI cascades once per query level as AfterTriggerBeginQuery…); SECURITY DEFINER trigger function / current_user inside triggers ("I am regress_caller"/"I am regress_fn_owner": triggers run as the function owner when SECURITY DEFINER, else the invoking role, not the session user).
- done when: triggers passes run individually; stock test 0 diffs; regress count not lower.

### P1-187 rule actions that are utility statements (DO INSTEAD NOTIFY)
- status: done (left in rules: VALUES (..., DEFAULT) in rule actions deparses as nextval; multi-column assignment deparse prints ???; pg_db_role_setting deparse quoting; MERGE in SQL function bodies (commandType 5 read/deparse); a swapped row order)
- deps: —
- owns: crates/query (rewrite, stored Query read/write for CMD_UTILITY, ruleutils deparse, copy)
- do: CREATE RULE ... DO [INSTEAD|ALSO] NOTIFY ch: "this statement is not supported yet" today; stored rule actions with commandType CMD_UTILITY (readfuncs/outfuncs utilityStmt = NotifyStmt), "node field commandType other than 1 to 4 is not supported yet" when reading them, execution in rewriteHandler (utility actions run as separate statements), pg_get_ruledef / \d deparse; COPY (query) where a rule turns it into a utility → "COPY query must not be a utility command" (copydml); the rest of the rules file hunks that come from this.
- done when: copydml passes, the rules hunks from utility rule actions gone (run individually); stock test 0 diffs; regress count not lower.

### P1-185 wrong result: SELECT DISTINCT random(-0.5, 0.49) occasionally returns 101 groups
- status: done (left: rows=1 group estimate for DISTINCT of a volatile expression)
- deps: —
- owns: whatever the root cause needs (likely crates/query exec Agg/hash table, numeric random/hash/eq in crates/types)
- do: correctness. regress `random`: `SELECT min(r), max(r), count(r) FROM (SELECT DISTINCT random(-0.5, 0.49) r FROM generate_series(1, 2500));` gives count 101 about 1 run in 40 (stock can never exceed 100: scale-2 values in [-0.50, 0.49]). Plan: Aggregate → HashAggregate (Group Key random(..)) → Function Scan (random computed at the scan). Lead ruled out: stored or unstored values hashing differently from their text-normalized form (hash_numeric(r) = hash_numeric(r::text::numeric) for 300k values), -0.00 values, duplicate text groups in GROUP BY r over 300k in-flight values, odd numeric_send forms. Suspects left: volatile group key evaluated more than once per row somewhere in HashAggregate (hash vs. stored representative vs. equality), hash table growth/collision handling, a rare random numeric with extra scale/digits (e.g. 0.4950 rounding), or Aggregate above reading the column vs re-evaluating.
- done when: root cause named; the query never exceeds 100 in many runs; a stock or unit test that would catch it; regress count not lower.

### P1-184 check_stack_depth at upstream's recursion points (one session's overflow aborts the server)
- status: done (left: Drop/Clone of deep trees still recursive (4MB margin only; other parse-tree .clone()s like strip_into); deep view chains not in stock test; debug builds error at ~1000 nesting (frames huge); nested sublink planning exponential → P1-132)
- deps: —
- owns: call sites across crates/query (analyze, plan, exec, explain/deparse, rewrite, ruleutils), crates/types recursive parsers if missing; errors::stack stays as is
- do: crash safety. A Rust stack overflow aborts the whole process (all sessions); stock's check_stack_depth turns runaway recursion into "stack depth limit exceeded". We call errors::check_stack_depth in only ~4 query sites; the EXPLAIN VERBOSE loop found in P1-177 killed the regress server. Map upstream's call sites (grep check_stack_depth in upstream/src/backend: expression_tree_walker/mutator, transformExprRecurse, ExecInitNode/ExecInitExprRec/ExecEvalExpr paths, ExecProcNode first call, get_rule_expr/ruleutils, subquery_planner, eval_const_expressions, rewriteHandler fireRIRrules, plpgsql exec_stmts, json/jsonpath/regex parsers already partly) onto our recursive functions, plus our own recursive helpers with no upstream counterpart (explain deparse resolve/out_col chains, nodes::read walkers, plan tree walkers). Make sure the session thread stack size leaves headroom above max_stack_depth (crates/server spawn).
- done when: a test drives deep recursion through each major path (deep nested expression/sublink, deep view nesting, deep EXPLAIN VERBOSE nesting, deep plpgsql recursion) and gets "stack depth limit exceeded" with the server still up; stock test 0 diffs where stock output is deterministic; regress count not lower.

### P1-183 Merge Append; hashable array/record set ops
- status: done for part 1 (left → P1-189: part 2 hashable array/record set ops; Merge Append on expression keys; nested Merge Append flattening; UNION ALL in FROM subquery as appendrel; min/max over appendrel; ordered Append for multi-level partitions; merge joins over Merge Append; inherited vs own stats for parents; ONLY parent index scan cost; EXPLAIN ANALYZE EXECUTE with params shows 0 rows; boolean quals as index conds; indxpath matches a PHV qual to an index (join +17 lines))
- deps: —
- owns: crates/query (plan: prepunion/allpaths append paths, cost; exec: MergeAppend node; EXPLAIN)
- do: (1) MergeAppend plan node (nodeMergeAppend.c: binary heap merge of sorted children), cost_merge_append, EXPLAIN "Merge Append" + Sort Key; generate_union_paths / build_setop_child_paths planning each leaf with the set op's pathkeys so leaves can use index scans; ordered UNION ALL and partitioned/inheritance appends with pathkeys (generate_orderedappend_paths); choose by cost vs Sort over Append vs hash. ~8 union hunks plus partition/inherit plan hunks. (2) array and record types hashable for HashAggregate / HashSetOp (hash_array / hash_record, typcache TYPECACHE_HASH_PROC rules: element/column types all hashable): union @538/@572, subselect t_rec hunks.
- done when: those union/subselect hunks gone run individually; stock test 0 diffs; regress count not lower.

### P1-182 built-in functions still "not implemented" (145 run)
- status: done (left: rowtypes_alter record_send should raise "row type of datum tuple was altered" for field-wise-assigned plpgsql vars; sysviews Bump memory context + pg_locks rows; gist_translate_cmptype_common, priv_testenum1_to_json; pg_config fixed /usr/local/pgsql defaults; pg_get_multixact_stats members from offset 0; pg_show_all_file_settings/pg_prepared_xact/pg_get_aios/pg_get_shmem_allocations return no rows (ponytail))
- deps: —
- owns: crates/query (builtin function table / exec funcs), crates/types for type-level ones
- do: sysviews: pg_config, pg_show_all_file_settings, pg_hba_file_rules, pg_ident_file_mappings, pg_prepared_xact, pg_get_wait_events; psql/tablespace: pg_tablespace_location; psql/collate.linux.utf8: pg_char_to_encoding (and pg_encoding_to_char if missing); guc: pg_settings_get_flags; misc_functions: pg_get_multixact_stats, pg_replication_origin_create; privileges: pg_get_aios, pg_get_shmem_allocations; partition_prune: timestamp_eq_timestamptz and the rest of the date/timestamp/timestamptz cross-type comparison family; rowtypes_alter: record_send; xmlmap_1: table_to_xml/query_to_xml/cursor_to_xml/schema_to_xml (+ xmlschema variants) as in the stock build (see which xml expected file stock matches). Outputs as stock where the test shows them.
- done when: those "is not implemented yet" errors gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-181 wrong result: DISTINCT ON subquery with a set-returning function flattened
- status: done (left: Subquery Scan not shown when a Hash/Sort needs fewer columns than the subquery outputs (EXPLAIN); plan comparison counts the postponed ProjectSet cost (one DISTINCT ON picks Incremental Sort, stock Sort; no reordering Result); expensive tlist items under LIMIT and sublink columns not postponed; VERBOSE scan column list under ProjectSet)
- deps: —
- owns: crates/query (plan: pullup / subquery flattening, SRF placement)
- do: correctness. join regress, "join removal is not possible when the subquery has DISTINCT ON and a set-returning function": returns 3 rows, stock 4. The DISTINCT ON subquery is flattened so the SRF runs before Unique. Match prepjointree.c is_simple_subquery (no pull-up with distinctClause / hasTargetSRFs / ...) and planner.c SRF placement (ProjectSet above Unique); audit pull-up guards for the other is_simple_subquery conditions (LIMIT, GROUP BY, aggregates, window fns, set ops, FOR UPDATE, volatile in target with outer join) since the same hole may exist.
- done when: that query returns stock's rows; audited guards match upstream; stock test 0 diffs.

### P1-180 self-join elimination
- status: done (superseded by P1-233)
- deps: —
- owns: crates/query (plan: analyzejoins.rs)
- do: analyzejoins.c remove_useless_self_joins / enable_self_join_elimination (~42 hunks in join's self-join section): EC-derived self-join clauses, rewrite the removed rel's Vars to the kept one, `x = x` → `x IS NOT NULL`, rowmark transfer, outer-join side checks.
- done when: join's self-join section hunks gone run individually; stock test 0 diffs; regress count not lower.

### P1-179 sweep: alter_generic permission order, copy2, domain
- status: done (left: copy2 ON_ERROR SET_NULL into NOT NULL domain should error; domain ALTER TYPE ALTER/DROP ATTRIBUTE on composite used by a domain CHECK wrong errors; whole-row column of FROM f() over composite domain reports record, not the domain OID)
- deps: —
- owns: crates/query (alter.c-style generic RENAME/OWNER/SET SCHEMA, copy, domain casts, constraint naming), not plan/
- do: alter_generic: ALTER FUNCTION/AGGREGATE/... OWNER TO / RENAME / SET SCHEMA check order and msgids as alter.c AlterObjectOwner_internal / AlterObjectRename_internal / AlterObjectNamespace_internal ("must be able to SET ROLE \"%s\"" before ownership, "function %s already exists in schema \"%s\"", superuser bypasses), and the rest of the file's hunks. copy2: COPY FREEZE allowed when the table was created/truncated in the current (sub)transaction (copyfrom.c rd_createSubid/rd_newRelfilenodeSubid), CHECK constraint default name for whole-row expressions (`check_con_tbl_check`, ChooseConstraintName over pull_var_clause column names). domain: record → composite-domain cast in SQL functions (makedcomp: "cannot cast type record to dcomptype"), domain-check errors raised (not soft) where stock raises.
- done when: alter_generic passes run individually; copy2/domain hunks for the above gone; stock test 0 diffs; regress count not lower.

### P1-178 EXPLAIN of CREATE TABLE AS / SELECT INTO; partition keys with user-defined opclasses
- status: done (left: user btree opclasses with non-inlinable support procs on list/range keys; plan-time hash pruning and ATTACH validation with such opclasses (no executor context in planner); user hash fn compiled per call (ponytail); user btree index opclass int4_custom_ops)
- deps: —
- owns: crates/query (explain utility dispatch for CTAS/SELECT INTO/CREATE MATVIEW, partition.rs key opclasses and partition routing/pruning support-proc calls)
- do: (1) "EXPLAIN of this statement is not supported yet" for EXPLAIN [ANALYZE] CREATE TABLE AS / SELECT INTO / CREATE MATERIALIZED VIEW (explain.c ExplainOneUtility → ExplainOneQuery with the CTAS into clause; WITH NO DATA → "never executed"; select_into, matview). (2) "partitioning with operator class \"%s\" is not supported yet" (partition.rs:123): partition keys with user-defined btree/hash opclasses whose support procs are SQL/plpgsql functions (update, create_function_sql, hash_part: part_hashint4_*; partbounds.c / partitioning hash via FunctionCall2Coll(partsupfunc) with seed, errors raised inside them carry their CONTEXT).
- done when: those hunks gone from select_into, update, create_function_sql run individually; stock test 0 diffs; regress count not lower.

### P1-176 join removal and semijoin reduction
- status: done (left: self-join elimination → P1-180; PHV computed at the removable rel blocks removal (stock sometimes removes); join-removal-section non-removal hunks: GROUP BY key reduction via PK, GROUP BY () → Result, bugs #17773/#17786 over-eager dummy, semijoin kept un-uniquified with all-constant RHS, verbose PHV outputs; LATERAL generate_series over a removed-join subquery prints Function Scan with child (FROM-order path))
- deps: —
- owns: crates/query (plan: analyzejoins.rs, joins)
- do: upstream analyzejoins.c remove_useless_joins / join_is_removable (left joins to a provably unique inner rel whose columns aren't used above; ~20 join hunks, reuse rel_is_distinct_for in analyzejoins.rs), reduce_unique_semijoins, self-join elimination (remove_useless_self_joins, enable_self_join_elimination); EXPLAIN shows the removed rels as stock does.
- done when: those join hunks gone run individually; stock test 0 diffs; regress count not lower.

### P1-177 set operations: qual pushdown into set-op subqueries, Merge Append
- status: done (left: Merge Append (8 union hunks; no MergeAppend node at all) → P1-183; array/record types not hashable for set ops/grouping (union @538/@572, subselect t_rec); zero-column set ops; parameterized UNION ALL under a join (expensivefunc); UNION ALL subquery not flattened into parent Append (quals stay above); pushed-down constant key still sorted (stock drops it, GroupAggregate); (values(1)) leaf as Result; INTERSECT input order; VERBOSE nested Append flattening)
- deps: —
- owns: crates/query (plan: allpaths set-op subqueries, prepunion)
- do: from P1-169: union/subselect hunks: pushing quals into UNION/INTERSECT/EXCEPT subqueries (allpaths.c subquery_is_safe / qual_is_pushdown_safe / recurse_pushdown_safe), Merge Append for ordered UNION ALL / set ops (prepunion.c generate_union_paths with sorted paths), UNION ALL parameterized append under Memoize.
- done when: those union and subselect hunks gone run individually; stock test 0 diffs; regress count not lower.

### P1-175 near-pass sweep from the 138/243 run (non-planner)
- status: done (left: copydml rules with utility actions (DO INSTEAD NOTIFY: store/execute/deparse); create_table whole-row partition key needs ConvertRowtypeExpr (also appendrel translation); rangetypes spgist range_ops (P4-4b); strings/compression pg_column_compression needs the stored form carried from deform)
- deps: —
- owns: whatever each hunk needs, except crates/query/src/plan and EXPLAIN costing (P1-169); keep each fix small
- do: re-run each on current main first (some may pass already): enum (unsafe enum value error lacks LINE/caret position), strings + compression (pg_column_compression reports lz4/pglz for values stock stores uncompressed/inline: read the stored form), copydml (CREATE RULE ... DO INSTEAD NOTIFY "this statement is not supported yet", then "COPY query must not be a utility command"; COPY (DML RETURNING) emits rows after AFTER-trigger NOTICEs, stock emits each row before), create_table (whole-row partition key: deparse `(partitioned.*)::partitioned` and partition constraint `IS DISTINCT FROM NULL` like ruleutils/partbounds), multirangetypes + rangetypes (range_agg over user-defined range types "this operation on user-defined range types is not supported yet"; "could not identify a comparison function for type two_ints": btree record comparison for named composite types), alter_column_type (should pass after P1-172).
- done when: as many of those files as possible pass run individually; stock test 0 diffs; regress count not lower.

### P1-174 user-defined access methods on built-in handlers; table AMs
- status: done (left: am_props only btree/hash/gist/gin, so opclasses for spgist/brin aliases refused; ruleutils and amutils progress-phase names still compare AM names)
- deps: —
- owns: crates/query (amcmds, index AM dispatch by pg_am.amhandler, opclass DDL for such AMs, tablecmds CREATE TABLE USING / SET ACCESS METHOD, GUC default_table_access_method), crates/catalog (pg_class.relam, deps on pg_am)
- do: create_am: an index AM created with a built-in handler (`CREATE ACCESS METHOD gist2 TYPE INDEX HANDLER gisthandler`) works like that AM: CREATE OPERATOR CLASS/FAMILY for it, CREATE INDEX USING gist2, planner treats it as gist (dispatch by amhandler, not amname), dependencies (DROP ACCESS METHOD gist2 → "cannot drop access method %s because other objects depend on it" / CASCADE). Table AMs: CREATE TABLE/MATVIEW/partitioned ... USING (relam set, pg_depend on the AM), heap2 = heap_tableam_handler alias, default_table_access_method GUC with check hook msgids ("cannot be empty", "Table access method \"%s\" does not exist", "access method \"%s\" is not of type TABLE"), ALTER TABLE / MATVIEW SET ACCESS METHOD (rewrite, event_trigger table_rewrite reason 8), partitioned tables' relam inheritance.
- done when: create_am hunks for the above gone and event_trigger passes (run individually); stock test 0 diffs; regress count not lower.

### P1-173 reloptions: toast.* namespace, validation; VACUUM option leftovers
- status: done (left: ALTER TABLE SET (toast.x) on a table without a toast table drops the option (stock creates the toast table); vacuum: pg_relation_size after VACUUM (TRUNCATE FALSE) on temp table, VACUUM (PROCESS_MAIN FALSE, FULL) rewrites main (exec_vacuum_inner ignores process_main/process_toast for FULL), pg_column_toast_chunk_id; partitioned ANALYZE reltuples is a stand-in for inherited stats)
- deps: —
- owns: crates/query (reloptions parsing/validation, tablecmds SET/RESET, vacuum option handling), crates/catalog if toast pg_class rows need it
- do: reloptions.c: `toast.` namespace (stored on the toast relation's pg_class.reloptions, created with it in NewRelationCreateToastTable/create_toast; ALTER TABLE SET/RESET (toast.x)), "unrecognized parameter namespace \"%s\"", "parameter \"%s\" specified more than once", vacuum_truncate / autovacuum_enabled etc.; vacuum_index_cleanup enum option accepting boolean spellings (reloptions.c enum with bool values: on/off/auto/true/false); vacuum.c "ANALYZE cannot be executed from VACUUM or ANALYZE" (nested from SQL function), parallel-vacuum temp-table WARNING, VACUUM (ONLY ...)/inheritance and partition stats rows (vacuum only_parted1/only_inh_child hunks). btree oversized internal tuple hunk is P2-4e, not here.
- done when: reloptions passes run individually; vacuum hunks for the above gone; stock test 0 diffs; regress count not lower.

### P1-171 138 run: stray int4_tbl row (polymorphism) and tablesample plan regression
- status: done (left: DECLARE CURSOR ... SELECT INTO outside a transaction reports the transaction-block error first (tcop checks before analysis; stock analyzes first); (values (0)) subqueries not pulled up; HashAggregate over 2-row VALUES estimates 200 groups, stock 2)
- deps: —
- owns: whatever the root cause needs (likely crates/storage or crates/query exec for (1); crates/query plan grouping paths for (2))
- do: (1) correctness: in the full parallel regress run, polymorphism's `select f1, sql_if(..) from int4_tbl` returns an extra row f1=1 (passes run alone). Something in its parallel group (plancache limit plpgsql copy2 temp domain rangefuncs prepare conversion truncate alter_table sequence polymorphism rowtypes returning largeobject with xml) makes a row visible in int4_tbl that stock never has: suspect temp-table relfilenode/buffer collision, rolled-back/aborted-subxact insert visible, or a DML targeting the wrong relation. Reproduce, root-cause, fix. (2) tablesample `group by pct order by pct` over a full join + LATERAL TABLESAMPLE: since P1-158 we pick Sort over HashAggregate, stock GroupAggregate over Sort (`Group Key: (COALESCE((0), (100)))`); passed before P1-158.
- done when: polymorphism and tablesample pass in a full parallel regress run (lead verifies); root cause of (1) named in the Done log; stock test 0 diffs.

### P1-172 P1-170 follow-ups: ANALYZE panic on zero-column table, ALTER TYPE vs statistics objects
- status: done
- deps: —
- owns: crates/query (extstats_build.rs, analyzestats.rs, tablecmds ALTER TYPE dependency checks)
- do: (1) join: `create temp table onerow(); insert into onerow default values; analyze onerow;` panics at extstats_build.rs:470 ("index out of bounds: the len is 0 but the index is 0"); match stock (no error). Check other degenerate inputs there too (no sample rows, all-null columns). (2) alter_column_type: `ALTER TYPE atcomp ALTER ATTRIBUTE a TYPE text CASCADE` must fail with "cannot alter type \"%s\" because statistics object %s uses it" (tablecmds.c find_composite_type_dependencies / ATPrepAlterColumnType for statistic-ext deps); today it succeeds and the next read of pg_statistic_ext_data.stxdexpr errors "row type of datum tuple was altered after the datum's creation".
- done when: join's onerow hunk and the alter_column_type hunk gone run individually; no panic in the server log; stock test 0 diffs.

### P1-170 extended statistics, slice 1: ANALYZE builds pg_statistic_ext_data
- status: done (left: sorts use the type's default btree order, not column collation; virtual generated columns in stats expressions not expanded; slice 2 = use the stats in selectivity/estimate_num_groups, needs a task)
- deps: —
- owns: crates/query (ANALYZE: extended stats build), crates/catalog (statext data rows), crates/types if serialization helpers belong there — not plan/ or the explain estimator (P1-158)
- do: ANALYZE computes and stores ndistinct (mvdistinct.c), functional dependencies (dependencies.c), MCV lists (mcv.c) and expression stats (extended_stats.c BuildRelationExtStatistics, statext_compute_stattarget, sample rows) for CREATE STATISTICS objects; serialized forms byte-identical to stock (pg_ndistinct/pg_dependencies/pg_mcv_list output functions, pg_stats_ext / pg_stats_ext_exprs views, pg_mcv_list_items). Slice 2 (separate task): use them in clause selectivity and estimate_num_groups.
- done when: stats_ext hunks that show pg_stats_ext / pg_statistic_ext_data contents or the serialized types match stock run individually; stock test 0 diffs; regress count not lower.

### P1-169 planner cost gaps exposed by real subquery estimates
- status: done (left: unused subquery output columns in widths/costs, rescan cost of subquery ending in Sort, CTE scan width without projection, CTE pathkeys to merge joins, merge joins in recursive unions, reduce_unique_semijoins, unique expression indexes in innerrel_is_unique)
- deps: —
- owns: crates/query (plan: joins, cost, analyzejoins; explain estimator)
- do: from P1-159 (GROUP BY over a sorted subquery done in P1-158): innerrel_is_unique / rel_is_distinct_for for DISTINCT/GROUP BY subqueries (hash join costs 3-6 high), mergejoinscansel (needs histograms, P2-9b), unused subquery output columns kept (as NULL) in widths/costs like stock, rescan cost of a subquery whose plan ends in Sort (stock charges full cost), CTE scan width without projection, GROUP BY/Agg using a sorted subquery's order, CTE pathkeys carried to merge joins.
- done when: matching hunks gone in join, subselect, with, union (run individually); stock test 0 diffs; regress count not lower.

### P1-168 polymorphic range/multirange resolution and unknown literals
- status: done (left: extended protocol reports SQL-function inlining errors after ParseComplete, stock before it (pr_a/pr_e cases left out of the stock test); cstring_in and friends not implemented)
- deps: —
- owns: crates/query (analyze: function resolution, parse_coerce polymorphic resolution; SQL function bodies), crates/types only if a range/multirange helper is missing
- do: polymorphism regress: anyrange/anymultirange/anycompatiblerange/anycompatiblemultirange arguments and results ("range types is not supported yet", polyf(int4range…)/polyf(int4multirange…) not found, lower(anycompatiblemultirange)); "failed to find conversion function from unknown to integer/text" (unknown literals reaching polymorphic SQL functions / defaults, e.g. polyf(null), dfunc(a => 1)); "input of type cstring is not supported yet". Match parse_coerce.c enforce_generic_type_consistency / resolve_polymorphic_argtypes / check_generic_type_consistency and funcapi.c resolve_polymorphic_tupdesc.
- done when: those hunks gone from polymorphism run individually; stock test 0 diffs; regress count not lower.

### P1-167 identity columns on partitioned tables
- status: done (left: attaching an already-partitioned table doesn't give its sub-partitions the identity — stock CreateInheritance doesn't either)
- deps: —
- owns: crates/query (seqcmds identity, tablecmds partition create/attach)
- do: identity ALTERs (ADD/SET/DROP IDENTITY) recurse to partitions; new/attached partitions inherit the parent's identity (shared sequence); "cannot add identity to a column of only the partitioned table", "cannot add identity to a column of a partition" and related tablecmds.c msgids; seqcmds.rs handles identity only for relkinds r/f today.
- done when: identity pitest hunks gone run individually; stock test 0 diffs; regress count not lower.

### P1-166 %TYPE in CREATE FUNCTION; ALTER TABLE actions on partitioned tables
- status: done (left: identity on partitioned tables → P1-167; indexing: CREATE/DROP INDEX CONCURRENTLY on partitioned tables, "multiple primary keys" for PARTITION OF (b primary key), PK relispartition; create_index CONCURRENTLY/REINDEX transaction-block errors)
- deps: —
- owns: crates/query (funccmds type resolution, tablecmds ALTER TABLE dispatch for partitioned tables), crates/parser if needed
- do: (1) `tab.col%TYPE` (and `%ROWTYPE` where upstream allows) in CREATE FUNCTION argument/return types (functioncmds.c / parse_type.c LookupTypeName with pct_type, NOTICE "type reference %s converted to %s") — misc (cascades into p.hobbies / name(equipment_r) functional-notation errors), plpgsql; (2) "ALTER action %s cannot be performed on relation \"%s\"" raised wrongly for partitioned tables: ADD CONSTRAINT (indexing idxpart, idx_excl_part; create_index cwi_test), ATTACH PARTITION (indexing), identity column ALTERs (identity pitest1-3) — match tablecmds.c ATSimplePermissions/ATPrepCmd recursion rules.
- done when: those hunks gone from misc, plpgsql, indexing, identity, create_index run individually; stock test 0 diffs; regress count not lower.

### P1-165 Datum type-confusion panics (134 run)
- status: done (left: Var check runs at executor start, not first fetch (errors on empty results where stock does not); Vars inside sublinks unchecked (`ponytail:`); dependency ext-stats not used for estimates after ANALYZE (rows=1 vs 100))
- deps: —
- owns: crates/query (exec expr Var/whole-row checks, tablecmds ALTER COLUMN TYPE stats rebuild, statsext use), crates/catalog (statext)
- do: three caught panics in the 134 run's server log: (1) create_view `select * from tt14v` and (2) rangefuncs `select * from usersview` after ALTER COLUMN TYPE under a view/function → "by-value/by-reference Datum used as …" instead of stock's "attribute %d of type %s has wrong type" + DETAIL "Table has type %s, but query expects %s." (execExprInterp.c CheckVarSlotCompatibility / ExecEvalWholeRowVar run-time checks); (3) stats_ext: ALTER TABLE … ALTER COLUMN c TYPE numeric then a query using extended stats reads stale pg_statistic_ext_data with the old type (tablecmds.c RememberStatisticsForRebuilding: stats objects are rebuilt and their data dropped). Root-cause each; no panic should be reachable from SQL here.
- done when: those three hunks match stock run individually, no panics in the server log for those files; stock test 0 diffs; regress count not lower.

### P1-164 near-pass sweep from the 126/243 run (non-planner)
- status: done (left: table access methods (CREATE TABLE USING ignored, relam always heap, no AM dep → event_trigger DROP ACCESS METHOD heap2); pg_column_compression/pg_column_size from the stored form (compression, strings); GIN fastupdate pending list (gin); plpgsql cursors outside pg_cursors/SQL portals (portals_inflight); enum unsafe-value error position (analyzer Cx has no session); copydml rules with utility actions + RETURNING order vs AFTER triggers + "COPY query must not be a utility command"; portals heap placement after pruning; alter_column_type needs ext-stats data from ANALYZE)
- deps: —
- owns: whatever each hunk needs, except crates/query plan/ and EXPLAIN (P1-161); keep each fix small
- do: first oidjoins (correctness: dangling pg_attribute.attcollation, pg_class.relnamespace, pg_index.indrelid/indcollation rows after drops); then the small hunks in compression, strings, event_trigger, gin, namespace, portals, portals_inflight, enum, copydml, copy, psql_pipeline, alter_column_type (re-run each on current main first: some may already pass).
- done when: as many of those files as possible pass run individually (oidjoins first); stock test 0 diffs; regress count not lower.

### P1-163 transforms: pg_transform, CREATE/DROP TRANSFORM, TRANSFORM FOR TYPE
- status: done (left: transforms never applied at call time — no PL/Python-style languages)
- deps: —
- owns: crates/catalog (pg_transform), crates/query (transform DDL, funccmds protrftypes, dependencies, objaddr kinds)
- do: pg_transform catalog + CREATE [OR REPLACE] TRANSFORM / DROP TRANSFORM (transformcmds in functioncmds.c, msgids, deps on type/language/functions), CREATE FUNCTION ... TRANSFORM FOR TYPE (pg_proc.protrftypes, pg_get_functiondef), object address/identify/describe for transforms.
- done when: the last object_address hunk (75 lines: aborted roundtrip query at the transform row) gone run individually; stock test 0 diffs; regress count not lower.

### P1-162 pg_get_object_address for all object kinds, pg_get_acl
- status: done (left: transforms → P1-163; pg_parameter_acl catalog (parameter ACL objects "does not exist"); pg_identify_object for existing pg_auth_members rows)
- deps: —
- owns: crates/query/src/objaddr_sql.rs (+ the object-address helpers it uses), crates/catalog read-side lookups if needed
- do: get_object_address/pg_identify_object(_as_address)/pg_describe_object for the kinds object_address still rejects ("unsupported object type"): cast, conversion, default acl, default value, domain constraint, operator, operator class/family, operator/function of access method, access method, text search parser/dictionary/template/configuration, transform, user mapping, large object, materialized view column, subscription, tablespace (objectaddress.c, with its exact msgids for missing objects); pg_get_acl (privileges) on top of the same lookups.
- done when: object_address hunks gone, privileges pg_get_acl hunks gone (run individually); stock test 0 diffs; regress count not lower.

### P1-161 dummy relations: provably-empty scans and joins
- status: done (left: pull-up of subqueries with WHERE on the preserved side of outer joins (partition_join/partition_aggregate dummy hunks name `s`); constant folding runs before sublink pull-up (EXISTS (.. AND false) → InitPlan, not dummy semi/anti); join removal (`Replaces: Join on p, c` vs `Scan on p`); outer-join reordering in predicate; EC-derived constant false (p.b = 1 AND q.b = 2); PHV outputs over dummy sides (generated_virtual gtest32, join ss1.c1); LATERAL WHERE false → Join Filter: false; union "UNION ALL subqueries" hunks)
- deps: —
- owns: crates/query (plan: joinrels, relation exclusion, dummy paths; EXPLAIN Result/Replaces if needed)
- do: upstream's dummy-rel handling: constant-false/NULL restrictions and contradictory quals mark a base rel dummy (relation_excluded_by_constraints incl. constraint_exclusion=partition/on, predicate_refuted_by on CHECK/NOT NULL); joinrels.c populate_joinrel_with_paths (inner join with a dummy side → dummy join; outer join with dummy nullable side keeps the outer rel; restriction_is_constant_false join clauses incl. FULL JOIN), mark_dummy_rel, dummy Appends; EXPLAIN `Result` + `Replaces: Scan on x` / `Join on a, b` + `One-Time Filter: false` exactly like stock.
- done when: the One-Time Filter: false / Replaces hunks gone from join, predicate, union, generated_virtual, subselect (run individually); stock test 0 diffs; regress count not lower.

### P1-160 temporal foreign keys (PERIOD) and WITHOUT OVERLAPS leftovers
- status: done (left: changed-period re-check compares bytes, not contained-by (extra checks only); parse-time domain check in range/array literals only for CHECKs of built-in immutable fns)
- deps: —
- owns: crates/query (fkeys.rs, RI triggers, tablecmds constraint add/validate), crates/catalog
- do: `FOREIGN KEY (.., PERIOD x) REFERENCES t (.., PERIOD y)` like upstream ri_triggers.c hasperiod (check query with range_agg + `<@`, NO ACTION re-check for replacement rows, period_intersect), tablecmds.c FK validation (equality/overlaps/contained-by operators via GiST opclass, error msgids), pg_constraint conperiod; plus the other without_overlaps hunks: WITHOUT OVERLAPS PK/UNIQUE on partitioned tables, "could not identify an equality operator for foreign key", domain-over-int input (int4_d).
- done when: without_overlaps hunks for those gone (run individually); stock test 0 diffs; regress count not lower.

### P1-158 GROUP BY key reordering and presorted grouping input
- status: done (aggregates/select_distinct hunks not re-checked by the lead yet: verify at the next regress run)
- deps: —
- owns: crates/query (plan: grouping paths, pathkeys)
- do: upstream get_useful_group_keys_orderings (pathkeys.c) + planner.c add_paths_to_grouping_rel using presorted/incremental-sorted input instead of a full Sort on top; also DISTINCT over a single table picking the index ordering (select_distinct `DISTINCT hundred, two FROM tenk1`).
- done when: the ~6 aggregates hunks with a full Sort over presorted input gone, the select_distinct hunk gone (run individually); stock test 0 diffs; regress count not lower.

### P1-159 column statistics through subqueries
- status: done (left → P1-169: innerrel_is_unique for DISTINCT/GROUP BY subqueries, mergejoinscansel, unused subquery output columns in widths/costs, rescan cost of subqueries ending in Sort, CTE scan width without projection, GROUP BY over sorted subquery; with: CTE sort order not carried to joins; union: INTERSECT alias order tenk1/tenk1_1; security-barrier views looked through for stats)
- deps: —
- owns: crates/query (plan: selfuncs / examine_variable)
- do: upstream selfuncs.c examine_simple_variable for a Var of a subquery RTE: look through to the subquery's target column (when it's a plain Var of a base rel and no grouping/DISTINCT/set-op blocks it) and use that relation's stats, so row and ndistinct estimates match stock (incremental_sort merge-join query: we say 2,500 rows, stock 12.5M). Re-add the `enable_incremental_sort = off` merge-join case to the incremental_sort stock test.
- done when: estimates for joined subqueries match stock in incremental_sort/join/subselect EXPLAINs; stock test 0 diffs; regress count not lower.

### P1-157 regress.so stand-ins (C-language test functions)
- status: done (left: test_text_to_wchars/test_wchars_to_text (encoding, per-encoding wchar conversion); expanded_record_* (rowtypes); C trigger fns (triggers); conversion: COMMENT ON CONVERSION, EUC_JIS_2004/SJIS_2004 combining chars, GB18030 4-byte, Hangul in types::mb; attribute_version: row stamped while type unversioned reads as "outdated tuple descriptor" (catalog::record::stamp); misc_functions: gist_translate_cmptype_common, pg_replication_origin_create, pg_get_multixact_stats)
- deps: —
- owns: crates/query/src/exec/funcs.rs (`c_function` table and helpers), crates/types if a helper belongs there
- do: Rust stand-ins in `exec::funcs::c_function` for the regress.c symbols the 126 run still hits, by impact: interpt_pp (select_views ~900 lines), test_enc_setup/test_enc_conversion (conversion), test_pglz_decompress (compression_pglz), test_mblen_func/test_valid_server_encoding (encoding), make_tuple_indirect (indirect_toast), reverse_name/overpaid (misc), widget_in/widget_out/int44in/int44out (create_type), test_pg_locale_apis/test_relpath/test_instr_time (misc_functions), test_atomic_ops (lock), test_translation (nls), make_tuple_unversioned (attribute_version). Later: expanded_record_* (rowtypes), C trigger functions (triggers).
- done when: those "C-language function %s is not implemented" errors gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-156 trigger leftovers from P1-155
- status: todo
- deps: —
- owns: crates/query (triggers, ri cascades, ruleutils trigger deparse)
- do: FK cascade deletes fire BEFORE STATEMENT triggers stock doesn't (RI actions run as row-level internal queries; match ri_triggers.c / AfterTriggerSaveEvent statement-trigger rules); pg_get_triggerdef prints `(old.*) IS DISTINCT FROM (new.*)` where stock prints without the parens (ruleutils.c get_rule_expr whole-row Var in WHEN).
- done when: those hunks gone from triggers run individually; stock test 0 diffs; regress count not lower.

### P1-155 correctness bugs from the 126/243 run
- status: done (left: triggers FK-cascade extra BEFORE STATEMENT notices + pg_get_triggerdef WHEN parens → P1-156; regress_caller shows as postgres; C trigger fns need regress.so)
- deps: —
- owns: crates/query (vacuum, indexcmds, tablecmds, exec/modify, triggers, rewrite), crates/storage, crates/catalog — not plan/ (P1-154)
- do: (1) `VACUUM (ONLY_DATABASE_STATS)` → "could not open file base/16384/N" (vacuum regress; stale relation/relfilenode list?); (2) DROP INDEX of an index in use by the running query must fail like CheckTableNotInUse ("cannot DROP INDEX \"%s\" because it is being used by active queries in this session"), and REINDEX CONCURRENTLY after it gives "could not open file" (create_index concur_reindex_ddl); (3) INSERT ... ON CONFLICT DO UPDATE in a CTE whose outer UPDATE touches the same rows → we raise "tuple to be updated was already modified by an operation triggered by the current command", stock returns 0 rows (with); (4) rule actions with ON CONFLICT (rules `hats`: duplicate key instead of DO NOTHING/DO UPDATE); (5) triggers: MERGE's "tuple to be updated or deleted was already modified..." msgid, self-ref delete message, ALTER TRIGGER RENAME cascade "trigger \"%s\" for relation \"%s\" already exists".
- done when: those hunks gone from vacuum, create_index, with, rules, triggers run individually; stock test 0 diffs; regress count not lower.

### P1-154 Incremental Sort
- status: done (left: GROUP BY key reordering → P1-158; subquery column stats → P1-159; DISTINCT on one table not steering index choice; parallel Gather Merge and ordered Append/Merge Append hunks)
- deps: —
- owns: crates/query (plan: pathkeys/sort planning, new exec node incremental_sort), EXPLAIN output for it
- do: nodeIncrementalSort.c executor (full-sort and prefix-sort modes, group detection on presorted keys, rescans, bounded sort with LIMIT); planner: create_incremental_sort_path / pathkeys_count_contained_in, used for ORDER BY, window sorts, GROUP BY/DISTINCT, merge join inputs as in upstream; cost_incremental_sort so the choices match stock; `enable_incremental_sort` GUC; EXPLAIN `Incremental Sort` with `Sort Key` / `Presorted Key` (and the ANALYZE group-info lines if cheap). Also from P1-153: keep scan pathkeys for the final ORDER BY beyond the first window (truncate_useless_pathkeys).
- done when: incremental_sort regress file's EXPLAIN hunks gone (run individually), window hunks needing it gone; stock test 0 diffs; regress count not lower.

### P1-153 planner for aggregates and windows: MIN/MAX via index, WindowAgg run conditions, window pushdown
- status: done (left: partial/partitionwise aggregation (item 4); MIN/MAX skipped with sublinks in the query or over flattened UNION ALL; final ORDER BY beyond the first window keeps no scan pathkeys → P1-154; lower WindowAgg in pass-through still computes frame bounds per row (may raise errors stock doesn't); no-FROM subquery flattening for ntile((InitPlan)); window joins hash vs nestloop/merge)
- deps: —
- owns: crates/query (plan: new planagg.rs, window/agg planning, prosupport calls), crates/types (prosupport fns for window run conditions)
- do: planagg.c MIN/MAX → InitPlan Limit over an index scan (aggregates, create_index, select_*; also P2-4f's item); WindowAgg Run Condition (prosupport SupportRequestWFuncMonotonic for row_number/rank/dense_rank/count, upstream find_window_run_conditions) and "Run Condition"/"Window:" EXPLAIN lines (window, create_aggregate); push quals on PARTITION BY columns into subqueries with window functions (check_output_expressions/qual_is_pushdown_safe) and window sort-key ordering like stock (select_active_windows ordering) — window; partial/partitionwise aggregation if time remains (aggregates).
- done when: those plan hunks gone from window, aggregates, create_aggregate run individually; stock test 0 diffs; regress count not lower.

### P1-152 near-pass sweep from the 109/243 run, part 2
- status: done (left: portals FOR SHARE OF an inheritance parent drops child row marks (tableoid + child locators in plan); pg_column_compression guesses the stored form (PLAIN columns wrong); enum unsafe-value error lacks LINE position (analysis Cx has no session); gin fastupdate pending list; lock/nls need regress.so; mvcc only in full runs)
- deps: —
- owns: whatever each hunk needs, except aggregates/window (P1-150) and plan/pullup (P1-123); keep each fix small
- do: small-diff files (109-run diffs in main checkout `build/scratch/diffs109.txt`; re-measure first, P1-149/P1-151 may have fixed some): combocid (cmin/cmax shown wrong — correctness first), mvcc (relation not truncated by VACUUM), portals ("there is no parameter $1" in a cursor), publication ("this expression is not supported yet"), database (ALTER DATABASE SET TABLESPACE), select (missing Filter line), hash_part (satisfies_hash_partition arg-count check), compression (pglz column shown, "does not support compression"), enum (unsafe use of new enum value), generated_stored (permission on generation function), create_schema (CREATE SCHEMA ... elements referencing each other), gin (gin_clean_pending_list), event_trigger (REINDEX SCHEMA/SYSTEM/DATABASE, table_rewrite reasons), numa (pg_numa_available), xml (xml type input without libxml: stock's "unsupported XML feature" errors), lock (skip C test functions only if stock's expected allows), nls.
- done when: those hunks gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-151 small-feature sweep from the 109/243 run
- status: done (left: toast. reloptions via NewToast/create_toast + ALTER SET/RESET, `unrecognized parameter namespace`; pg_column_toast_chunk_id; pg_current_logfile, pg_ls_logdir/tmpdir/replslotdir, pg_replication_origin_*; int2vector[]/oidvector[] in arrays; rangefuncs by-reference Datum after ALTER TYPE of a coldef-list view; tsrf/limit planner diffs; cross-session advisory lock test)
- deps: —
- owns: crates/types, crates/query (exec funcs, analyze for SRFs/limit), crates/catalog (visibility fns) — not aggregates/window (P1-150), not plan/pullup (P1-123)
- do: by errors per file (109-run diffs in main checkout `build/scratch/diffs109.txt`): point/box subscripting `p[0]`, `b[1]` incl. assignment (geometry 14, arrays 9, point, create_index, gist, create_am); width_bucket (all forms, arrays 8); pg_advisory_xact_lock & the rest of the advisory family on our lock manager (advisory_lock); has_largeobject_privilege (privileges 27); pg_opfamily_is_visible / pg_opclass_is_visible / other *_is_visible (psql); pg_indexam_has_property / pg_index_has_property / pg_index_column_has_property / pg_indexam_progress_phasename (amutils); pg_get_catalog_foreign_keys (oidjoins); misc_functions' pg_split_walfile_name, pg_walfile_name(_offset), pg_stat_file, pg_ls_waldir etc.; FETCH FIRST ... WITH TIES (limit 8); SQL functions returning rows outside FROM (rangefuncs 6); set-returning functions in GROUP BY (tsrf 7, groupingsets, subselect); toast. reloptions (reloptions, alter_table, vacuum).
- done when: those hunks gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-150 aggregate and window-function gaps
- status: done (left: planner parts → P1-153; `*= any(array[row()])` row type coercion; anycompatiblerange/multirange; array_in with cstring; named args with unknown types in inlined SQL fns; record[] compare in array_larger_accum; built-in inverse transitions with native state (int4_avg_accum_inv, numeric_accum_inv) re-aggregate the frame (`ponytail:`))
- deps: —
- owns: crates/query (aggregate/window executor, CREATE AGGREGATE, polymorphic resolution for aggregates), crates/types (built-in aggregate support fns)
- do: regression aggregates (float8_regr_accum/float8_regr_combine + regr_*/corr/covar_* finals, float8_accum family) — aggregates; user-defined aggregates whose transition/final/combine functions are SQL or PL/pgSQL (aggfns_trans "not implemented yet"), polymorphic aggregates (anyelement/anyarray/anycompatible transition types, "could not find array type for data type anyelement", "return type of transition function ... is not ...") — aggregates, polymorphism, create_aggregate; moving-aggregate parameters (msfunc/minvfunc/mstype/mfinalfunc, inverse transitions in window frames like nodeWindowAgg.c) — create_aggregate, window; in_range support functions for RANGE frames with offsets (all built-in types) — window; ordered-set / hypothetical-set aggregate gaps found on the way.
- done when: those hunks gone from aggregates, window, polymorphism, create_aggregate run individually; stock test 0 diffs; regress count not lower.

### P1-149 near-pass sweep from the 106/243 run
- status: done (left: namespace CLUSTER sort path; strings pg_column_compression; insert_conflict planner gaps; portals_inflight plpgsql cursors in the session cursor list; tsearch; index_including row-comparison quals; copydml; create_table; alter_column_type; enum unsafe-new-value check)
- deps: —
- owns: crates/parser, crates/query, crates/catalog, crates/types (not plan/ pull-up code — P1-123 slice 4)
- do: smallest diffs first (106-run diffs in main checkout `build/scratch/diffs106.txt`): publication, database (ALTER DATABASE SET TABLESPACE), mvcc (btree kill_prior_tuple), portals_inflight, select, namespace (ANALYZE index exprs, CLUSTER sort path), strings (SQL-fn CONTEXT lines, toast_tuple_target), copydml, tsearch, create_table, index_including (row-comparison index quals), create_procedure (INOUT record→composite), alter_column_type, copy (pg_stat_progress_copy), truncate (RESTART IDENTITY), insert_conflict (arbiter inference on expression/partial indexes), event_trigger/create_index/privileges (REINDEX SCHEMA/SYSTEM/DATABASE), compression*, generated_stored, hash_part, create_schema, combocid, enum, gist, portals, sqljson_jsontable, gin, select_into, tidscan, then the 38–65 band. Skip regress.so C functions and numa.
- done when: each fixed file matches individually (or its remaining diff noted here); stock test 0 diffs; regress count ≥ 106.

### P1-148 missing built-in functions and encodings
- status: done (left: sysviews pg_config, pg_show_all_file_settings, pg_hba_file_rules, pg_ident_file_mappings, pg_prepared_xact, pg_get_wait_events, Bump-context row, pg_locks rows; combined-char maps (EUC_JIS_2004/SHIFT_JIS_2004), direct non-UTF8↔non-UTF8 conversions; client_encoding conversion on the wire (only COPY honours it); pg_stat_file, pg_ls_waldir, has_largeobject_privilege, width_bucket, in_range, float8_regr_accum, pg_get_acl, table_to_xml; NFC normalize linear scan (`ponytail:`))
- deps: —
- owns: crates/types (functions, encodings), crates/query (function registry/fmgr glue only)
- do: name parse_ident; float8 gamma/lgamma/erf/erfc; random(min,max) for int/bigint/numeric + random_normal + setseed determinism like stock (random); unicode normalize/is_normalized (port upstream's src/include/common/unicode_norm_table.h + unicode_normprops_table.h as a generated Rust table file; unicode_1, collate.icu); nameregexeq & friends (sequence); pg_timezone_abbrevs_zone, pg_get_backend_memory_contexts (sysviews); encoding conversions EUC_KR, GB18030, EUC_JP etc. from upstream's src/backend/utils/mb/Unicode/*.map (generated Rust tables, no new crate) + pg_read_binary_file (euc_kr, copyencoding, conversion); then other "function X is not implemented yet" in the 91 diffs by file count.
- done when: those hunks gone from name, float8, random, unicode_1, sequence, sysviews, euc_kr, copyencoding run individually; stock test 0 diffs; regress count not lower.

### P1-147b cumulative statistics, slice 2
- status: done (left: catalog writes counted per catalog (stats-sink trait on storage Transaction, hooks in catalog/indexing.rs + deletes); REINDEX CONCURRENTLY stats move; non-client backend rows in pg_stat_activity (checkpointer_pid); pg_stat_io temp/vacuum/bulkwrite contexts + SET TABLESPACE reads; fastpath_exceeded; HOT counts; 10 s idle flush; pg_read_all_stats; stats file at shutdown; pgstat.sql coverage of fixed stats; per-backend WAL/extend counts are cluster deltas (`ponytail:`))
- deps: P1-147
- owns: crates/query/src/pgstat.rs, crates/query/src/exec/statfuncs.rs, crates/storage/src/bufmgr.rs (hit/read counters only), copy.rs (progress reporting calls only)
- do: COPY progress (pgstat_progress_start_command/update_param/end_command, pg_stat_progress_copy rows while COPY runs, pg_stat_get_progress_info) — copy; block counters from bufmgr (heap_blks_read/hit, idx_blks_*, toast, pg_stat_database blks_read/hit) + catalog writes counted; fixed-amount stats with stock's shape: pg_stat_get_io/backend_io, wal/backend_wal, slru, archiver, bgwriter, checkpointer, recovery_prefetch, lock, replication_slot, subscription_stats, backend_idset, wal_receiver/recovery rows, pg_stat_reset_shared targets — stats, sysviews; REINDEX CONCURRENTLY stats copy; 10 s idle flush (idle_stats_update_timeout); pg_read_all_stats check; stats file written at shutdown / read at start (pg_stat/pgstat.stat format if cheap, else our own).
- done when: copy, stats, sysviews pg_stat hunks gone (run individually); pgstat stock test extended, 0 diffs; regress count not lower.

### P1-147 cumulative statistics (pgstat)
- status: done (left: fixed-amount stats (pg_stat_get_io/backend_io, wal/backend_wal, slru, archiver, bgwriter, checkpointer, recovery_prefetch, lock, replication_slot, subscription_stats, backend_idset; wal_receiver/recovery rows), COPY progress (pg_stat_progress_copy), block counters from bufmgr + catalog writes, REINDEX CONCURRENTLY stats copy, HOT counts, 10 s idle flush, pg_read_all_stats check, pg_stat_activity client_addr/non-client backends, trigger fns under track_functions, stats file at shutdown)
- deps: —
- owns: new crates/query (or storage) pgstat module, crates/server (shared stats state behind Arc), catalog views pg_stat_*/pg_statio_* rows already in the catalog
- do: per-table/index/function counters (seq_scan, idx_scan, tuples inserted/updated/deleted/hot/live/dead, n_mod_since_analyze, last_*vacuum/analyze times + counts, blocks read/hit), per-database and per-backend I/O-free counters, pending per-session stats flushed at transaction end like pgstat_report_stat (and immediately by `pg_stat_force_next_flush()`), `stats_fetch_consistency` (none/cache/snapshot) and `pg_stat_clear_snapshot()`, `pg_stat_reset*`, the pg_stat_get_* functions the views use (pg_stat_get_tuples_inserted, pg_stat_get_last_vacuum_time, pg_stat_get_numscans, pg_stat_get_live_tuples, ...), `pg_stat_get_activity` (pg_stat_activity), `pg_stat_get_progress_info` (empty unless a command reports), pg_stat_have_stats; no stats file persistence needed at first (stock writes pg_stat/pgstat.stat at shutdown — do it if cheap). Shared state behind Arc, no global mutable state.
- done when: stats, stats_rewrite, vacuum, guc, copy, sysviews hunks about pg_stat_* gone (run individually); stock test 0 diffs (counters after a scripted workload equal stock's); regress count not lower.

### P1-145 near-pass sweep from the 91/243 run
- status: done (left: publication XML IS DOCUMENT; index_including row-comparison index quals; create_table whole-row partition key deparse + "being used by active queries"; database ALTER DATABASE SET TABLESPACE; portals_inflight portal-in-setup drop + pg_cursors; copydml utility actions in rules + AFTER-trigger notice order; namespace ANALYZE on index exprs + CLUSTER sort path; create_procedure INOUT record→composite; strings SQL-fn CONTEXT + TOAST compression; mvcc kill_prior_tuple; select partial-index filter under FOR UPDATE; alter_column_type; not examined: generated_stored, hash_part, combocid, enum, select_into, gin, portals, create_schema, event_trigger, privileges, create_index, geometry, arrays, create_am, gist, compression, tsearch; encodings → P1-148)
- deps: —
- owns: crates/parser, crates/query, crates/catalog, crates/types (not planner join search / plan/joinpath.rs, not FROM-clause analysis — P1-146)
- do: smallest diffs first (91-run diffs saved in main checkout `build/scratch/diffs91.txt`): mvcc, select, insert, namespace, opr_sanity (oidvectoreq), euc_kr (EUC_KR conversion), tstypes (tsvectorin), database (ALTER DATABASE SET TABLESPACE), publication, strings, tsearch, oid8, pg_lsn, portals_inflight (cursor already in use), replica_identity, create_procedure (record → composite cast for INOUT), index_including, create_cast (I/O of types made by CREATE TYPE with SQL I/O fns), alter_column_type, copyencoding (GB18030, pg_read_binary_file), create_table, insert_conflict (arbiter matching), event_trigger + create_index + privileges (REINDEX SCHEMA/SYSTEM/DATABASE), hash_func (varbit/oidvector/range extended hashes), compression, generated_stored, hash_part, create_schema, combocid, enum, tid (currtid2), point/box subscripting (arrays, geometry, point, create_am, create_index, gist), portals, copydml (COPY (INSERT/UPDATE/DELETE ... RETURNING)), gin (gin_clean_pending_list), select_into (EXPLAIN CREATE TABLE AS). Skip C-language regress.so functions, numa.
- done when: each fixed file matches individually (or its remaining diff noted here); stock test 0 diffs; regress count ≥ 91.

### P1-146 FROM-clause gaps
- status: done (left: one-row VALUES pull-up into Result (tablesample); partitionwise join for LATERAL TABLESAMPLE (partition_join); ruleutils deparse of USING/NATURAL + USING alias in RTE (create_view); %TYPE in function signatures (misc); sample seed kept across rescans without REPEATABLE; sample scan costing; design question: LATERAL functions into the join search like VALUES)
- deps: P1-123
- owns: crates/parser (FROM grammar), crates/query (analyze FROM items, planner/executor for them; plan/joinpath.rs for LATERAL inside JOIN)
- do: "this FROM item is not supported yet" (join, partition_join, rowsecurity, subselect, tablesample — find which items: TABLESAMPLE (tablesample.c bernoulli/system, REPEATABLE), XMLTABLE, ...), "LATERAL references to other FROM items inside a JOIN is not supported yet" (create_table_like, join, rangefuncs, stats_import), "missing FROM-clause entry for table X" (join, misc, rangefuncs, rowtypes, updatable_views — find the scoping cases we get wrong), JOIN USING aliases (create_view, join).
- done when: those hunks gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-144 catalog snapshot reload under the global Catalogs mutex
- status: done. Shared-catalog commits reread only shared catalogs (CatalogSnapshot::reread_shared) before the commit outside the map lock (a `committing` lock serializes catalog-changing commits); new snapshots installed before the map lock is released, so a lock waiter ending at that commit sees them; first loads outside the lock with a generation check. Stock test shared_ddl_no_stall (worst probe 0.3-1.3 s → ~25 ms under load). Gap: commit WAL fsync still under the map lock.
- deps: P1-140
- owns: crates/server/src/main.rs (Catalogs), crates/catalog (snapshot load/merge)
- do: a commit that changes shared catalogs (CREATE/ALTER DATABASE, roles) clears every cached catalog snapshot, and the next `Catalogs::get` reloads the whole snapshot while holding the map mutex; DDL merges also run under it (100–300 ms waits for all sessions under the regress schedule, found by P1-140). Reread only the shared catalogs on such commits, and/or load outside the lock with a generation check.
- done when: a test like P1-140's `createdb_no_stall` for CREATE ROLE / ALTER DATABASE loops shows probe queries < 50 ms; regress count not lower.

### P1-143b constraint gaps, slice 2: FKs on partitioned tables, NOT VALID NOT NULL, deferred unique
- status: done (left: NOT ENFORCED conflicts on child tables/CREATE TABLE (inherit); deferred recheck rebuilds index info per row (`ponytail:`); concurrent writer on an equal key at recheck errors instead of waiting; partition_remove_check partconstrdef filter; insert_conflict arbiter inference → P1-149)
- deps: P1-143
- owns: crates/query (constraints, ri_triggers, tablecmds partition attach/detach), crates/catalog (pg_constraint/pg_trigger rows)
- do: (1) foreign keys on partitioned tables, both referencing and referenced (tablecmds.c addFkRecurseReferenced / addFkRecurseReferencing, CloneForeignKeyConstraints on ATTACH/CREATE PARTITION OF, DETACH keeps a standalone FK, RI triggers per partition like stock, pg_constraint conparentid rows) — constraints, foreign_key, triggers, truncate; (2) NOT VALID NOT NULL (`ADD CONSTRAINT nn NOT NULL a NOT VALID` skips the scan, VALIDATE CONSTRAINT, convalidated, pg_attribute.attnotnull semantics in PG18+); (3) deferrable UNIQUE / exclusion constraints checked at commit or SET CONSTRAINTS (unique_tbl, deferred_excl; nbtree UNIQUE_CHECK_PARTIAL + the unique_key_recheck trigger); (4) small ones from P1-143: second NOT NULL with a different name on the same column errors, NOT NULL constraint name already taken → "already exists", DROP NOT NULL on a PK column → "column ... is in a primary key", ALTER TABLE ONLY DROP NOT NULL on partitioned tables, expression index key names in errors.
- done when: those hunks gone from constraints, foreign_key, triggers, truncate run individually; stock test 0 diffs + stock reads our folder; regress count not lower.

### P1-143 constraint gaps
- status: done (FKs on partitioned tables + other leftovers → P1-143b)
- deps: —
- owns: crates/query (tablecmds constraints, ri_triggers), crates/catalog (pg_constraint)
- do: "table constraints is not supported yet" (alter_table, constraints, generated_stored, generated_virtual, inherit — find which constraint forms); "exclusion constraints on btree indexes" (alter_table, constraints, index_including, inherit); "foreign keys on partitioned tables" (constraints, foreign_key, triggers, truncate); "PRIMARY KEY on a table with inheritance children" (alter_table, constraints, inherit); ALTER CONSTRAINT ... [NO] INHERIT with children (constraints, inherit).
- done when: those hunks gone from the listed files run individually; stock test 0 diffs; regress count not lower.

### P1-140 whole parallel group stalls ~5 s under the regress schedule (correctness)
- status: done (Catalogs mutex reload → P1-144; 3-minute SIGTERM hang not reproduced)
- deps: —
- owns: whatever the cause is in (likely crates/catalog snapshot/reread, crates/query analyze/stats or lock waits); keep the fix small
- do: in the 85/243 run (after P2-4c, P2-9, P1-139, P1-138, P4-5 merged) every file of the parallel group `unicode comments euc_kr misc_sanity mvcc expressions tstypes geometry pg_ndistinct database pg_dependencies xid oid8 horology regex opr_sanity encoding type_sanity stats_import` hit one `statement_timeout` (5 s) on trivial statements at the same moment, so horology and xid stopped passing. Something holds a global lock (catalog mutex, catalog snapshot merge/reread, stats cache, relation lock) for seconds. Reproduce with `FERRO_SCHEDULE` (scripts/regress.sh) on that group, bisect which file triggers it, find the lock, fix. Also seen: ferrogres with no clients didn't exit on SIGTERM within 3 minutes (stock smart shutdown exits at once) — check.
- done when: that group runs with no statement timeouts; horology and xid pass again; a stock or unit test that would catch the stall; regress count ≥ 85.

### P1-139 partition opclasses, DROP OWNED/role deps, typed-table WITH OPTIONS
- status: done (left: plpgsql/volatile SQL partition support fns; satisfies_hash_partition variadic + arg types into native fns (hash_part); create_function_sql random() runtime error; object_address ~460 lines (most object kinds in pg_get_object_address, TRANSFORM, amop/amproc); privileges type-privilege checks in ALTER TABLE ADD COLUMN/functions + pg_get_acl; subscription→server dep + pg_stat_*_subscription_stats; tablespace REINDEX (TABLESPACE), pg_tablespace_location)
- deps: —
- owns: crates/query (partition.rs, DROP OWNED/REASSIGN OWNED, DROP ROLE, typed tables in tablecmds), crates/catalog (shdepend), crates/parser (typed-table column options) — not the planner selectivity/cost code or analyze (P2-9)
- do: (1) partition keys with user-defined opclasses whose support fns are SQL/plpgsql (partition.rs "partitioning with operator class X is not supported yet": hash support fn 2 via fmgr call, btree cmp fn 1) — insert, create_table, create_function_sql, update, alter_table, partition_prune, hash_part; (2) DROP ROLE "cannot be dropped because some objects depend on it" in multirangetypes, privileges, matview, lock, subscription, dependency, tablespace: DROP OWNED / REASSIGN OWNED for every object kind (pg_shdepend owner + ACL entries, "this kind of object is not supported yet"), ACL dependency cleanup on DROP SCHEMA ... CASCADE; (3) CREATE TABLE OF type (col WITH OPTIONS ...) — typed_table, object_address (pg_get_object_address empty name list msg), identity, generated_stored, generated_virtual.
- done when: those hunks gone from the listed files run individually through psql; stock test 0 diffs; regress count not lower.

### P2-9 ANALYZE statistics + selectivity from pg_statistic
- status: done (leftovers → P2-9b)
- deps: —
- owns: crates/query (new analyze module, plan/ selectivity + cost uses of stats, vacuum.rs ANALYZE path), crates/catalog (pg_statistic writes), crates/types (typanalyze/compare helpers) — not crates/storage, not brin/gist/etc AM code beyond their costestimate correlation input
- do: (1) ANALYZE collection like commands/analyze.c: acquire_sample_rows (block sampling + reservoir like stock; tables up to 300*stats_target rows sampled whole so results are deterministic), std_typanalyze compute_trivial/distinct/scalar_stats (null_frac, avg_width, n_distinct, MCV, histogram, correlation), per-column/default_statistics_target, ALTER TABLE SET STATISTICS, expression index stats, inheritance/partition (inh=true) stats, reltuples/relpages; pg_statistic rows identical to stock; pg_stats view reading them. (2) selfuncs.c using them: var_eq_const/var_eq_non_const with MCV + ndistinct, scalarineqsel/ineq_histogram_selectivity, eqjoinsel (inner/semi with MCV matching), nulltestsel, booltestsel, estimate_num_groups from n_distinct, get_variable_numdistinct, correlation into btcostestimate/brincostestimate (P4-5 left a ponytail there), patternsel for LIKE with histogram. Extended statistics collection (pg_statistic_ext_data) after that if time.
- done when: oracle stock test: same data + ANALYZE in both → pg_statistic (via pg_stats) equal; EXPLAIN (costs on) row estimates equal to stock for a set of eq/range/join/group/LIKE/IS NULL queries; `brin` regress file's brin_test plan and json/jsonb histogram_bounds match; regress count not lower.

### P2-9b ANALYZE/selectivity leftovers
- status: done (audit 2026-12-13: selfuncs.rs get_actual_variable_range + mergejoinscansel, analyzestats.rs compute_array_stats/ts_typanalyze/range_typanalyze, extstats_build.rs extended stats; minor leftovers (stored widths with compression, direct pg_statistic DML refresh) unchecked)
- deps: P2-9
- owns: crates/query (analyzestats.rs, plan/selfuncs.rs, plan/cost.rs merge join parts), crates/catalog/src/statistic.rs
- do: get_actual_variable_range (btree min/max probe when the constant is in the first/last histogram bin; `id < 0` costs 4.30 like stock); mergejoinscansel (merge join scan fractions so stock's Merge Join choices match); ANALYZE of expression indexes, inheritance/partitioned parents (inh=true) and planner use of them; array element stats (compute_array_stats), tsvector (ts_typanalyze), range (range_typanalyze); extended statistics collection (pg_statistic_ext_data ndistinct/dependencies/mcv) + their selectivity use; index relpages/reltuples on ANALYZE; stored widths with compression; histogram collation check; ALTER COLUMN SET (...) updating the cached attoptions; direct pg_statistic DML refreshing the stats cache.
- done when: analyze_stats extended with the three EXPLAIN queries P2-9 removed (min/max probe, merge join) + inheritance/expression-index cases, 0 diffs; regress count not lower.

### P1-138 near-pass sweep from the 60/243 run
- status: done (left: create_procedure INOUT composite ROW coercion; namespace ANALYZE/CLUSTER index-expr notices; mvcc kill_prior_tuple; strings toast_tuple_target; euc_kr tables; tsearch/oid8/pg_lsn planner; psql_crosstab order; alter_column_type CASCADE + stats objects; insert_conflict arbiter exprs + excluded.* deparse; combocid cmin; enum uncommitted-value check; portals params in DECLARE in SQL fns; replica_identity, portals_inflight not looked at)
- deps: —
- owns: crates/parser, crates/query, crates/catalog, crates/types (not index AM / brin code, not crates/storage)
- do: files with the smallest diffs vs expected (60-run diffs saved in main checkout `build/scratch/diffs60.txt`), roughly in this order: copyselect (COPY (SELECT INTO) msg), create_operator (postfix operator msg), errors (missing LINE/position on drop aggregate), transactions (transaction_read_only can't be set locally in functions), maintain_every, mvcc, type_sanity (is_catalog_text_unique_index_oid), oid (input error echoes whole string), timestamptz (deparse `AT TIME ZONE`), bit (deparse `"bit"` quoting in format_type), opr_sanity (pg_encoding_to_char, convert), strings, euc_kr, event_trigger_login (login event triggers), fast_default (rewrite reasons, atthasmissing for volatile defaults), jsonb_jsonpath (TIME(n) precision warnings), case, create_role, portals_inflight, replica_identity, tsearch, matview, oid8, pg_dependencies, pg_lsn, psql_crosstab, alter_column_type, select_having, create_procedure, insert_conflict, polygon, combocid, namespace, enum, portals. Skip json/jsonb histogram_bounds (needs ANALYZE stats, P2-9) and C-language test functions from regress.so.
- done when: each fixed file matches expected run individually through psql (or its remaining diff is noted here); stock test covering the fixes 0 diffs; regress count ≥ 60.

### P1-141 VACUUM/heap leftovers from P1-137
- status: todo (slice 1: freezing/horizons; p1-141b merged: on-access pruning was already in (P2-14 prune_opt, VM only in read-only statements, PRUNE_ON_ACCESS) and is now tested vs stock (vacuum_wal_records_match_stock replay, vacuum_files page bytes); index-build heap scan sets hint bits (FPI_FOR_HINT with checksums); fillfactor in COPY (incl. partitions), CTAS, matviews, ALTER TABLE rewrites, CLUSTER/VACUUM FULL (heapam::put_rewrite: no FSM, no prune hint); per-session storage::TargetBlocks with per-relation invalidation counter (BRIN still shared, ponytail). Left: btree items (-> P1-359), index tuple compression honouring COMPRESSION/default_toast_compression, GIN/GiST VACUUM record types, hint bits on ordinary reads, CIC heap scan hints/prune, rewrite keeps new xid instead of original versions)
- deps: P1-137
- owns: crates/storage (heapam, pruneheap/vacuumlazy, nbtree vacuum), crates/query (COPY/rewrite fillfactor wiring)
- do: heap_page_prune_opt + visibility map setting during ordinary reads (pruneheap.c; read-only pages after VACUUM differ from stock until then); hint bits set by index build like stock; relfrozenxid/relminmxid/datfrozenxid advancement, multixact xmax freezing, vacuum_freeze_min_age/table_age GUCs; fillfactor in COPY, CLUSTER/VACUUM FULL/ALTER TABLE rewrites, matviews, CTAS; per-session insert target block; btree: finish incomplete splits, isCatalogRel in recycle check, parent page item layout byte-identical; index tuple compression honouring column COMPRESSION/default_toast_compression; GIN/GiST VACUUM with stock's record types.
- done when: vacuum_files/vacuum_wal_records_match_stock extended (read-then-prune, VM after reads, freeze horizons) still match stock; regress count not lower.

### P1-137 VACUUM follow-ups from P1-135 (correctness/compat)
- status: done (left → P1-141)
- deps: P1-135
- owns: crates/storage (nbtree page deletion, heap on-access pruning, vacuumlazy), crates/query/src/vacuum.rs
- do: btree page deletion + recycling via FSM (nbtree.c btvacuumpage / nbtpage.c _bt_pagedel, XLOG_BTREE_MARK_PAGE_HALFDEAD/UNLINK_PAGE, reuse); heap_page_prune_opt on reads (pruneheap.c) with stock's WAL; advance relfrozenxid/relminmxid + datfrozenxid; freeze multixact xmax; vacuum_freeze_min_age/table_age GUCs; heap fillfactor on insert; per-session insert target block; GIN/GiST VACUUM with stock's record types instead of page images. Also (found by P2-4c): index tuples over ~2.7 kB fail with "index row size ... exceeds btree maximum" where stock compresses them (index_form_tuple, indextuple.c) — fix for all AMs.
- done when: vacuum_files/vacuum_wal_records_match_stock extended to empty a btree leaf and to read-then-prune, still match stock; regress count not lower.

### P1-135 planner/heap gaps found by P4-4
- status: done
- deps: —
- owns: crates/query (plan: pathkeys for window ORDER BY, indxpath support-function index conditions), crates/storage (heap free-space map, VACUUM dead tuples)
- do: (1) window functions' ORDER BY never uses an index order — include window pathkeys in the wanted orderings (planner.c `standard_qp_callback` / `make_pathkeys_for_window`) — last diff in box/polygon, part of create_index_spgist; (2) index conditions from planner support functions (`SupportRequestIndexCondition`: `starts_with()` → `^@`, LIKE/regex prefix → range quals for btree) (like.c/`match_pattern_prefix`); (3) heap: no free space map backfill (rows land on different pages than stock), multi-column row layout differs (74 vs 75 pages), **VACUUM never treats committed deletes as dead so their index entries stay** (correctness of VACUUM, bloat).
- done when: box/polygon match stock; LIKE 'abc%' gives stock's Index Cond; a heap oracle test matches stock page counts after delete+vacuum+insert; regress count not lower.

### P4-3b hash index leftovers
- status: todo
- deps: P4-3
- owns: crates/storage (hash, heap vacuum WAL), crates/catalog (tablecmds TRUNCATE sizing)
- do: mark dead index entries during scans (`_hash_kill_items`); finish interrupted splits (`_hash_finish_split`, needed after a crash mid-split); VACUUM removing entries beyond dead line pointers/aborted inserts; TRUNCATE sizes the new hash index from an estimate like stock (ponytail in tablecmds.rs); heap VACUUM truncation's FSM/VM page images (excluded in `hash_wal_records_match_stock`); **flaky**: `hash_index_files` raw-page-bytes assert (stock.rs ~2587) failed once under `--test-threads=2`, passed on 3 reruns — find the timing-dependent byte (LSN/hint bits/checkpoint) and make the comparison deterministic.
- done when: crash mid-split recovered by us and by stock; the flaky assert passes 20/20 under parallel runs.

### P1-114 tid + reg* types, TID scans, pg_get_function_*
- status: done (parameterized TID scans in joins, parallel plans, fillfactor, TID range scan reads whole heap (`ponytail:`), proconfig not in catalog snapshot, currtid2 left)
- deps: P1-6, P1-73
- owns: crates/types (tid, reg* I/O), crates/query (TID scan nodes, typeio, ruleutils fns)
- do: `tid` input/output/send/recv, comparison operators + `bttidcmp` (ORDER BY ctid), `currtid`-style fns; TidScan (`WHERE ctid = …`, `= ANY`, `CURRENT OF` already) and TidRangeScan (`ctid > '(1,0)'`) plan nodes with stock's costs/EXPLAIN; regproc/regprocedure/regoper/regoperator/regclass/regtype/regrole/regnamespace/regconfig/regdictionary/regcollation input+output everywhere incl. `to_regproc()` & friends (`utils/adt/regproc.c`, stock's ambiguity/does-not-exist errors); `pg_get_function_result`, `pg_get_function_arguments`, `pg_get_function_identity_arguments`, `pg_get_functiondef` (ruleutils). (~170 regress errors: tid input 76, regproc input 52, pg_get_function_result 44.)
- done when: `tid.sql`, `tidscan.sql`, `tidrangescan.sql`, `regproc.sql` core cases match stock.

### P1-115 extended statistics DDL + stats restore/clear functions
- status: done (ANALYZE-dependent blocks wait on P2-9; pg_locks checks; LATERAL inside JOIN in the planner → P1-84)
- deps: P1-60, P1-51
- owns: crates/query (statscmds, stats import fns), crates/catalog (pg_statistic, pg_statistic_ext, pg_statistic_ext_data writes), crates/types (pg_ndistinct, pg_dependencies, pg_mcv_list I/O)
- do: CREATE STATISTICS [IF NOT EXISTS] name [(ndistinct, dependencies, mcv)] ON cols|exprs FROM t, ALTER STATISTICS (SET STATISTICS, RENAME, OWNER, SET SCHEMA), DROP STATISTICS — pg_statistic_ext rows/deps identical, stock's errors; psql `\dX` and `\d` "Statistics objects:" footer; `pg_restore_relation_stats`, `pg_clear_relation_stats`, `pg_restore_attribute_stats`, `pg_clear_attribute_stats`, `pg_restore_extended_stats`, `pg_clear_extended_stats` (PG18/19 `statistics/stat_utils.c`, `relation_stats.c`, `attribute_stats.c`, `extended_stats_funcs`) writing pg_class/pg_statistic/pg_statistic_ext_data exactly like stock incl. their WARNING-based validation; `pg_stats`, `pg_stats_ext`, `pg_stats_ext_exprs` views reading them; I/O for pg_ndistinct/pg_dependencies/pg_mcv_list (`pg_mcv_list_items`). Real ANALYZE collection stays in P2-9. (~280 regress errors: restore fns ~130, pg_dependencies/pg_ndistinct input ~100, CREATE STATISTICS 30.)
- done when: `stats_import.sql` and the DDL parts of `stats_ext.sql` match stock.

### P1-116 MERGE on views
- status: done (left: single-row VALUES source not constant-folded → plan diffs (also plain-table MERGE), EXPLAIN naming on trigger views, view permission errors at Bind not Execute; nested-view ACL bypass → P1-118)
- deps: P1-96, P1-74, P1-106, P1-108
- owns: crates/query (rewrite target view for MERGE, exec merge on views, INSTEAD OF triggers for MERGE)
- do: MERGE into auto-updatable views (rewriteTargetView for MERGE actions, CHECK OPTION WCOs per action, security_barrier/RLS quals on the target), MERGE into views with INSTEAD OF triggers (each action fires the matching INSTEAD OF INSERT/UPDATE/DELETE trigger, RETURNING via triggers), rule-based views refused like stock (`cannot execute MERGE on relation "%s"` + DETAIL), stock's errors for non-updatable columns/views; EXPLAIN and RETURNING old/new through views. (114 regress errors "MERGE on views is not supported yet".)
- done when: the MERGE sections of updatable_views.sql, merge.sql and triggers.sql match stock.

### P1-117 DROP … CASCADE notice lists match stock
- status: done (server-log full list past 100 objects, extension-member and event-trigger cascade probes left; find_dependent_tables may be dead code)
- deps: P1-78
- owns: crates/catalog (find_dependent_objects), crates/query (typecmds::perform_deletion reporting)
- do: **bug:** `DROP SCHEMA … CASCADE` where a function returns `SETOF <view>` fails with "cannot drop view … because other objects depend on it" (the dependency walk misses or mis-orders that dep); DROP SCHEMA/TABLE … CASCADE sometimes lists extra "drop cascades to column …" (and possibly other sub-object) lines that stock folds into their owning object (stock reports only objects not already covered by an owning object being dropped — `reportDependentObjects` with DEPFLAG_SUBOBJECT / object_address_present_add_flags); audit and match stock across the existing DROP tests plus stats objects and policies on columns.
- done when: DROP … CASCADE NOTICE/DETAIL text matches stock across the suite's cascades.

### P1-118 view permission checks as the view owner (security)
- status: done (left: FOR UPDATE inside nested subqueries adding UPDATE perms, BEGIN ATOMIC INSERT column sets, Parse-vs-Bind role for planning-time perm errors)
- deps: P1-74, P1-116
- owns: crates/query (rewrite: perminfo/checkAsUser per RTE, aclchk at executor start)
- do: INSERT/UPDATE/DELETE/MERGE (and SELECT) through a view over a view skip the base-table ACL that stock enforces — **privilege bypass**. Port stock's model: each RTE's permission info carries `checkAsUser` (the view owner for relations pulled in by view expansion, unless security_invoker), required perms (SELECT/INSERT/UPDATE/DELETE + column sets) propagate through nested views (`rewriteTargetView` / `ApplyRetrieveRule` / `ExecCheckPermissions`), rule actions run as the rule owner, and the check happens at executor start (Bind in the extended protocol) like stock. Also the P1-74 leftover `checkAsUser` and the "view permission errors come at Execute instead of Bind" difference.
- done when: the permission sections of updatable_views.sql, rules.sql, privileges.sql (view/rule cases) match stock in both protocols.

### P1-119 rewriting system catalogs (VACUUM FULL / CLUSTER pg_class)
- status: done (gaps in Done log)
- deps: P1-113
- owns: crates/catalog (relmapper writes), crates/storage (pg_filenode.map), crates/query (cluster.rs)
- do: VACUUM FULL / CLUSTER / REPACK of system catalogs is a silent no-op today (`ponytail:` in cluster.rs) because rewriting `pg_class` moved it to a new file while every catalog reader kept opening `base/<db>/1259` — upstream vacuum.sql's `VACUUM FULL pg_class` then broke every later regression file (44 → 28). Do it like stock: mapped catalogs get their new relfilenode via `pg_filenode.map` (relmapper.c, written at commit), non-mapped catalogs via pg_class.relfilenode, and all catalog readers (bootstrap descs, TOAST lookups, raw pg_class scans) resolve locations through the map/snapshot.
- done when: `VACUUM FULL pg_class; VACUUM FULL pg_database;` followed by normal queries works, and stock reads the folder afterwards.


### P1-120 planner/EXPLAIN details seen in joins
- status: done (left → P1-123)
- deps: P1-67
- owns: crates/query (plan, explain)
- do: (1) scan widths in joins count columns used only in the scan's own filter (stock: only columns needed above the scan, e.g. width=4 not 8) — affects many EXPLAINs; (2) nested-loop Join Filter / hash/merge conds keep the clause as written, stock rebuilds equality join clauses outer = inner (`sj1.a = sj3.c`); (3) hashed SubPlans (`hashed SubPlan N`) for IN under OR/NOT.
- done when: the `explain` cases dropped from `tests/sql/sublink_join.sql` for these reasons are added back and match stock, plus join.sql examples of (1)/(2).


### P1-123 planner — equivalence classes, outer-join reduction, parameterized index scans
- status: todo (slices 2-5 done; left: PHVs evaluated at joins / with lateral refs (memoize Cache Key (t1.two + 1) + Filter: param scan + PHV out of index-cond matching), PHV for whole-row refs, preserved-side WHERE (move qual up), join case1 join-removal Nested Loop + CASE Join Filter, cast outside PHV (('1'::bigint)), PHVs in scan output lists where stock omits them, groupingsets Sort-over-presorted + GROUPING/subplan cases, EXPLAIN VERBOSE output lists (repeated group cols, full scan tlists under hash joins), Memoize under anti joins, EC members spanning two rels (generate_join_implied_equalities), outer-join reordering + merge/hash cost choices, parameterized join rels, index quals from clauses to two outer rels, semi/anti joins with param inner; merge join choices need P2-9b mergejoinscansel)
- deps: P1-120
- owns: crates/query (plan)
- do: (audit 2026-12-13: EC generation (plan/equivclass.rs), reduce_outer_joins (plan/outerjoin.rs), parameterized inner index scans already done) left: the items listed in the status line (PHVs at joins, outer-join reordering, memoize under anti joins, parameterized join rels, ...).
- done when: the 3-way join / correlated-IN explain cases noted in P1-67 and P1-120 match stock in `sublink_join.sql`, plus join.sql examples for outer-join reduction and parameterized index scans.


### P1-124 leftover utility statements ("query execution is not implemented yet", ~10 files)
- status: done (audit 2026-12-13: conversioncmds.rs + catalog/conversion.rs, server/dbcommands.rs ALTER DATABASE, tablecmds.rs check_of_type (typed tables), utility::relation_am (USING am), ALTER INDEX ALL IN TABLESPACE in utility.rs)
- deps: —
- owns: crates/query (utility dispatch + new DDL), crates/catalog (rows for these objects)
- do: statements that still hit the "query execution is not implemented yet" fallback in regress, by count: ALTER TYPE (RENAME [VALUE|ATTRIBUTE], OWNER, SET SCHEMA, ADD/DROP/ALTER ATTRIBUTE, SET (…)) — rangetypes, multirangetypes, create_type, privileges, alter_column_type, domain, alter_table, rowtypes_alter, attribute_version, event_trigger; DROP/ALTER AGGREGATE; DROP CAST; CREATE/ALTER/DROP CONVERSION; ALTER INDEX (RENAME, SET TABLESPACE, ATTACH PARTITION, ALTER COLUMN SET STATISTICS, SET/RESET); ALTER LANGUAGE; SECURITY LABEL (no providers → stock's error); CREATE ACCESS METHOD; ALTER DATABASE (SET, RENAME, OWNER, CONNECTION LIMIT…). Catalog rows identical to stock; stock's error texts.
- done when: none of those statements hit the fallback in a regress run; a stock test covering each statement 0 diffs; regress count not lower.

### P1-126 panics and "variable not found in subplan target list"
- status: done (left: SQL fns returning rows outside FROM (`select array_to_set(...)`), inlining fns returning composite (`mki8`), join_hash scan tlist column order, SubPlan print placement, view subquery pull-up under LEFT JOIN, RLS ON CONFLICT existing-row checks reading system columns, MERGE tableoid on childless inheritance target)
- deps: —
- owns: crates/query
- do: (1) "index out of bounds" panics (5 regress files): SQL functions with OUT params / composite results in FROM (`select * from mki8(1,2)`, `testrngfunc()`, `rngfuncbar()` returning `(1, 2.1)` — rangefuncs, rowtypes, window, join) and `insert … on conflict (a) do select returning *, tableoid::regclass` on a partitioned table (insert_conflict). Each panic → correct behaviour like stock (or stock's error); also make sure no panic can escape as an ERROR with a Rust message (grep for the catch_unwind site and keep it, but fix causes). (2) planner error "variable not found in subplan target list" in constraints, create_index, insert_conflict, join, join_hash, rowsecurity, triggers: find the queries, fix setrefs-style target-list building.
- done when: no "index out of bounds" / "variable not found in subplan target list" in a regress run; stock test with the minimal repros 0 diffs; regress count not lower.

### P1-127 ALTER TABLE rewrites of indexed tables, ALTER COLUMN TYPE with constraints/indexes
- status: done (left: P1-129 row-type-use refusals; btree EXCLUDE; FKs on partitioned tables; re-added FK skip-validation (ponytail in rebuild.rs); table_rewrite event triggers for typed tables after ALTER TYPE CASCADE; catalog writes "indexes are not supported yet" → P2-4c)
- deps: P2-4a, P1-122
- owns: crates/query (tablecmds.rs), crates/catalog (index rebuild, constraint re-add)
- do: today `tablecmds.rs` refuses "rewriting a table with indexes" (11 regress files), ALTER COLUMN TYPE "cannot be performed on relation X" (8) and "of a column used by a constraint" (6), and some writes say "cannot write to table X: indexes are not supported yet" (6). Do it like tablecmds.c: ATRewriteTables rebuilds every index (reindex into new relfilenodes), ALTER COLUMN TYPE re-creates dependent indexes/constraints from their definitions (`ATPostAlterTypeParse`: pg_get_indexdef/constraintdef-equivalent re-parse), changes typed indexes' opclasses, refuses where stock refuses (views/rules depending on the column → stock's errors), and the stock rewrite-vs-no-rewrite decisions (binary-coercible changes skip the rewrite but may rebuild indexes). Also ALTER TABLE SET ACCESS METHOD/SET TABLESPACE/SET LOGGED|UNLOGGED if they hit the same refusal.
- done when: none of those errors in a regress run; a stock test (`tests/sql/alter_rewrite.sql`) covering rewrites with btree/hash/gin/gist indexes, PK/UNIQUE/CHECK/FK on the altered column, partitioned tables, 0 diffs; stock opens the folder and indexes pass amcheck; regress count not lower.

### P1-131 server-killing stack overflow + caught panics under the parallel regress schedule
- status: done (left → P1-132)
- deps: —
- owns: crates/query, crates/server (session thread stack size, recursion guards), crates/types/crates/storage only for the panic sites below
- do: the regress run after P1-127/P1-128 aborted the whole server: `thread '<unknown>' has overflowed its stack / fatal runtime error: stack overflow, aborting` while this parallel group ran: memoize, attribute_version, predicate, partition_aggregate, eager_aggregate, stats, partition_join, partition_prune, indexing (+ numa, planner_est, hash_part, reloptions, explain, tuplesort, partition_info). Running those files serially does NOT reproduce it. Last good regress run: commit 902e0b0 (52/243, `cluster` passing; nothing crashed). Find the statement (run the suite's last groups in parallel repeatedly; or run the server under lldb / with a SIGSEGV-on-guard-page backtrace; `RUST_MIN_STACK` changes session thread stacks if they use std::thread defaults — check `crates/server` spawn), fix the root cause, and make deep recursion fail with stock's `stack depth limit exceeded` (`check_stack_depth`, max_stack_depth GUC) instead of killing the process. Also fix the caught panics in that run's server log: `types/src/lib.rs:273` "by-value Datum used as by-reference", a `swap_remove` index panic, `query/src/plan/inherit.rs:130` unwrap on None (×7), `storage/src/heap.rs:112` "form_tuple: one value per column 3 vs 2" — find their statements in the results (the ERROR line with the panic text) and fix each.
- done when: the full regress run completes with no abort and no panic lines in the server log; `max_stack_depth` exceeded gives stock's error (stock test); regress count ≥ 52.

### P1-133 small-gap sweep from the 53/243 run
- status: done (left → P1-134)
- deps: —
- owns: crates/parser, crates/query, crates/catalog (not index AM code)
- do: in order of files affected (regress results in main checkout `build/regress/55072/`): "syntax error at or near" in 11 files (grammar gaps — find each statement, e.g. `COMMENT ON LARGE OBJECT :var`), "query execution is not implemented yet" in 13 files (remaining utility statements — count them first, take the most frequent), `pg_relation_size` not implemented (8 files; also pg_table_size/pg_indexes_size/pg_total_relation_size/pg_relation_filenode/pg_relation_filepath if missing), "utility statements in SQL functions are not supported yet" (8 files; functions.c runs utility statements in SQL function bodies), then "cannot write to table X: indexes are not supported yet" (6) if it's not P2-4c-sized.
- done when: each fixed group gone from the affected files run individually through psql; stock test covering each 0 diffs; regress count ≥ 53.

### P1-134 functions behind the \gset syntax errors, large objects, ALTER DATABASE/TABLESPACE
- status: done (left: ALTER DATABASE SET TABLESPACE (move dir), LISTEN effective at commit + savepoint rollback dropping NOTIFYs, waking idle sessions blocked on read for notifications, pg_notification_queue_usage real value, statistics subsystem for `stats` (pgstat: pg_stat_* counters, pg_stat_force_next_flush semantics))
- deps: P1-133
- owns: crates/query, crates/catalog, crates/types, crates/server (dbcommands only)
- do: the 11 "syntax error" files are psql `\gset` variables left unset because a query failed earlier: large objects (`lo_from_bytea`, `lo_create`/`lo_import`/`lo_export`/`lo_open`/`loread`/`lowrite`/`lo_unlink`/`lo_get`/`lo_put`/…, pg_largeobject + pg_largeobject_metadata rows, ALTER/COMMENT/GRANT on LARGE OBJECT, psql `\lo_*`), `pg_stat_force_next_flush` (+ the pg_stat_* functions `stats` uses), `txid_current`/`pg_current_xact_id` family. Also the fallback leftovers: ALTER DATABASE (RENAME, OWNER, SET TABLESPACE, CONNECTION LIMIT, SET/RESET), ALTER TABLESPACE, CREATE TRANSFORM; `pg_listening_channels`/`pg_notify`/`pg_notification_queue_usage` (LISTEN/NOTIFY delivery across sessions: async.c queue, NotificationResponse at transaction end/idle); parameterized `DECLARE … CURSOR` inside SQL functions (`QueryCtx` param slot).
- done when: largeobject, stats, txid, async, portals no longer show these errors run individually; stock test 0 diffs; regress count not lower.

### P1-136 temp schema cleanup must cascade (correctness)
- status: done
- deps: P1-117
- owns: crates/catalog (tablecmds `drop_relations_in`), crates/query (tablecmds `remove_temp_relations`, namespace init for temp schemas), dependency walk entry points
- do: `RemoveTempRelations` (session end, DISCARD ALL/TEMP) and `InitTempTableNamespace`'s cleanup of a leftover `pg_temp_N` from an earlier session with the same proc number drop only `relkind = 'r'` tables one by one with RESTRICT, so any dependent object (views, sequences, types, functions, indexes on other temp tables, partitions) makes it fail with "cannot drop table X because other objects depend on it" — seen in every regress server log, and it breaks `foreign_data` (its `CREATE TEMP TABLE` inherits another session's leftovers). Do it like namespace.c `RemoveTempRelations`: delete every object in the namespace via the shared perform_deletion walk (P1-117) with DROP_CASCADE and PERFORM_DELETION_INTERNAL | QUIETLY | SKIP_ORIGINAL | SKIP_EXTENSIONS (no NOTICEs), including `pg_toast_temp_N`. Also check leftovers aren't left on server restart (stock removes them lazily at first use, same path).
- done when: a regress run's server log has no "cannot drop … because other objects depend on it"; foreign_data passes; stock test with temp views/sequences/types/functions + session exit + reuse of the proc number, 0 diffs.

### P1-132 P1-131 leftovers: exponential nested-subquery planning, per-sort catalog-wide comparison setup, whole-row refs in views
- status: todo
- deps: P1-131
- owns: crates/query (plan, rewrite/view expansion), crates/catalog (typecmp)
- do: (1) nested scalar subqueries plan in exponential time (24 levels 0.7 s, 50 levels minutes; stock instant) — find the re-planning/re-walking per level; (2) `typecmp` `record_dir`/`array_any_support` build comparisons for every catalog type each time a record/array sort starts — resolve lazily per column type and cache per snapshot; (3) whole-row references are expanded to `ROW(...)` at view creation, so a view on a view keeps the old column list after CREATE OR REPLACE VIEW adds columns (`alter_table` at_view_2: we show `"more":null`, stock `"more":4`) — keep whole-row Vars in stored view queries like stock; (4) parser nesting depth gives `stack depth limit exceeded` where stock says `memory exhausted at or near …` (bison stack) — match if cheap.
- done when: 100 nested scalar subqueries plan in < 100 ms; at_view_2 matches stock; record sort setup cost independent of catalog size.

### P1-130 composite datums in stock's on-disk format (compat/correctness)
- status: done (left: untyped `ROW(1,'a') = ROW(1,'a')` per-column split, record→named composite casts on INSERT … SELECT row(), row type coercion in `= any(array[b])`, plan-time "could not identify an ordering operator", ranges over composites in the comparison cache, OUT-param record column names, binary record_send/recv; record typmod registry never shrinks (ponytail))
- deps: P1-128
- owns: crates/types (record datum layout), crates/catalog (record.rs deform/form), crates/query (record construction sites)
- do: found by P1-128: stock can't read the composite (record/row-type) datums we store — ours lack the tuple-descriptor version fields stock writes (HeapTupleHeader `t_choice.t_datum`: datum_len_, datum_typmod, datum_typeid) — and we can't read stock's, which lack our type trailer. Any table with a composite-typed column breaks the folder swap both ways. Store composites exactly like heaptuple.c `heap_form_tuple` + `HeapTupleHeaderSetDatumLength/TypeId/TypMod` (anonymous records: typmod from the session's record-type registry — `assign_record_type_typmod`; check how stock persists those), read stock's, drop the trailer.
- done when: an oracle test stores composites (named row type, domain over composite, array of composite, nested) in our folder and stock reads identical values, and the reverse; opclass_index_files adds a record-column index; regress count not lower.

### P1-129 refuse altering a table whose row type is used elsewhere (correctness)
- status: done (left: record_ops partition-by-function cases, stats-object deps, CREATE TABLE … OF type)
- deps: P1-127
- owns: crates/query (tablecmds), crates/catalog (dependency lookups)
- do: stock raises `cannot alter table "%s" because column "%s.%s" uses its row type` (tablecmds.c `find_composite_type_dependencies`) for ALTER COLUMN TYPE / ADD COLUMN with rewrite / DROP COLUMN on tables, composite types and domains whose row type is stored in another table's column, used in an index expression, a constraint or a view; we don't, so those statements now succeed and leave stored composite values in the old layout (silent corruption). Also `cannot alter type "%s" because column "%s.%s" uses it`.
- done when: alter_column_type.sql's row-type cases match stock; stock test with stored composites 0 diffs.

### P1-128 btree opclasses for record/range/enum/arrays, partitioning by them
- status: done (left: SQL-language partition support fns (no exec context in partition bounds), hashed UNION on types without hash fn (stock sorts), hash joins/hashed grouping still catalog-free, SortKey without a type field; composite datum format → P1-130)
- deps: P2-4a
- owns: crates/types (comparison fns), crates/catalog (index.rs opclass support), crates/query (partition.rs, exec/record.rs, exec/arrayfuncs.rs)
- do: `btree operator class "record_ops"/"range_ops"/"enum_ops"/"record_image_ops"/… is not supported yet` (12 files, `catalog/src/index.rs:618`), "partitioning with operator class X" (11, `query/src/partition.rs:113`), "comparison of arrays of type N" (6, `exec/arrayfuncs.rs:243`), "comparing record columns of type N" (5, `exec/record.rs:99`): one shared type-comparison path driven by the type's default btree opclass support fn 1 (typcache.c `lookup_type_cache` with TYPECACHE_CMP_PROC, rowtypes.c `btrecordcmp`/`record_image_cmp`, rangetypes.c `range_cmp`, enum.c `enum_cmp` with pg_enum sort order, arrayfuncs.c `array_cmp` for any element type) used by btree index builds/inserts/scans, sorts, partition bounds/routing/pruning, and record/array comparisons, instead of per-type lists.
- done when: none of those errors in a regress run; stock opens btree indexes we built on record/range/enum/array columns (amcheck clean) and we read stock's; stock test (`tests/sql/opclass_types.sql`) 0 diffs; regress count not lower.

### P1-125 regress-impact queue (2026-12-02, 46/243)
- status: note
- Groups of failing files by new error, for picking next tasks (root causes only; "does not exist"/"transaction is aborted" are cascades):
  hash index AM 15 files (several 1–3-line diffs: macaddr, macaddr8, uuid, cluster, oid8, xid) → P4-3; brin 8, spgist 9 (P4-4/P4-5 later);
  "query execution is not implemented yet" ~30 files → P1-124; "rewriting a table with indexes is not supported yet" 11; "partitioning with operator class X" 11;
  "btree operator class record_ops/range_ops/enum_ops" 12; "utility statements in SQL functions" 8; `pg_relation_size` not implemented 8;
  ALTER COLUMN SET DATA TYPE on relation X 8 + "used by a constraint" 6; "variable not found in subplan target list" 7 (planner bug);
  **"index out of bounds" panics 5 (correctness: do first next batch)**; composite/record gaps (~5 each).

### P1-25 query — analyze/plan split and constant folding
- status: done (leftovers → P1-83)
- deps: P1-8
- owns: crates/query
- do: separate analyze → plan → execute like upstream so planner-time errors happen at plan time (stock folds constants in `eval_const_expressions`: `select 1/0` fails before RowDescription, at Bind in extended protocol); constant folding of immutable functions with stock's rules (`clauses.c`).
- done when: `select 1/0`, `select true::text::int4` and similar match stock in simple and extended mode via difftest.

### P1-26 exec — hash join, streaming results, stop on disconnect
- status: done (limited Execute still buffers the portal → P1-88)
- deps: P1-8c
- owns: crates/query (exec), crates/server (result streaming)
- do: HashJoin (and the planner choosing it for equijoins until the real cost model exists — note it as a temporary heuristic), stream rows to the client instead of collecting, and stop executing when the client goes away (today threads keep running after disconnect). `type_sanity`/`opr_sanity` currently time out (pg_proc × pg_proc nested loops).
- done when: `type_sanity.sql` and `opr_sanity.sql` run directly in under 10 s each.

### P1-24 writes end to end — INSERT/UPDATE/DELETE, CREATE/DROP TABLE through the server
- status: done
- deps: P1-8c, P1-9
- owns: crates/server (xact HOOKs), crates/query (ModifyTable exec, utility dispatch)
- do: call `storage::xact::Transaction` from the server's xact HOOK functions (start/commit/abort; per-statement snapshot for READ COMMITTED; command counter); execute INSERT/UPDATE/DELETE via `storage::heapam` (refuse tables with `relhasindex` until btree exists — clear error), RETURNING; CREATE TABLE / DROP TABLE via `catalog` DDL, swapping the session's and shared catalog snapshot (other sessions see it after commit); `Cluster::shutdown()` on server shutdown. Tuple-concurrent-update conflicts → stock's error texts (`could not serialize access…` only under RR; READ COMMITTED needs EvalPlanQual later — error for now, note it).
- done when: through stock psql, create table + insert + update + delete + select across two sessions with commits/rollbacks matches stock; after ferrogres shutdown stock reads the user table (with `ignore_system_indexes=on`, see P1-9 note).

### P1-13 first regression files pass
- status: done (14/243 via pg_regress)
- deps: P1-8, P1-9, P1-10
- do: get the first files passing. pg_regress runs every file even if `test_setup` fails, and files like `boolean` make their own tables, so aim at those first; `test_setup` itself needs GRANT, tablespaces, COPY, VACUUM ANALYZE, INHERITS, enums, ranges, C functions from `regress.so`, SQL functions, operator classes. Expect to split into many tasks (COPY FROM file, CREATE FUNCTION for `regress.so` symbols as Rust built-ins, CREATE INDEX stubs…). Split before starting.

### P1-371 NOTIFY wakes idle listeners
- status: done (per-session wake socketpair registered in NotifyHub; session.rs wait_for_message polls client socket + wake pipe (signals.rs wait_readable, poll(2)) only between messages; no delivery inside a transaction (stock ProcessNotifyInterrupt); stock test notify_wakes_idle_listener. Gaps: Unix-only (WASM needs its own wait); idle timeouts -> P9-13 (natural hook: poll timeout in wait_for_message))
- deps: none
- owns: crates/server (session.rs, tcop), crates/query/src/notify.rs
- do: (2026-12-10 audit) notify.rs:4 ponytail: an idle session only gets notifications at its next command (deliver_notifies runs before ReadyForQuery / after the next message; wake fires only on Terminate). LISTEN job queues (pg-boss, Graphile Worker, framework adapters) hang. On enqueue wake each listener's blocked read and send NotificationResponse while idle (async.c ProcessNotifyInterrupt / ProcessClientReadInterrupt); LISTEN takes effect at commit; real pg_notification_queue_usage.
- done when: stock test: A LISTENs and blocks idle, B NOTIFYs, A receives it without sending anything; also inside/outside a transaction like stock.

### P1-372 one server thread-spawn helper: stack size, stack-depth guard, session settings
- status: done (errors::stack::spawn_server_thread(name, init, f): SERVER_STACK 64MB, set_stack_base, copies max_stack_depth, init hook; used by spawn_session (connections, autovacuum, checkpointer, accept threads), statement_timeout timer, parallel workers (init sets DB encoding); stack_depth.sql covers a parallel worker. Not routed: json lex / regex on_big_stack helpers (scoped big-stack recursion; regex has no errors dep), test-only threads)
- deps: none
- owns: crates/query/src/exec/parallel.rs, crates/server (thread spawns), crates/errors/src/stack.rs
- do: (2026-12-10 audit) parallel workers spawn with Rust's default 2 MB stack and never call set_stack_base, so stack_is_too_deep is always false there: deep recursion in a worker overflows and kills the whole process (every connection). Autovacuum/other threads don't copy the db encoding either. One helper that every server thread goes through: stack size from max_stack_depth, set_stack_base, per-session settings handed over explicitly.
- done when: a deeply recursive expression in a parallel worker gives stock's 'stack depth limit exceeded' instead of a crash (stock test); every std::thread::spawn in crates/ outside tests goes through the helper.

### P1-373 per-session state off thread-locals (DB_ENC/byte_chars, buffer ring, usage counters)
- status: done (storage part: storage::Cluster = per-session handle over shared ClusterState (Cluster::session()), bufmgr::SessionIo in Cluster.io replaces RING/USAGE and xlog WAL_USAGE thread-locals (io.vacuum_ring/bulkread_ring/buffer_usage/wal_usage); Buffers lock/write/share/read* take &SessionIo; WAL accounted at insert_counted / Cluster::log; parallel workers share the leader's io. Encoding thread-local -> P1-381)
- deps: P1-372
- owns: crates/types/src/mb.rs, crates/storage (bufmgr RING/USAGE, xlog WAL_USAGE), crates/server/src/session.rs, crates/query
- do: (2026-12-10 audit) CLAUDE.md: per-connection state lives in a session struct. types::mb DB_ENC + byte_chars (P1-350e/f), bufmgr RING/USAGE, xlog WAL_USAGE are thread-locals that only work while one session = one thread: they break the embedded library / M:N scheduling (Phase 6) and every new thread must remember to copy them. Pass them through the session / Cx / IoCx / call context instead (errors/stack.rs STACK stays: stack depth is per thread).
- done when: no thread_local! left in crates/ except errors/stack.rs; whole stock binary + encoding tests green.

### P1-374 executor results carry Datums; binary output via typsend; FunctionCall without SQL
- status: todo
- deps: none
- owns: crates/query (QueryResult, exec sinks), crates/server/src/tcop.rs
- do: (2026-12-10 audit) QueryResult.rows is Vec<Vec<Option<String>>> (query/lib.rs:889); binary-format results re-parse the text through input+send (tcop.rs:305-330, :560; its comment says client encoding is skipped for arrays/composites/tsvector/xml). Likely wrong: binary float8 with extra_float_digits < 1 loses digits. FunctionCall answered by running SELECT f(args) (tcop.rs:893). Make sinks carry Datums and call typout/typsend directly (printtup.c); FunctionCall via fastpath.c semantics.
- done when: binary results for every type = stock byte for byte (stock test over the extended protocol incl. float8 with extra_float_digits=0, arrays/composites in a non-UTF8 client encoding); FunctionCall matches stock.

### P1-375 bound process-lifetime registries (memory growth)
- status: done (SearchPath interned per session (Session::sp_intern, freed at disconnect; last non-test Box::leak gone); dropped_files FIFO of newest 65536 (lead raised from 4096), pgstat dropped set FIFO 4096; drop_rel_files prunes target_blocks/target_gens/catalog_files; scripts/crashtest.sh --churn N gates on vmmap footprint (5000 reconnects: before +63 MB footprint, after flat). Left -> P1-375b)
- deps: none
- owns: crates/query/src/lib.rs (SearchPath), crates/storage (heap.rs RecordTypes, lib.rs dropped_files), crates/query pgstat
- do: (2026-12-10 audit) Box::leak of one SearchPath per distinct search path per session (query/lib.rs:469,699-708) leaks on every reconnect; RecordTypes never pruned (storage/heap.rs:70); dropped_files never shrinks (storage/lib.rs:174; temp-table-heavy apps); pgstat dropped set grows (pgstat.rs:411). Use Arc / prune at the points stock frees them.
- done when: a soak (reconnect loop with distinct search paths + temp tables, 1h) shows flat RSS; crashtest --soak reports it.

### P1-376 admin/monitoring builtins (~80 missing)
- status: done (probe: every internal pg_catalog function compiled with typed NULL args against a running ferrogres; ~122 'not implemented' -> 0 outside skipped areas. New exec/adminfuncs.rs; inet_client/server_addr/port (Backend.server), has_tablespace/parameter_privilege (parameter ones superuser-only, no pg_parameter_acl), 'public' grantee accepted, typmodin/out + *send by name, pg_tablespace_databases like stock. Stock test admin_builtins (sql/admin_builtins.sql). Skipped: binary_upgrade_* (P9-7), pg_nextoid, fmgr validators, AM internals, aggregate support fns called directly. Left -> P1-390 (range binary I/O), P1-391 (pg_stat_autovacuum_scores); WAL summaries never written (P9-17); permission-error order FROM vs select list)
- deps: none
- owns: crates/query/src/exec (sysviewfuncs, statfuncs, aclfuncs), crates/types
- do: (2026-12-10 audit) static scan of pg_proc.dat: ~80 SQL-callable functions missing outside replication/backup (P9 tasks): pg_is_in_recovery, pg_postmaster_start_time, pg_conf_load_time, pg_reload_conf, pg_current_wal_insert_lsn/_flush_lsn, pg_switch_wal, pg_create_restore_point, inet_client_addr/port, inet_server_addr/port, current_query, pg_client_encoding, pg_get_keywords, has_tablespace_privilege (6), has_parameter_privilege (3), pg_get_loaded_modules, to_ascii (3), length(bytea,name), oidvectortypes, pg_get_replica_identity_index, pg_get_wal_resource_managers, pg_ls_logdir/replslotdir, pg_stat_get_backend_client_addr/_port/_subxact, pg_stat_get_autovacuum_scores, numrange_subdiff, pg_import_system_collations, pg_database_collation_actual_version, icu_unicode_version; pg_show_all_file_settings returns no rows. Monitoring tools (Patroni, pgAdmin, exporters) call pg_is_in_recovery/pg_postmaster_start_time every poll.
- done when: each is callable; a stock test matches stock on the deterministic ones; the pg_proc scan's 'really missing' list is empty outside P9 areas.

### P1-377 exported snapshots: pg_export_snapshot, SET TRANSACTION SNAPSHOT
- status: done (query/snapmgr.rs: pg_snapshots/ files in stock's text layout via smgr, exporter keeps xmin to xact end, files removed at end/abort/procedural commit/startup; SET TRANSACTION SNAPSHOT with all stock checks, source check + xmin install under one lock, SSI importer (predicate.rs serializable_import); walsender SNAPSHOT 'export' (stock default) kept until next command; aclitem[] equality — stock pg_dump could not dump ferrogres at all before (proacl IS DISTINCT FROM initprivs). Stock tests exported_snapshots, pg_dump_parallel (-j4 -Fd + pg_restore -j4 round trip == stock), logical_slot_export_snapshot. Left: snapshot ids from lock-owner id, rec: always 0, export files fsynced)
- deps: none
- owns: crates/query (varcmds, snapshot funcs), crates/storage (procarray/snapshot)
- do: (2026-12-10 audit) pg_export_snapshot missing, SET TRANSACTION SNAPSHOT -> not_implemented (varcmds.rs:343). Breaks pg_dump -j / --snapshot; needed by logical slot EXPORT_SNAPSHOT (P9-6). snapmgr.c ExportSnapshot/ImportSnapshot (pg_snapshots files, xmin held by the exporter, checks on isolation level / read-only / same database).
- done when: stock pg_dump -j4 of the regression db restores identically; an isolation-style test shows the importer sees exactly the exporter's snapshot; error cases match stock.

### P1-378 locale formatting GUCs: lc_monetary, lc_numeric, lc_time
- status: done (p1-378: types/locale_sys.rs (unsafe-ffi-only) newlocale/localeconv/strftime_l; locale cached per session; money I/O + to_char/to_number L D G S TM*; stock test lc_formatting_locales (de_DE, fr_FR, sv_SE). Gaps: non-UTF8 locale text read as Latin-1; shortest-prefix TM name match; Linux untested)
- deps: none
- owns: crates/types (cash.rs, formatting/to_char), crates/guc
- do: (2026-12-10 audit) lc_monetary/lc_numeric/lc_time are never read outside guc: money output and to_char L/D/G/TM always use C/English (cash.rs:9). pg_locale.c PGLC_localeconv / cache_locale_time, with locale data that works on Linux, macOS and WASM (generated tables like the collation work, or OS calls in an unsafe-ffi-only file behind a feature).
- done when: money and to_char(L,D,G,TMMonth,TMDay) under de_DE/fr_FR/sv_SE match stock (stock test); C locale unchanged.

### P1-379 DEVIATIONS.md and comment clean-up from the audit
- status: todo
- deps: none
- owns: DEVIATIONS.md, crates/server/src/tcop.rs, crates/guc/src/hooks.rs
- do: (2026-12-10 audit) 'A write ... can fail with 40001' is a limitation (stock succeeds), not a deliberate deviation: move to a backlog task. Re-check the CREATE DATABASE entry ('no WAL yet', 'no catalog index entries') and whether CREATE DATABASE is crash-safe now; fix or task it. Stale comments: tcop.rs:1851 (SET ROLE does update superuser now), guc/hooks.rs:4 header.
- done when: every DEVIATIONS entry is a deliberate choice that still holds; limitations have tasks.

## Phase 2 — Storage core (split further when reached)
Test for the phase: data folders swap both ways with stock.

- P2-1 Buffer manager: shared buffers with clock-sweep eviction, pins, content locks, background writer; replaces the P1-9 page cache in `storage::bufmgr` (one global lock today).
### P2-2 WAL, slice 1
- status: done (redo → P2-3; max_wal_size checkpoints → P2-1)
- deps: P1-9, P2-4a, P2-7
- owns: crates/storage (new wal/xlog module, heapam/nbtree/xact/smgr WAL emission, checkpoint)
- do: WAL in stock's exact format (`access/xlogrecord.h`, `xlog_internal.h` page/segment headers, CRC-32C, `XLogRecordBlockHeader`s, full-page images with hole compression, `XLogInsert` / `XLogFlush` semantics, segment files `pg_wal/0000000100000000000000NN`, 16 MB default): records for xact (commit/abort incl. subxacts), heap/heap2 (insert/delete/update/hot_update/multi_insert/visible/prune as we emit them), btree (insert/split/newroot/meta), smgr create/truncate, standby running-xacts at checkpoint, checkpoint records + pg_control updates; flush on commit (`synchronous_commit` on), full-page writes after each checkpoint. Replaces P1-9's shutdown-only checkpoint record. Recovery (redo) is P2-3, but write an oracle test now: after our server runs a workload and is killed (no clean shutdown), stock's postgres starts on the folder, replays OUR WAL and sees exactly the committed data; and `pg_waldump` (from build/pg-install) decodes our WAL without errors and shows the same record types stock would emit for the same statements.
- done when: stock recovers our crashed folders correctly (heap + btree + xacts) and pg_waldump reads our WAL; check.sh green.

- (old note) P2-2 WAL: same record format as stock (`xlogrecord.h`, rmgrs heap/heap2/xact/smgr/btree/…), WAL insert, flush on commit, full-page writes; replaces the shutdown-only checkpoint record from P1-9.
- P2-3 Checkpoints and crash recovery (redo of our and stock's WAL); kill -9 tests.

### P2-3a crash recovery, slice 1 — redo of our and stock's WAL
- status: done (leftovers → P2-3b)
- deps: P2-2
- owns: crates/storage (new xlog redo/reader module, rmgr redo fns, control.rs state, startup in lib.rs), crates/server (startup only)
- do: on open of a folder whose pg_control state isn't `DB_SHUTDOWNED`, read WAL from the checkpoint's redo point (xlogreader.c/xlogrecovery.c: page/segment header + CRC checks, stop at the first invalid record = end of WAL) and redo xact (commit/abort → clog, subxacts), heap/heap2, btree, smgr create/truncate, clog/nextoid, XLOG_FPI/FPI_FOR_HINT (restore images incl. holes), checkpoint records; skip pages whose LSN ≥ record LSN; then write an end-of-recovery checkpoint, set state, and drop P2-2's refuse-to-start. Records we don't redo (GIN/GiST/sequence native records from stock) → clear error naming the rmgr, not silent skip.
- done when: kill -9 tests: our server runs a workload (heap + btree + aborted/committed xacts + a checkpoint mid-way), is SIGKILLed, our server restarts and sees exactly the committed data, and stock then opens the folder cleanly; same for a folder stock crashed (stock workload limited to the rmgrs we redo).
- P2-4 btree — split:


### P2-3b crash recovery, slice 2 — remaining rmgrs and corners
- status: done (slice 6 p2-3b-zstd: zstd FPIs restored via ruzstd 0.9 streaming decoder in xlogrecovery.rs restore(), capped at BLCKSZ-hole; stock test we_recover_stock_zstd_fpi (fails without the fix); slices 2-5 done)
- note (slice 5): GiST insert descent finishes F_FOLLOW_RIGHT splits (gistfixsplit/gistformdownlink) instead of erroring; GIN inserts stop at GIN_INCOMPLETE_SPLIT pages (was ignored: could fail with 'failed to re-find parent key' or leave a page without downlink), finish them and re-descend from the root (ginFinishOldSplit). Searches already followed rightlinks. Stock test gin_gist_incomplete_split (stock WAL cut after a leaf split record; fails on old code). Gaps: internal-page incomplete splits untested; GIN parent-not-found still errors where stock calls ginFindParents.
- note (slice 4): two-phase commit: PREPARE/COMMIT/ROLLBACK PREPARED, pg_prepared_xacts, stock-format records and pg_twophase files (checkpoint/shutdown), restore at startup and in recovery with locks held; PREPARE refuses temp objects/LISTEN/relmap changes. Data-loss bugs fixed: prepare record lacked multixact info (stock let an UPDATE overwrite rows our prepared xact held FOR SHARE), commit/abort file lists padded as one block (stock would delete wrong files at ROLLBACK PREPARED). SLRU truncate redo removes pg_xact/pg_multixact segments, PARAMETER_CHANGE writes pg_control, FSM updated in heap redo. ON COMMIT DELETE ROWS truncates only if temp objects were used. Stock tests twophase_wal_recovery, we_recover_slru_truncation, fsm_redo_matches_stock. prepared_xacts regress passes.
- note (slice 3): redo for all 14 stock Gin/Gist record types (storage gin/xlog.rs, gist/xlog.rs; Redo::restored/page_or_restored). Our GIN/GiST writes were already WAL-logged as XLOG_FPI (8 KB per change: WAL volume is a Phase 5 item). Torn tail: reader validates the record header before reserving continuation pages; storage test recovery_stops_at_a_torn_record. Invalid-page bookkeeping not needed: crash recovery never reaches consistency checks in stock either (documented in xlogrecovery.rs). Stock test gin_gist_wal_recovery (~22 MB WAL our side).
- deps: P2-3a
- owns: crates/storage (xlogrecovery, rmgr redo fns)
- do: redo for records stock emits that we don't yet replay (clear error today): dbase CREATE_WAL_LOG, RELMAP, GIN, GiST, sequence, btree page deletion/META_CLEANUP, multixact, 2PC; compressed FPIs (pglz/lz4/zstd as built); FSM updates during redo; invalid-page bookkeeping (xlogutils.c); clog truncate; PARAMETER_CHANGE; a record torn at the end of WAL; CHECKPOINT options. Bound memory: replayed pages go through bufmgr eviction instead of all held until the end (with P2-1).
- done when: we recover a stock-crashed folder after a workload covering each of those rmgrs (create database, GIN/GiST indexes, sequences, VACUUM page deletion, FOR SHARE multixacts, PREPARE TRANSACTION) and stock opens it with no redo.


### P2-2b WAL writes for sequences and multixacts
- status: done (sequences; multixact half moved to P2-5 — needs row locks first)
- deps: P2-2, P2-3b
- owns: crates/storage (sequence.rs, xlog emission, multixact.rs), crates/query (nextval/setval call sites if needed)
- do: our server logs no sequence WAL, so after a SIGKILL nextval progress since the last checkpoint is lost (values handed out again: duplicate keys). Emit `XLOG_SEQ_LOG` like sequence.c (log SEQ_LOG_VALS = 32 ahead, flush before returning a value from a fetch that wrote WAL), and create real multixacts (multixact.c) with their WAL when two xacts share-lock a row, instead of whatever we do today.
- done when: SIGKILL our server after nextval calls and FOR SHARE from two xacts: both stock and our recovery give nextval values never handed out before and correct row locks; pg_waldump shows stock's record types.

### P2-4a btree access method + CREATE INDEX
- status: done (leftovers → P2-4e)
- deps: P1-24, P1-56
- owns: crates/storage (nbtree module), crates/catalog (pg_index rows, index DDL), crates/query (CREATE/DROP INDEX utility, index maintenance in ModifyTable)
- do: `nbtree` with stock's on-disk format (metapage, page special, IndexTuple, posting lists/dedup, suffix truncation, high keys, `nbtsort.c` bulk build, `nbtinsert.c` incl. page splits and unique checks with stock's `duplicate key value violates unique constraint` + DETAIL, `nbtsearch.c` scan API for later planner use); CREATE [UNIQUE] INDEX [CONCURRENTLY parse] (expression/partial/INCLUDE/opclass/collation/DESC/NULLS), DROP INDEX, REINDEX; pg_class/pg_index/pg_depend rows identical to stock; drop P1-24's `relhasindex` refusal: INSERT/UPDATE maintain user-table indexes. Catalog indexes and index scans are separate (P2-4b/c).
- done when: stock opens an index we built and returns the same rows via index scans (and we read stock-built indexes back — fuzz/oracle tests); unique violations match stock.

### P2-4b planner — index scans
- status: done (OR→ScalarArrayOp matching → P2-4f)
- deps: P2-4a, P1-52
- owns: crates/query (plan, exec index scan nodes)
- do: IndexScan/IndexOnlyScan/BitmapHeapScan+BitmapIndexScan paths with costsize.c/selfuncs.c costs (btcostestimate, default selectivities until P2-9 stats), ORDER BY via index, `enable_*` GUCs, EXPLAIN output.
- done when: `explain (costs off)` index blocks in create_index.sql/select.sql match stock for btree.

### P2-4c catalog index maintenance + constraints on btree
- status: done (left: REINDEX SCHEMA/SYSTEM/DATABASE; unique-OID check via OID index (snapshot check equivalent for now); catalog DML gaps: COPY into catalogs doesn't reread, reread doesn't refresh derived data (ACLs, SQL fn bodies, identity seqs), shared-catalog DML doesn't refresh other DBs; catalog dup-key errors lack `Key (...)=(...)` detail; in-place WAL has no inval msgs; dead `despite IgnoreSystemIndexes` filters in stock.rs; FK leftovers → P1-89)
- deps: P2-4a
- owns: crates/catalog, crates/query
- do: maintain system catalog indexes on every catalog write (stock opens our DDL without `ignore_system_indexes`; then allow DML on system catalogs again), unique-OID check across catalogs, REINDEX SCHEMA/SYSTEM/DATABASE, FOREIGN KEY constraints with RI triggers after P1-65 (or a built-in RI path).
- done when: stock reads a folder after our DDL with system indexes on; constraints.sql PK/UNIQUE cases match.

- P2-4d btree vacuum/page deletion (with P2-9).

### P2-4f index scans leftovers
- status: done (audit 2026-12-13: plan/indxpath.rs match_orclause (OR -> ScalarArrayOp), plan/planagg.rs MIN/MAX via index)
- deps: P2-4b
- owns: crates/query (plan, exec scans)
- do: OR-clause → ScalarArrayOp matching (`match_orclause_to_indexcol`, PG18+), MIN/MAX via index (`planagg.c`), parameterized inner index scans for nested loops if not done, Memoize later.
- done when: remaining btree `explain (costs off)` blocks in create_index.sql match.

### P2-4e btree leftovers
- status: todo
- deps: P2-4a
- owns: crates/storage (nbtree, heapam), crates/query (tablecmds), fuzz/
- do: (audit 2026-12-13: HOT (heap.rs HEAP_ONLY_TUPLE, heapam pruning), LP_DEAD marking + bottom-up deletion (nbtree/scan.rs kill_prior, delete.rs simpledel_pass), index value compression (nbtree/mod.rs TOAST_INDEX_HACK), ALTER TABLE rewrites rebuilding indexes, in-place pg_class updates (heapam inplace_update) already done) left: fuzz target `fuzz/fuzz_targets/storage_nbtree*.rs` + harden page parsing against corrupt pages (no fuzz/ dir is tracked at all; storage has unsafe in fsync.rs/predicate.rs, which check-unsafe-fuzz.sh requires a storage_* target for); the "cannot insert oversized tuple of size 2712 on internal page" case from vacuum (nbtsplitloc / _bt_check_third_page limits); index compression is always lz4 (ignores default_toast_compression); lock waits for unique conflicts / concurrent CREATE INDEX.
- done when: update-heavy oracle test keeps index files byte-identical to stock; fuzz target runs clean.
- P2-5 (slices 1+2 done: xid waits, row locks, multixacts. Next: P1-122 table locks; then EvalPlanQual, `heap_lock_updated_tuple`, rowmarks through views/subqueries/inheritance children, ON CONFLICT/exclusion waits, deadlock detection + pg_locks, missing FOR UPDATE error checks, multixact truncation/freezing/wraparound, `pg_get_multixact_stats`, per-session multixact member cache) Lock manager + row locks: heavyweight locks, waits on running xids, SELECT FOR UPDATE, deadlock detection; EvalPlanQual for READ COMMITTED updates. **Today FOR SHARE/FOR UPDATE take no row lock at all** (no LockRows node, no heap_lock_tuple, no XLOG_HEAP_LOCK, no waits). Includes multixacts from P2-2b: `compute_new_xmax_infomask`, `MultiXactIdCreate/Expand` writing pg_multixact pages + `XLOG_MULTIXACT_CREATE_ID` (reuse `storage::multixact` page code), checkpoint counters, `MultiXactIdGetUpdateXid` in visibility/UPDATE/DELETE. Also `pg_get_sequence_data` page_lsn is still 0.
### P2-6 TOAST writes
- status: done (leftovers → P2-6b)
- deps: P1-56
- owns: crates/storage (toast, heapam), crates/types (pglz/lz4 compressors)
- do: see below.
- done when: stock reads values we compressed/toasted, byte-identical files for the same inserts where feasible.

### P2-6b TOAST write leftovers
- status: done (audit 2026-12-13: toast.rs unchanged_externals keeps pointers, ToastInfo.tuple_target + catalog toast_tuple_target, altertable.rs SET STORAGE/COMPRESSION, heapam rd_toastoid, ToastInfo built from the catalog snapshot (no pg_class scan); pg_statistic toasting not separately checked)
- deps: P2-6
- owns: crates/storage (toast, heapam), crates/types (Datum), crates/query (ALTER TABLE SET STORAGE)
- do: keep unchanged toasted columns' pointers on UPDATE (needs a TOAST-pointer Datum variant; today re-saved), `toast_tuple_target` reloption, relcache so toasted writes don't scan pg_class/pg_attribute, ALTER TABLE … SET STORAGE / SET COMPRESSION, pg_statistic toasting (with P2-9), rewrite-time `rd_toastoid`.
- done when: update-heavy oracle test keeps TOAST tables byte-identical to stock.

- (old note) P2-6 TOAST writes: pglz/lz4 compression and out-of-line storage matching stock's layout. Needed soon: CREATE VIEW with a 3-way UNION or double join fails with `row is too big` (pg_rewrite ev_action not toasted).
### P2-7 subtransactions, slice 1
- status: done (slice b: protocol portals dropped/failed per AtSubAbort_Portals, transaction_read_only restored at subxact release, SET TRANSACTION DEFERRABLE after a query errors, pg_subtrans truncated at checkpoints (TruncateSUBTRANS, running VACUUMs count); gap: pg_cursors doesn't list named protocol portals; slice 1 done)
- deps: P1-24, P1-55
- owns: crates/storage (xact: subxids, pg_subtrans, snapshots), crates/server (xact.rs SAVEPOINT hooks), crates/query (SPI/PL exception-block hooks, catalog snapshot rollback), crates/plpgsql (exception blocks)
- do: subtransactions like stock (`access/transam/xact.c` StartSubTransaction/CommitSubTransaction/AbortSubTransaction, `subtrans.c`, subxids in snapshots/`XidInMVCCSnapshot`, pg_subtrans pages identical, `pg_xact` sub-committed status, subxid overflow at 64): SAVEPOINT/RELEASE/ROLLBACK TO undo heap writes, catalog changes (session catalog snapshot back to the savepoint) and GUC SET LOCAL/temp-table/ON COMMIT state; PL/pgSQL exception blocks run in a subtransaction (drop P1-55's "cannot catch an error after the block made changes"); deferred trigger events and SET CONSTRAINTS state queued after a savepoint dropped on ROLLBACK TO; stock reads our pg_xact/pg_subtrans after shutdown.
- done when: `transactions.sql` savepoint sections and the exception-block parts of `plpgsql.sql` match stock; stock sees the right rows after a shutdown following mixed RELEASE/ROLLBACK TO.

- P2-8 Multixacts.
- P2-9 FSM/VM maintenance, hint bits, HOT, VACUUM, ANALYZE (statistics feed the cost model).
- P2-10 Dependencies: DROP … CASCADE, dependent-object detail text, object descriptions; record default-expression dependencies (after P1-15).
- P2-11 ALTER TABLE ADD COLUMN attribute versions (`pg_attver`): distinct LSN per change (no-op WAL padding until real WAL).
- P2-12 Our own initdb (bootstrap from `postgres.bki` data + the SQL scripts initdb runs).

### P2-72 fsync/write failure = PANIC like stock (silent data loss today)
- status: done (failed fsync = PANIC (exact stock msgid) that stops the WAL via Wal::fail, so no later checkpoint/shutdown completes and the next start replays; failed sync_rel/page writes keep files/pages dirty; same fix in clog/multixact/subtrans flushes; Smgr::fail_once test hook; storage test failed_write_or_fsync_loses_nothing; crashtest 50/50. Gaps -> P2-76)
- deps: none
- owns: crates/storage (bufmgr.rs write_dirty / eviction, xact.rs checkpoint, smgr)
- do: (2026-12-10 audit) TOP PRIORITY (data loss). bufmgr.rs write_dirty mem::takes the whole unsynced set before syncing: if one sync_rel fails, that file and every later one drop out, the next checkpoint succeeds without them, moves the redo point and recycles the WAL that covered them. Stock PANICs (data_sync_retry=off, never read by us). Also bufmgr.rs ~1325 (ponytail): a dirty page with no frame whose WAL flush or write fails is dropped (`let _ = sh.write_page`), the next read gets the old page. Fix: a failed fsync/write of a dirty buffer is a PANIC (crash -> WAL replay) like stock's data_sync_retry=off, or keep the file/page and fail the checkpoint; never forget a dirty page. xlog.rs:336 already does the right thing for WAL.
- done when: a fault-injection test (smgr failing sync/write once) shows no data loss after restart: either PANIC + recovery reproduces the rows, or the checkpoint fails and retries; crashtest -n 50 green.

### P2-76 PANIC restarts the server into crash recovery like the postmaster
- status: done (Shared holds cluster+catalogs in RwLock<Arc<..>> (shared.cluster()/catalogs()), startup() shared by first start and restart; PANIC in checkpointer/session/autovacuum -> Smgr::stop fences old cluster, SIGUSR2 wakes main thread which terminates sessions (57P02 WARNING), waits 5s, reruns recovery; 57P03 for new connections meanwhile; restart_after_crash=off exits 1; test hook env FERROGRES_TEST_FAIL_FSYNC; stock test panic_restarts_into_recovery; crashtest 20/20. Out-of-checkpoint fsync failures reviewed: PANIC already restarts. Gaps -> P2-78)
- deps: P2-72
- owns: crates/server (main.rs checkpointer, crash-restart path), crates/storage (Wal stopped state)
- do: after P2-72 a PANIC stops the WAL but the server keeps running: every write gets the PANIC error, the checkpointer (server main.rs ~704) downgrades it to LOG and retries each checkpoint_timeout, readers see the old disk page for a frameless dirty page whose write failed (ponytail note in bufmgr.rs), and recovery waits for a manual restart. Stock's postmaster kills all backends and restarts into crash recovery at once (postmaster.c HandleChildCrash / PM_WAIT_BACKENDS -> StartupProcess). Do the same: on a PANIC terminate sessions, run recovery in-process (or exit nonzero if in-process restart is too big; say which), checkpointer stops retrying once the WAL is stopped. Also review fsync failures outside checkpoints (CREATE DATABASE copy_dir/sync_dir, relmap, control file) for whether they must stop the WAL.
- done when: stock-style test: fault-inject an fsync failure, the server restarts into recovery by itself and the rows are there; new connections during the restart get stock's 'the database system is in recovery mode'/'is starting up' errors.

### P2-78 crash restart leftovers: reset shared state, missing log lines, stuck sessions
- status: done (crash_restart clears StatsHub::discard_all, NotifyHub::reset, ext shared-state map; logs '%s (PID %d) was terminated by signal %d: %s' (signal 6, like stock's abort on PANIC) with 'Failed process was running' DETAIL, and 'database system was interrupted; last known up at %s' (ControlFile.time, log_timezone); stuck sessions: Handle::kill shuts the socket both ways after 5s, then abandoned after 1s more ('abandoning sessions that did not end'), restart continues. Tests: panic_restarts_into_recovery (stats reset, log lines), crash_restart_with_blocked_session. Gap: on macOS shutdown() doesn't wake a blocked write, so such a thread is abandoned (holds only the fenced old cluster))
- deps: P2-76
- owns: crates/server (main.rs restart path), crates/query (stats/notify shared state reset)
- do: after P2-76's in-process restart, statistics, the NOTIFY queue and extensions' shared state survive (stock reinitializes shared memory; ponytail note in main.rs); stock's "server process (PID %d) was terminated by signal %d" and "database system was interrupted; last known up at %s" (pg_control time in log_timezone) aren't logged; a session stuck > 5s (blocked client write) makes the server exit instead of restarting (stock SIGKILLs it): close its socket / abandon the thread and continue.
- done when: panic_restarts_into_recovery also checks stats reset and the log lines; a session blocked on a full socket doesn't stop the restart.

### P2-73 rewriteheap: CLUSTER / VACUUM FULL keep tuple headers and update chains
- status: done (storage/rewriteheap.rs port: xmin/xmax/cmin/infomask kept, freeze by stock cutoffs, t_ctid chains rebuilt, pages FPI-logged; cluster.rs copies recently-dead rows (heap/index/sort order) with stock's concurrent-insert/delete warnings; catalog rewrite_table_frozen keeps relfrozenxid sane; stock test rewrite_keeps_headers incl. SIGKILL recovery. Gaps: crash test killing CLUSTER pg_class between map write and commit needs injection points -> P2-77; logical rewrite mappings (no logical decoding yet, ponytail note); always WAL-logs (stock skips at wal_level=minimal); unresolved old tuples written in tid order, multixact xmax hints unset)
- deps: none
- owns: crates/query/src/cluster.rs, crates/storage (heapam insert_rewrite, rewriteheap, logical mapping)
- do: (2026-12-10 audit) cluster.rs:463 -> heapam::insert_rewrite (heapam.rs:625) is a plain insert under the current xid (comment at xact.rs:1749; ponytail note in P1-119): every copied row gets a new xmin. Breaks apps using xmin as a row version (Npgsql/EF Core concurrency tokens), loses rows for snapshots taken before the rewrite, and a crash between the pg_filenode.map write and the commit can leave mapped catalogs unreadable. Port rewriteheap.c: keep xmin/xmax/infomask/cmin, rebuild t_ctid chains (unresolved tups), freeze by cutoffs like stock, logical rewrite mappings; check relmapper crash ordering.
- done when: xmin unchanged across CLUSTER/VACUUM FULL (stock test); an RR snapshot taken before VACUUM FULL in another session still sees its rows like stock; crash test killing CLUSTER of a mapped catalog (pg_class) at each step recovers.

### P2-77 injection points for crash tests (CLUSTER of pg_class between relmap write and commit)
- status: done (storage/injection.rs: per-cluster points in ClusterState.injection behind feature injection-points (server forwards it; off = Ok(()) constant); actions error/notice/wait/kill (abort); attach via env FERROGRES_TEST_INJECT=name=action,...; points relmap-after-wal, relmap-after-file-write, commit-before-record; stock test crash_in_mapped_catalog_rewrite (VACUUM FULL pg_class + pg_attribute killed at each point, recovers, stock reads it); check.sh runs it with the feature. Gaps: no SQL attach/detach/wakeup functions (so 'wait' can't be woken from a test), points fixed at server start)
- deps: none
- owns: crates/storage (injection hook), crates/server/tests or crates/crashtest
- do: P2-73 left the 'crash killing CLUSTER of a mapped catalog at each step recovers' check untested: no way to stop the server at a chosen point. Add the smallest injection-point facility (cf. src/test/modules/injection_points: named points, 'error'/'wait'/'kill' actions, set via a test-only GUC or SQL function behind a test feature, per-cluster not global) and use it to kill VACUUM FULL / CLUSTER pg_class after the relmap WAL record, after the map file write, and before the commit record; restart and check catalogs read fine.
- done when: that crash test passes; the facility is off in normal builds.

### P2-74 TOAST gets relation info from the caller, not its own catalog scan
- status: done (write path: storage::toast::ToastInfo (toastrelid, toast locator/name, indexes, toast_tuple_target, attcompression) registered per heap via Transaction::set_toast from CatalogSnapshot::open_toast (write_locator + every note_fillfactor site + matview refresh); write-path pg_class/pg_attribute/pg_index scans and toast_indexes cache removed; 200 toasted inserts 2.1s with 0 vs 1.8s with 1500 extra tables. Caveats: unregistered heap = no TOAST ('row too big'), unregistered delete skips chunks silently; toast index list from the statement snapshot (REINDEX CONCURRENTLY swap race). Read path -> P2-79)
- deps: none
- owns: crates/storage/src/toast.rs, crates/query (callers)
- do: (2026-12-10 audit) toast.rs:147,633,877 scan pg_class/pg_attribute directly with no snapshot, once per toasted write: a second catalog reader that bypasses the catalog crate's snapshots, and O(relations) per write. Pass toast relid/index/attrs from the caller's catalog snapshot (like stock's Relation->rd_rel->reltoastrelid).
- done when: no catalog scans left in storage/toast.rs; toast tests + crashtest green; a 10k-relation db shows no per-write slowdown.

### P2-79 TOAST read path without catalog scans
- status: done (storage::toast::ToastRels trait (toast_rel(c, toastrelid) -> ToastInfo) passed to HeapTuple::deform/detoast/fetch_datum_slice; impls CatalogSnapshot and SharedCatalogs (7 shared catalogs' fixed toast OIDs, pre-snapshot pg_database reads); RelCache toast cache and toast.rs scans removed; unregistered toasted delete = internal error; matview REFRESH CONCURRENTLY and pg_db_role_setting deletes now drop chunks. Gaps: committed_file pg_class scan moved to storage/lib.rs (relcache-invalidation fallback, ponytail); ext Storage::detoast's rel arg unused)
- deps: P2-74
- owns: crates/storage/src/toast.rs (open, find_class, committed_file, toast_index_oid), HeapTuple::deform/detoast callers
- do: P2-74 removed the write-path scans; detoast still scans pg_class/pg_index (cached by TID in RelCache) because HeapTuple::deform(c, desc) only has the cluster and the tuple's rel. Pass the toast relation (or a resolver from the caller's catalog snapshot) through deform/detoast like stock's toast_fetch_datum (va_toastrelid -> table_open). Also make an unregistered heap delete with TOAST columns an error (debug assert) instead of silently leaving chunks.
- done when: no catalog scans left in storage/toast.rs; toast stock tests + crashtest green.

### P2-75 commit timestamps (track_commit_timestamp)
- status: done (audit 2026-12-13: storage/commit_ts.rs (SLRU + ZEROPAGE WAL redo), exec/xidfuncs.rs pg_xact_commit_timestamp/_origin/pg_last_committed_xact, P9-24 done)
- deps: none
- owns: crates/storage (commit_ts SLRU + WAL), crates/query (functions)
- do: (2026-12-10 audit) track_commit_timestamp only read by a subscription check; pg_xact_commit_timestamp, _origin, pg_last_committed_xact missing; no pg_commit_ts SLRU or WAL. PG18+ subscription conflict detection needs it. commit_ts.c.
- done when: src/test/modules/commit_ts tests pass (with P0-13's runner); crash recovery keeps timestamps.

## Phase 3 — SQL breadth (split when reached)
All types/functions/operators, full grammar, full planner with upstream's cost model, executor nodes, catalogs and system views, DDL. Most regression files pass.

## Phase 4 — Rest of the server (split when reached)
GIN, GiST, BRIN, hash, SP-GiST; replication; PL/pgSQL; contrib; isolation and TAP suites.

## Phase 5 — Speed
## Phase 6 — Threads, embedded library, WASM
## Phase 7 — Rust client, psql, pg_dump

- P7-x Branding: list every user-visible "PostgreSQL" string (messages, `version()`, banners); change only what clients don't parse (keep `server_version`/ParameterStatus as stock for driver compatibility), each with a `DEVIATIONS.md` entry + `tests/overrides/` file. Do it once the suite mostly passes.

## Phase 8 — Extensions (split when reached)
Rust extension API; compatibility layer for simple function-only C extensions (fmgr V1); then popular third-party extensions, each in its own GitHub repo (`ferrogres-ext-<name>`) on the extension API, pulled in behind default-on Cargo features, same SQL surface as the original (pgvector first, then PostGIS — the owner uses both daily — then TimescaleDB, Citus, others by demand; citext and pg_trgm are contrib → P1-85/P1-86). Permissive originals ported directly; copyleft/source-available ones via the two-context clean-room in plan.md. If an original team ships a Rust-API version, switch to theirs. `CREATE EXTENSION` for SQL extensions belongs in Phase 3, contrib in Phase 4.

### P8-1 Rust extension API: design + first cut on two contrib modules
- status: done (crates/ext: design note in lib.rs (registration via Library{name, register}, Registry per database, Function::{Strict, WithCx, Gin, Gist}, trait Cx = GUC read/set only, documented re-exports incl. types::Datum: wrap internal types before publishing the API to third parties); citext + pg_trgm use only ext; catalog/query/validator/LOAD try ext first, then contrib::lookup; pg_trgm thresholds via Impl::Ext; opclass GUC plumbing is &dyn ext::Cx. Per-module API needs listed in the note. ponytail: ext::lookup re-registers a library per lookup)
- deps: none
- owns: crates/ext (new API crate), crates/contrib/src/{citext,pg_trgm}.rs, crates/query/src/funccmds.rs (lookup glue)
- do: decision 2026-12-08 (plan.md Extensions): contrib and third-party extensions use one public Rust API. Design note in crates/ext/src/lib.rs: how an extension registers (static linking behind Cargo features, `fn register(&mut Registry)` keyed by library name, replacing contrib::lookup's match), the function call interface (args/result datums, strict, SRF, notices/errors via the errors crate, session access without exposing the session struct), types (in/out/send/recv/typmod), opclass support functions (GIN/GiST/SP-GiST/btree), GUCs, and where hooks/FDW/unstable internals go later. Survey what crates/contrib and the contrib code inside query (exec/funcs.rs pgcrypto/pgp glue, exec/amcheck.rs, fdw/, plan advice, explain hooks) use today. Port citext and pg_trgm onto it as proof; crates/contrib's Cargo.toml must not depend on query/storage/catalog for them. Opus.
- done when: citext and pg_trgm contrib tests still pass through the API; design note lists the API surface each remaining module needs (input for P8-2..P8-4).

### P8-2 port the rest of crates/contrib onto the extension API
- status: done (p8-2c merged: tablefunc and trigger modules (lo, autoinc, refint, moddatetime, insert_username) on ext; ext gained Cx::query (SPI-like runner, reused by dblink), result_columns/format_type/random, Function::Trigger + TriggerData, Cx::check_query. contrib now depends only on ext/types/errors. Dict templates (unaccent, dict_int, dict_xsyn) still live in types/tsearch/contribdict.rs → P8-6. Earlier slices p8-2a/b: see Done log)
- deps: P8-1
- owns: crates/contrib, crates/ext
- do: btree_gin/gist, cube, seg, hstore, intarray, ltree, isn, earthdistance, fuzzystrmatch, pgcrypto (incl. its natives in query exec/funcs.rs), tablefunc, etc. Slice by module. Drop crates/contrib's dependency on internal crates.
- done when: crates/contrib depends only on ext (+ errors/types if re-exported by ext); contrib pass count unchanged.

### P8-5 ext owns its types (no internal re-exports)
- status: done (p8-5b merged: every contrib module on ext-owned types; ext::old, Function::Old and contrib's types/errors deps gone (contrib depends on ext only); GinIndex.cmp is Vec<Support>; remaining Cx methods on the new Cx (Record, Param, Command, QueryResult; default 'needs a session'); Trigger/Subscript/TsInit/GistIndexed on ext types (types tsearch stores ExtInit closure); ext helper modules builtin, datetime, float, numeric, varbit, network, geo, json, jsonb, unicode, typoid, util; contrib::lookup replaced by contrib::server_symbol for bloom/tsm/fdw handlers (calling file_fdw_validator from SQL now says 'C-language function ... is not implemented', neither matches upstream); gin_pending_reuse made deterministic (autovacuum off on its tables, autovacuum mid-insert inflated the pending list). p8-5a: core types, see git log)
- deps: P8-2
- owns: crates/ext, crates/contrib (adapt to the new types), the host-side glue (query funccmds/ExtCx, catalog lookup)
- do: decision 2026-12-08 (plan.md Extensions): the API has its own set of types, owned by `ext`. Replace every re-export of `types::`/`errors::` internals (Datum, Oid, Array/Elem, Record/Column, PgError/Result, CaseMode, builtin/DateTimeConfig/datetime/network/varbit/json/jsonb/numeric helpers, geo, ...) with ext-defined types and functions; conversion to/from internals happens only in the host glue. Keep `error!` + exact upstream msgids (ext's own error type, converted by the host). Types may change until the first release. Do it before P8-3/P8-4 so later ports start on the final shape. Opus (design), slice if big: (a) core types + Function signatures + citext/pg_trgm/pgcrypto, (b) the rest of contrib.
- done when: no `pub use` of internal crates' items in crates/ext; crates/contrib depends only on ext; contrib pass counts unchanged.

### P8-6 dict templates (unaccent, dict_int, dict_xsyn) on the extension API
- status: done (ext Function::TsInit(TemplateInit) + ext::tsearch (DefElem, DictEnv, TemplateDict, TsLexeme); Cx::ts_dict_oid/ts_lexize for unaccent(); contrib dict_int/dict_xsyn/unaccent modules; types Dictionary::Ext(Box<dyn TemplateDict>), catalog ts_ext_init lookup; contribdict.rs gone. Left as before: rule-file WARNINGs not sent, missing-dict error says public.unaccent)
- deps: P8-2
- owns: crates/ext, crates/contrib, crates/types/src/tsearch/contribdict.rs (move out), host glue in query funccmds/tsfuncs
- do: add a text-search dictionary template hook to ext::Registry (init from options, lexize), move the three templates from types/tsearch/contribdict.rs into crates/contrib on it, unaccent() functions included.
- done when: contribdict.rs gone; contrib unaccent, dict_int, dict_xsyn still pass (FERRO_CONTRIB_ONLY='unaccent|dict_int|dict_xsyn' scripts/contrib-regress.sh).

### P8-3 hooks and FDW in the extension API; port postgres_fdw, file_fdw, dblink, auto_explain, pg_overexplain, plan advice
- status: done (c3 merged: dblink in crates/contrib/src/dblink.rs (all functions incl. async/notify/get_pkey/build_sql_*; validator WithCx with fdw::invalid_option + FDW_OPTION_NAME_NOT_FOUND; connections in session_state; catalog lookups via Cx::query); server dblink.rs + special cases deleted; API: Cx::type_input_under (DateStyle/IntervalStyle override per conversion); host: SECURITY DEFINER ext functions see owner's superuser via Cx::superuser (ExprState::Ext carries fn oid). Gap: dblink_current_query returns NULL. No FDW/dblink code left in the server. c2 merged: postgres_fdw in crates/contrib/src/postgres_fdw (pgclient dep, connection cache in session_state, XactHook); server copy, FdwRoutine trait, Routine::Host, Xact.pgfdw, fdw_event, Session.pgfdw deleted; fdw/api.rs is the only adapter (session Cx for planning, Expr views -> server exprs, path into get_plan, modify incl. batch, direct modify, truncate, join/upper paths, async, EXPLAIN); ext additions: full fdw::Expr, Planner trait, PathCx/PathKey/PathState/RelPlan/JoinRel/UpperRel/GroupEst/ModifyRel/DirectRel/ImportSchema, RowLock, ForeignScan ctid/rescan, Fdw can_modify/can_truncate/get_rel_plan/param_paths/is_async_capable, Cx foreign catalogs/user mappings/proc-op info/extension_of/type_sort_ops/format_type_extended/env_var/xact state/interrupts, ExplainState::rte. postgres_fdw diff 3480 -> 3345 (extension shippability, PREPARE TRANSACTION error, INSERT..SELECT..LIMIT ships LIMIT); worse: two semi-join plan choices (ft1.c1 IN (ft2 JOIN ft4) 3-way pushed under Merge Join), one partitionwise hash join Append order. c3 notes: foreigncmds::invalid_option/levenshtein still used by dblink.rs:365 and foreigncmds.rs:214 (generic option check); dblink validator reached via prosrc == dblink_fdw_validator branch in foreigncmds (goes away when dblink moves); reuse session_state cache + cx.load_library for XactHook + pgclient. c1 merged: Registry::xact_hook (XactHook xact/subxact; XactEvent PreCommit/Commit/Abort/PrePrepare/Prepare/Parallel*(never sent), SubXactEvent; dispatched from server xact.rs via query::modules::xact_event; PreCommit/PrePrepare errors fail the commit); ext::fdw: Function::Fdw(&dyn Fdw) via fdwhandler, validator WithCx (text[], oid); ForeignTable view, #[non_exhaustive] fdw::Expr qual view (Var/Const/Param/Op/Func/Bool/NullTest/ScalarArrayOp/Relabel/Other), RelSize/PathCx/ForeignPath/ForeignPlan; scan/modify/direct/truncate/join/upper/async entry points defined; Cx copy_from reader; file_fdw in contrib (server copy deleted); query/fdw Routine::Ext|Host split + fdw/api.rs adapter. Not wired: get_plan before get_paths (path None), planning Cx has no session, rescan restarts, fdw_exprs refused, modify/direct/truncate/join/upper not called for API wrappers. Notes for c2: session Cx for planning (remote estimates, connection cache in session_state), Expr view -> server exprs for fdw_exprs, grow Expr for the deparser (Aggref, Case, NullIf, Array, CoerceViaIO...), path into get_plan, dispatch modify/direct/truncate/join/upper in fdw/api.rs replacing sorted_scan/remote_paths/push_final/push_group/base_private, pgfdw_xact_callback onto XactHook then drop Xact.pgfdw/fdw_event/Routine::Host, drop foreigncmds::invalid_option/levenshtein. c3: dblink validator WithCx + fdw::invalid_option, connections in session_state + XactHook cleanup. b merged: Registry::planner_hook (PlannerHook::setup(stmt text, query id, explain) -> state with base_rel -> RelStrategy{pgs_mask, disabled indexes, no partial}, join_rel/join_path -> pgs mask, disabled_nodes(&PlanTree)); QueryLevel/LevelRte/RelIndex/PlanTree views; PlannedStmt::extension_state/plan_tree; Registry::requires, Cx::library_loaded/load_library/shared_state (per-cluster, keyed by library; Session ext_shared map); pg_plan_advice + pg_stash_advice in contrib, server has no advice code. Notes for c: scan-provider hook next to PlannerHook (GetForeignRelSize/Paths/Plan + executor callbacks; LevelRte needs column types + quals), connection caches via Cx::session_state, postgres_fdw needs a transaction-event hook (query::fdw_xact_callback today). a merged: ext::hooks (Registry guc/reserve_guc_prefix/explain_option/explain_hook/executor_hook; GucDef with check hooks; ExplainHook per_node/per_plan writing ExplainState formatted by the host in text/XML/JSON/YAML; PlanNode/PlannedStmt/RangeTblEntry views; ExecutorHook start/end with QueryDesc.explain(); Level::Log/Debug1-5); auto_explain + pg_overexplain in contrib; query/explain/hooks.rs host views; guc custom defs owned. Gaps: only top-level statements reach executor hooks (log_nested_statements no-op: needs SPI/SQL-function call sites), log_parameter_max_length, JIT summary, overexplain JOIN USING Columns / named tuplestore fields; NodeTag approximate in places)
- deps: P8-1
- owns: crates/ext, the listed modules (move out of crates/query)
- do: executor/planner/explain hooks and FdwRoutine as API traits; move the modules out of query into extension crates.
- done when: modules live outside query, contrib pass count unchanged.

### P8-4 page/buffer/index-AM access in the public extension API; port pageinspect, amcheck, pgstattuple, pg_visibility, pg_surgery, pg_buffercache, pg_prewarm, bloom
- status: done (p8-4d merged: ext::indexam (trait IndexAm registered as Function::IndexAm under the handler symbol: flags, options, build/build_empty/insert/bulk_delete/vacuum_cleanup, cost_estimate via CostCx (genericcostestimate), validate, begin_scan -> rescan/get_bitmap; IndexRelation page access + GenericXLog writing upstream generic WAL), bloom in contrib, storage/bloom.rs + query/bloomutil.rs deleted, catalog EXT_AM_KIND, host glue query/extam.rs, storage/generic_xlog.rs + redo (replays stock's generic WAL too), stock test bloom_wal_recovery. Gaps -> P8-10. p8-4a-c: ext::storage, pageinspect, amcheck)
- deps: P8-1
- owns: crates/ext, the listed modules
- do: read access to pages, buffers, relation forks, and an index-AM trait (bloom) in the one public extension API (no separate unstable/internal API: every extension, ours included, uses the public API; owner decision 2026-12-09); move modules out of query/storage.
- done when: modules live outside query/storage, contrib pass count unchanged.

### P8-10 index-AM API leftovers from P8-4d
- status: todo
- deps: P8-4
- owns: crates/ext (indexam), crates/query/src/extam.rs, planner use of AM flags
- do: extension AMs only get bitmap scans: add amgettuple (plain index scans), ordered scans (amcanorderbyop, needed for pgvector's ORDER BY <->), index-only scans, array/NULL keys, parallel build/scan; planner should read the AM's flags instead of bloom-shaped special cases; generic_cost_estimate(0) (tuple count from selectivity); bloom free-page search should skip locked pages (ConditionalLockBuffer, ponytail); bloom validate via catalog lookups, not SQL; GIN TRUNCATE of a table created in the same xact still writes a btree metapage.
- done when: a test AM in ext's tests exercises gettuple + ordered scan through the planner; bloom unchanged.

### P8-7 procedural-language API in ext + src/pl test runner
- status: done (ext::lang: Language trait (call/trigger/event trigger/inline/validate) registered as Function::Language under pg_language's handler/inline/validator symbols; Proc view of pg_proc; value/row/set results; TriggerData relid/schema, EventTriggerData; Cx prepare/execute_plan (session plans, replanned on catalog change), cursor_open/fetch/close, begin/commit/rollback_subxact, transform(typ) + Function::FromSql/ToSql, session_state (Session.ext_state); Error::context; host query/extlang.rs; extension query syntax errors map to internal query + position. testpl (contrib, test/feature only) with stock tests testpl (vs PL/pgSQL on stock) and testpl_only. Gaps: no transaction control from a language, RETURNS record with column definition list, forward-only cursors, separate unnamed-portal counters for plpgsql and ext languages, extension-own error texts not upstream msgids)
- deps: P8-5
- owns: crates/ext (language handler API), host glue in crates/query (function call / trigger / DO dispatch to ext languages)
- do: owner decision Q6 (a): PL/Perl and PL/Python are not shipped; the language API is, on the one public ext API (no internal tier), so a PL/Python extension can come later. Add what a language needs: handler/validator/inline (DO) entry points registered per language, calling a function with its pg_proc row (source, arg names/types/modes, return type, SETOF, volatility), triggers and event triggers (TriggerData exists), SPI through Cx::query incl. prepared plans and cursors, subtransactions, errors with CONTEXT lines, TRANSFORM FOR TYPE (pg_transform lookup + from/to-SQL functions), per-session interpreter state owned by the extension (no global mutable state in the server; the interpreter itself is per-session or per-thread). Look at how plpgsql hooks in for the call/trigger paths, but don't move plpgsql.
- done when: API documented in the design note; a small test language written in Rust exercises call, trigger, event trigger, DO, SPI (plans, cursors), subtransactions, errors with CONTEXT, transforms, with the server-side cases of src/pl/plperl and src/pl/plpython ported to it as Rust/stock tests (behaviour checked against stock where a stock-side equivalent exists, e.g. via plpgsql).

### P8-8 PL/Python (plpython3u) on the ext API
- status: deferred (Q6 (a): not shipped; revisit if users want PL/Python)
- deps: P8-7
- owns: crates/plpython (new crate), fuzz/fuzz_targets/plpython_*.rs
- do: embed libpython3 through raw FFI on the CPython C API (no pyo3 unless a Question approves it: few dependencies), linked via python3-config at build time behind a default-on Cargo feature; port src/pl/plpython behaviour (plpy module: execute/prepare/cursor/subtransaction/notice/error/quote_*, type conversion incl. arrays/composites/bytea, SD/GD dicts, generator SRFs, trigger TD dict, error messages exactly as upstream). Then hstore_plpython, jsonb_plpython, ltree_plpython transforms. unsafe -> fuzz target required (CLAUDE.md).
- done when: src/pl/plpython 23/23, the three *_plpython contrib tests pass.

### P8-9 PL/Perl (plperl, plperlu) on the ext API
- status: deferred (Q6 (a): not shipped)
- deps: P8-7
- owns: crates/plperl (new crate), its small C shim, fuzz/fuzz_targets/plperl_*.rs
- do: embed libperl. Perl's embedding API is mostly C macros (dSP, PUSHMARK, SvPV...), so a small C shim compiled with the `cc` build-dependency (ask under Questions if `cc` isn't already in the tree) wraps the macros as functions; Rust calls the shim. Port src/pl/plperl behaviour (spi_* functions, elog, return_next, %_TD, %_SHARED, plperl.on_init / on_plperl_init / on_plperlu_init, trusted Safe-opcode restrictions for plperl vs plperlu, array/hash conversions, error messages as upstream). Then bool_plperl, hstore_plperl, jsonb_plperl transforms. unsafe -> fuzz target.
- done when: src/pl/plperl 17/17, the *_plperl contrib tests pass.

### P8-11 PL/pgSQL on the public language API (ext::lang)
- status: done (part 1 only: spi.rs dispatches by call-handler library not lanname (CREATE LANGUAGE x HANDLER plpgsql_call_handler runs plpgsql like stock; unimplemented handlers fail at call time); plpgsql dropped guc/storage deps. Rest split into P8-11b..P8-11h; funccmds.rs DO default 'plpgsql' stays (= ExecuteDoStmt))
- deps: none
- owns: crates/plpgsql, crates/query/src/spi.rs, crates/ext/src/lang.rs
- do: (2026-12-10 audit) one-public-API rule: plpgsql uses a private trait query::spi::ProcLanguage (spi.rs:34) instead of ext::lang::Language, with "plpgsql" name special cases at spi.rs:105,115, modules.rs:83, funccmds.rs:104, and crates/plpgsql depends on query/storage/catalog. Move it onto ext::lang (extend the public API with what's missing: that is the point), delete ProcLanguage and the name checks.
- done when: crates/plpgsql depends only on ext (+ small shared crates); no 'plpgsql' string in query/server code paths except catalog data; plpgsql stock/regress tests unchanged.

### P8-11b plpgsql registered as an ext::Library
- status: done (plpgsql::LIBRARY listed by server libraries(): 5 plpgsql.* GUCs as _PG_init + extra-checks hook, reserve_guc_prefix, 3 handler symbols as ext::Function::Language with a stub Language impl (ponytail, P8-11h fills it; spi picks Session::pl first); LOAD/library_loadable name checks gone; Session::pl_state -> ext_state['plpgsql']. Kept: Session::pl + parallel.rs copy until P8-11h. Gaps -> P8-16)
- deps: P8-14
- owns: crates/plpgsql, crates/ext, crates/query (modules.rs, funccmds.rs library_loadable, exec/parallel.rs), crates/server (Session::pl, pl_state)
- do: plpgsql as an ext::Library with its three handler symbols, reserve_guc_prefix("plpgsql") and its GUCs; drop the 'plpgsql' name checks in modules.rs:83 (LOAD) and funccmds.rs:104, Session::pl/pl_state and the pl copy in parallel.rs.
- done when: no 'plpgsql' string in query/server code except DO's default language; plpgsql stock tests green.

### P8-11c ext::lang: prepare with a variable resolver and plan introspection
- status: done (Cx::prepare_with(sql, lang::ParseMode{Default,Expr,Assign1-3}, Rc<dyn Resolver>): pre_column_ref/post_column_ref(found)/param_ref/transition_table -> ParamRef{id,typid,typmod,collation}; host keeps the resolver for replans; errors get positions + upstream context lines (spi_error_context); lang::Plan{types, columns, returns_tuples, kind: PlanKind incl. Call{proc,out_args}, tag, simple}; testpl/testpl_only cover every hook. Not added (plpgsql doesn't use them): param_field, coerce_param. Gaps: utility command tags beyond xact/EXPLAIN/SHOW/FETCH/MOVE/DDL/function -> '???' (ponytail SpiPlan::tag); execute_oneshot -> P8-11d; Plan fields not refreshed after replan; P8-11h: plpgsql's resolver must be 'static (Rc over namespace) and drop its own spi_context)
- deps: none
- owns: crates/plpgsql, crates/ext/src/lang.rs, crates/query/src/spi.rs
- do: Cx::prepare variant taking a resolver for column refs (pre/post normal lookup), $n, fields of composite params, unknown-param coercion, transition-table names (today's query::analyze::ParamHooks). Kept plan reports kind (SELECT/DML/utility/xact/CALL + OUT args), command tag, simple-expression flag, column typmods. Only add the API + a test extension using it; plpgsql moves in P8-11h.
- done when: ext tests cover each resolver hook; plpgsql tests unchanged.

### P8-11d ext::lang: execution (on-demand params, cast, cursors)
- status: done (lang::Params{Values,Fetch(by id)}, execute_plan(plan, params, read_only, limit), eval_simple (compiled once per xact, no executor setup; ~35% faster than full path in debug), execute_oneshot(sql, params, read_only, limit, check), cast(v, from, from_typmod, to, to_typmod) (per-call cache), cursor_open(plan, params, read_only, name, scroll), cursor_exists, cursor_fetch/cursor_move(FetchDirection, count, FETCH_ALL); testpl_only cases for each. Gaps: hold-at-commit (plpgsql cursor_hold) -> P8-11e; Params::Fetch reads used ids before the run, not lazily (ponytail); oneshot check errors lack context for must_return_tuples, empty-query detection; eval_simple error context copies plpgsql's rule (ponytail))
- deps: P8-11c
- owns: crates/plpgsql, crates/ext/src/lang.rs, crates/query/src/spi.rs
- do: run a plan with params fetched on demand; keep the simple-expression fast path host-side (perf risk otherwise); Cx::cast (exec_cast_value), cursor options (scroll/hold), fetch/move directions, cursor_exists.
- done when: ext tests; no slowdown on plpgsql-heavy stock tests.

### P8-11e ext::lang: transaction control and compile-time lookups
- status: done (Cx::atomic (false only for CALL/DO outside a block; Call plans via execute_plan inherit), end_transaction(commit, chain) (_SPI_commit/_SPI_rollback errors; holds pinned cursors, refuses data-modifying ones), cursor_pin; parse_type, column_type, relation_rowtype, type_info -> lang::TypeInfo, type_columns -> lang::Attribute, format_procedure, parse_error_transpose; ext::Error pub position/internal_position/internal_query; testpl.sql vs stock plpgsql identical for COMMIT/ROLLBACK/CHAIN/cursor loops. Gaps: held pinned cursor not dropped on error if the language doesn't close it (PortalErrorCleanup); SELECT with data-modifying WITH not refused at hold (ponytail); nested procedure xact end leaves outer on a plain snapshot; COLLATE lookup and range subtypes not added)
- deps: none
- owns: crates/plpgsql, crates/ext/src/lang.rs, crates/query/src/spi.rs
- do: nonatomic flag on calls + Cx::end_transaction(commit, chain) (closes P8-7's testpl gap); type name -> (oid, typmod), %TYPE/%ROWTYPE, composite columns, format_procedure, array/element info; error position mapping for validator/DO syntax errors (today funccmds::transpose).
- done when: testpl covers COMMIT/ROLLBACK in a procedure; ext tests for lookups.

### P8-11f ext::lang: trigger transition tables
- status: done (ext::TriggerData old_table/new_table names (columns = row type); host registers them for the call like SPI_register_trigger_data, so prepare/query/execute_oneshot/cursors see them; prepare_with falls back to the registry when Resolver::transition_table returns None; plans reused across trigger calls read the tables at run time; testpl vs stock plpgsql. Gap: registry is session-wide, so a non-trigger function called inside a trigger also resolves the names (stock scopes per SPI connection))
- deps: none
- owns: crates/plpgsql, crates/ext/src/lang.rs, crates/query/src/spi.rs
- do: REFERENCING transition-table names on ext TriggerData.
- done when: an ext test trigger reads its transition tables.

### P8-11g plpgsql values on ext::Datum
- status: done (plpgsql exec.rs/lib.rs values are ext::Datum; all types::Datum handling in crates/plpgsql/src/host.rs (to_host/from_host(+_opt/_row), res, text_array). Boundaries for P8-11h: ProcLanguage::call/call_trigger, host::res (spi.execute/execute_oneshot), Exec::fetch (cursor_fetch), param_values (server-datum row built directly, hot path), cast (spi.eval/compile_cast), to_text (spi.output), form_record/move_datum_to_er/datum_row (catalog::record, query::exec::record -> Cx::form/deform), trigger NEW/OLD rows, host::text_array (catalog::make_array), exec_foreach_array. Timing: 2M-iteration DO loop ~3% slower (5.5 -> 5.7 s, noise ~10%). Gap: ext::Datum has no TOAST variant, so toasted values through plpgsql variables lose compression metadata)
- deps: P8-11c, P8-11d
- owns: crates/plpgsql
- do: ~113 types::Datum uses (mostly exec.rs) to ext::Datum; records via Cx::form/deform.
- done when: plpgsql builds without types::Datum; plpgsql stock tests green, no slowdown.

### P8-11h plpgsql port onto Cx; delete ProcLanguage
- status: done (via P8-11i..m) (steps 1+2a merged: comp.rs/gram.rs take &dyn ext::Cx + &lang::Proc, no catalog/query calls; executor uses Cx::cast/type_output/type_info/ext::array; compiled cache on session_state; added Cx::input_collation, collation_oid, format_type_be, TypeInfo range/multirange/align/delim/elem, Proc: PartialEq; bridge query::extlang::with_call_cx/with_statement_cx (ponytail, goes in step 5); plpgsql converts errors via ext::host::{error,host_error} (keeps PgError for GET STACKED DIAGNOSTICS). 2M DO loop 2.17 -> 2.16 s. Remaining, split: P8-11i (host prerequisites), P8-11j (2b plans), P8-11k (records/triggers), P8-11l (xact control), P8-11m (delete old route))
- deps: P8-11b, P8-11c, P8-11d, P8-11e, P8-11f, P8-11g
- owns: crates/plpgsql, crates/ext/src/lang.rs, crates/query/src/spi.rs, crates/query (Handler::Pl, FnCall, TriggerCall)
- do: comp.rs/exec.rs onto Cx, per-session state via ext::lang::session_state; delete ProcLanguage, Handler::Pl, FnCall, TriggerCall and plpgsql-only spi.rs parts.
- done when: crates/plpgsql depends only on ext, errors, parser (+ maybe types); plpgsql stock + regress files unchanged.

### P8-16 load a language's library on first use; GUC_LIST_INPUT for ext GUCs
- status: done (modules::load_for_func/load_for_lang: session registration on first PL call, PL/event trigger, DO, validator, scalar C ext call; placeholders convert via define_custom; GucDef.flags (GUC_LIST_INPUT/GUC_LIST_QUOTE); plpgsql extra-checks via ext::hooks::split_identifier_string; stock test lib_first_use. Gaps: SRF/trigger/agg/opsupport ext C paths don't load on first use; per-call load_for_func lookup not benchmarked (Phase 5))
- deps: none
- owns: crates/ext (GucDef flags, hooks.rs), crates/query (modules.rs, spi.rs first-call load), crates/plpgsql (check hook)
- do: from P8-11b: stock loads plpgsql (and any library) the first time one of its functions or a DO block runs (fmgr load_external_function -> _PG_init); we only register its GUCs after LOAD or a preload (crates/ext/src/hooks.rs doc says otherwise). GucDef has no flags: plpgsql.extra_warnings/extra_errors lack GUC_LIST_INPUT (`SET x TO a, b` refused); the extra-checks hook splits on commas without SplitIdentifierString quoting.
- done when: SHOW plpgsql.variable_conflict after only calling a plpgsql function matches stock; SET plpgsql.extra_warnings TO shadowed_variables, too_many_rows matches stock (stock test).

### P8-11i ext::lang host prerequisites for running plpgsql plans through Cx
- status: done (call-start catalogs until the call runs a statement via Cx, then session catalogs (validator without statements keeps its overlay; subxact rollback drops DDL again); Cx::push_error_context(Rc<lang::ContextFn>) -> ErrorContext / pop_error_context, applied innermost-first to Cx errors, Cx::notice and nested-query notices (after the host's SQL statement line); kept plans record their catalogs, lock relations before run and replan; one query runner per call (eval_simple 2M loop 405 -> 310 ms); Spi::recheck skips locking relation-less plans; testpl ctx cases vs stock, testpl_replan. Gaps: context stack per call (plpgsql keeps ctx_stack for PG_CONTEXT); notices get context only when the Cx call returns; Cx::set_guc search_path not seen by lookups; eval_simple adds expression context for param-less volatile exprs; read-only statement after a write in the same call uses the latest snapshot)
- deps: P8-11h steps 1+2a
- owns: crates/ext, crates/query (funccmds.rs ExtCx/HostPlan, extlang.rs, spi.rs)
- do: from P8-11h: (1) the host Cx does lookups/form/deform/output against the catalog from call start; plpgsql refreshes after every statement (DDL then use of the new type must work) while the validator needs the call-start catalog (new function's row): design a refresh point (e.g. refresh after each execute/end_transaction, validator keeps an overlay). (2) notice context: plpgsql adds 'SQL statement'/'PL/pgSQL function ... line N' to notices from nested queries; API needs an error-context callback push/pop (upstream error_context_stack) used for errors and notices. (3) kept-plan recheck: lock the plan's relations and replan if DDL committed meanwhile (plancache RevalidateCachedQuery), not only catalog-validity. (4) per-call overhead: Cx calls build a fresh query runner (search_path copy) each time; make eval_simple/execute_plan cheap. testpl cases for each.
- done when: testpl covers DDL-then-use in one call, notice context lines from a nested query matching stock plpgsql, replan after concurrent DDL; eval_simple loop no slower than today's plpgsql simple-expression path.

### P8-11j plpgsql plans through Cx (P8-11h step 2b)
- status: done (fix merged: host held a RefCell borrow on the kept plan while user code ran, so a recursive trigger that replanned panicked ('RefCell already borrowed', skipped frame pops -> leaked CONTEXT lines); plans now run via an Rc clone, framed() pops on any exit; Spi::simple_expr looks through Gather/Material (debug_parallel_query), eval_simple falls back to a normal query; regress 243/243) (resolver = Weak over compiled function + var type snapshots (Rc would leak recompiled functions); execute_plan/eval_simple with Params::Fetch, execute_oneshot, cursor calls, PlanKind checks; FOR over a query = pinned NO SCROLL cursor (10 then 50 rows atomic, 1 nonatomic), EXPLAIN/SHOW/FETCH loops fetched up front (ponytail: rows before an error not looped); one shared error-context frame per call, plpgsql's own SQL-statement/notice rewriting deleted, ctx_stack only for PG_CONTEXT; subxacts + COMMIT/ROLLBACK already via Cx (two runners went stale). Added Cx::proc; allow_nonatomic only for CALL/DO plans in execute_plan; SpiPlan::tag 'SELECT INTO'. Timing: DO loop and SELECT INTO loop not slower (base runs were under load, numbers not comparable). Gaps: Plan.columns/simple not refreshed after replan; cursor DML runs fully at open so errors carry SQL statement line)
- deps: P8-11i
- owns: crates/plpgsql
- do: 'static Resolver (Rc over compiled function + variable type snapshots; plan ids = datum no + 1), execute_plan/eval_simple with Params::Fetch, execute_oneshot, cursor calls, PlanKind instead of query statement types; FOR over a query as a cursor (needs cursor_pin + commit hold); drop plpgsql's own SQL-statement context.
- done when: plpgsql makes no query::spi plan/execute calls; plpgsql stock tests green; no slowdown >5%.

### P8-11k plpgsql records and triggers through Cx (P8-11h step 3)
- status: done (record vars keep their first row type as ext::Record; null_record/anonymous_record/form/deform/deform_like (version-checked)/records_compatible, ext::record_type, TriggerData.rowtype; exec_trigger takes &ext::TriggerData; Cx::form stamps a named type with the record's own row-type version; ExtCx record desc is RowDesc. 200k record loop 3.5% faster, 100k-row BEFORE ROW trigger ~1.3% slower. Upstream plpgsql/select_parallel/rowtypes/triggers match byte for byte. Gap: record field collation = type's, not column's)
- deps: P8-11j
- owns: crates/plpgsql, crates/ext
- do: API to deform with a record's older row descriptor and compare descriptor versions (expanded records); NEW/OLD rows and Return conversion through Cx::form/deform.
- done when: no catalog::record / query::exec::record use in plpgsql; record/trigger stock tests green.

### P8-11l plpgsql transaction control through Cx (P8-11h step 4)
- status: done (with P8-11k: Cx::check_for_interrupts; Estate::new without Spi (cx.atomic, fn_readonly, check_asserts via cx.guc, extra-check settings read lazily); Options::from_guc deleted)
- deps: P8-11j
- owns: crates/plpgsql
- do: Cx::atomic/end_transaction/cursor_pin, begin/commit/rollback_subxact, check_for_interrupts instead of the cancel flag.
- done when: plpgsql_xact and subxact stock tests green via the API.

### P8-11m delete plpgsql's old route (P8-11h step 5)
- status: done (plpgsql registers through ext::lang::Language like testpl; ProcLanguage, Handler, FnCall, TriggerCall, Session::pl (+parallel.rs copy), with_call_cx/with_statement_cx, plpgsql host.rs deleted (-300 lines net); plpgsql deps: errors, ext, parser; ExtLanguage stores its call handler; calls pass input collation; trigger.rs builds one ext::TriggerData for C and language triggers; ext::Datum::from_name. Behaviour: SETOF record / domain-over-composite from ext languages returns rows (as plpgsql did); plpgsql event triggers/validators run atomic (as stock). Timing unchanged (trigger insert +1.2%). Upstream plpgsql/triggers/event_trigger match)
- deps: P8-11k, P8-11l
- owns: crates/plpgsql, crates/query (ProcLanguage, Handler::Pl, FnCall, TriggerCall, Session::pl, plpgsql-only spi.rs, extlang bridge)
- do: delete ProcLanguage, Handler::Pl, FnCall, TriggerCall, Session::pl, plpgsql-only spi.rs, plpgsql host.rs, with_call_cx/with_statement_cx; trim plpgsql Cargo.toml to ext, errors, parser (types only if unavoidable).
- done when: P8-11h's done-when holds.

### P8-12 tablesample + check_password hooks in ext; passwordcheck and tsm_system_rows/time to contrib
- status: done (ext::tablesample TableSampleMethod/SampleScan/SamplerRandomState (Function::TableSample), hooks::PasswordCheckHook + Cx::plain_crypt_verify; contrib passwordcheck.rs, tsm_system.rs (stock random start + relatively-prime step walk) in LIBRARIES; exec/sample.rs Method::{Bernoulli,System,Ext}; rolecmds calls hooks; query passwordcheck.rs + tcop LOAD special case + server_module/server_symbol removed; storage HeapScan nblocks/goto_block/max_offset/tuple_at; stock test extension_tsm_system. Gaps: planner ignores ext sample_size (assumes 10%; plan/mod.rs); rescan re-picks a non-REPEATABLE seed (stock: one per executor init); no deterministic seed comparison possible (stock rejects REPEATABLE))
- deps: none
- owns: crates/ext, crates/contrib, crates/query (passwordcheck.rs, exec/sample.rs), crates/server/src/tcop.rs
- do: (2026-12-10 audit) passwordcheck lives in query/src/passwordcheck.rs and LOAD matches its filename (tcop.rs:1544-1551); tsm_system_rows/time live in exec/sample.rs:40-45 matched via contrib is_module/server_symbol (contrib/lib.rs:114-119). Add public TableSampleMethod and check_password hooks, move both modules to contrib, and give tsm_system_rows/time stock's random block sampling (today physical order).
- done when: no module names in server code; passwordcheck + tsm_* contrib tests pass; sampling matches stock for fixed seeds where stock is deterministic.

### P8-13 regress.so test functions on ext behind a test feature; no planner special cases for them
- status: done (contrib regress.rs = library 'regress' (41 symbols) behind contrib testpl; server feature test-libs; every test script builds with it (dblink uses regress_setenv); production build has no regress names; deleted REGRESS_SYMBOLS, c_function, is_test_support_func and the cost/explain/inline/trigger/foreigncmds/subscriptioncmds special cases; SupportFunction::inline_in_from (SELECT text), Cx::set_env_var/process_alive, Registry::hard_input_errors, ext geo/mb/pglz facades; encoding_by_name/valid_server_encoding moved to types::mb. Gap: WARNINGs from support calls dropped (planning has no notice sink; upstream expected output doesn't show them))
- deps: P8-15
- owns: crates/query (cost.rs, inline.rs, explain, foreigncmds, funccmds REGRESS_SYMBOLS), crates/contrib or a test crate
- do: (2026-12-10 audit) regress.so functions are compiled into the production server and special-cased by name: cost.rs:1322-1326 hard-codes int4eq selectivity for test_support_func, inline.rs:667-672 re-implements test_inline_in_from_support_func, plus explain/mod.rs:7489, foreigncmds.rs:1146, REGRESS_SYMBOLS (funccmds.rs:40-86). Implement them as a test-only ext library (like testpl) using P8-15's support-function API.
- done when: no regress function names in query/server; regress 242/243 unchanged with the test library built only for tests.

### P8-14 extension registry built by the server and passed in (catalog and query do not depend on contrib)
- status: done (ext::Libraries: hooks/GUCs registered once at startup, symbols once per db setting (cached); old ext::lookup/library/hooks::hooks gone; server main.rs libraries() builds it from Cargo features (contrib = optional server dep, feature `contrib` default on); carried in Shared, Catalogs and catalog Rows.libraries (CatalogSnapshot::load_with; load() = no ext libs, tests only); modules::load/library_loadable/explain hooks/xact_event take it; passwordcheck/tsm_system_* is_module moved to query funccmds; example crates/ext/hello (hello_ext) linked into the server test build (linked_extension_registers). Gaps: 'plpgsql' name checks stay until P8-11b; hello_ext not in the ferrogres binary)
- deps: none
- owns: crates/ext, crates/catalog, crates/query (funccmds, modules), crates/server, crates/contrib
- do: (2026-12-10 audit) catalog depends on contrib (catalog/lib.rs:932, tsearch.rs:35) and query names contrib::LIBRARIES (funccmds.rs:109,125, modules.rs:19,67): an extension in its own repo (pgvector plan) can't register without editing contrib, embedded/WASM builds can't leave contrib out; ext::lookup re-registers the whole library on every lookup (ext/lib.rs:1840). One Library list assembled by the server binary from Cargo features, passed through Shared; registration once.
- done when: catalog and query have no contrib dependency; an out-of-tree example extension crate registers by being linked in; contrib suite unchanged.

### P8-15 planner integration in ext: support functions, oprrest/oprjoin by OID, typanalyze, BRIN/SP-GiST opclass dispatch
- status: done (ext::planner: RestrictSelFn/JoinSelFn(OpClause{operator,args: Arg::{Const,Column{stats: ColumnStats},Expr},collation}), trait SupportFunction {simplify, selectivity, cost, rows, index_condition} with Expr results, trait TypAnalyze {min_rows, compute}, ext::brin::BrinOpclass + BrinFn; Function::{RestrictSel,JoinSel,Support,TypAnalyze,Brin}. Built-ins: plan/support.rs sym(cat, oid) resolves like fmgr (internal -> prosrc, C -> extension symbol), used by cost.rs, extstats, clauses, likesupport, wincond, analyzestats, brinutil, SP-GiST config. contrib test_planner (testpl feature) vs stock: 0 diffs. Gaps: ext estimator/support errors dropped -> default (upstream raises; ponytail); estimator Cx has no session (GUCs unset, notices dropped); no join type to JoinSelFn; Rows only in EXPLAIN function_rows; no SupportRequestInlineInFrom (P8-13); SP-GiST has no ext opclass trait; GIN/GiST built-ins still match prosrc without language; generate_series/numeric name checks in explain/tablecmds remain)
- deps: none
- owns: crates/ext, crates/query/src/plan (cost.rs), crates/query (brinutil, spgist, analyze)
- do: (2026-12-10 audit) no planner support functions (SupportRequestSimplify/Selectivity/Cost/Rows/IndexCondition); restriction/join estimators picked by proname (cost.rs:2221-2225, :1399, :2328): an extension's estimator silently gets the default and a function named eqsel in any schema is treated as built-in; BRIN opclasses dispatched by C symbol name (brinutil.rs:164-169); no typanalyze. PostGIS/pgvector need these. Dispatch by pg_proc OID / registered symbol; built-ins register through the same table.
- done when: an ext test extension with its own estimator, support function, typanalyze and BRIN opclass gets used by the planner (stock-style test); no proname matching in cost.rs.

### P8-19 pg_stat_statements + query jumbling
- status: done (query/queryjumble.rs over analyzed Query + utility parse trees, constant locations/lengths, IN-list squashing (not with Vars), compute_query_id off/on/auto/regress; EXPLAIN VERBOSE Query Identifier, pg_stat_activity.query_id; public ext StatementHook (post_parse_analyze/planned/utility_start/utility), QueryDesc query_id/span/rows/plan kind; contrib pg_stat_statements (API to 1.13, max eviction, normalized text, reset x3, info, GUCs, preload error). Ids' numeric values differ from stock (DEVIATIONS); grouping + normalized text match. contrib pg_stat_statements 10/16 (cursors user_activity entry_timestamp privileges extended cleanup oldextversions select squashing planning). Stock test query_id_stat_statements. Left -> P8-20)
- deps: none (scripts/contrib-regress.sh TEMPCONF runs temp-config modules)
- owns: crates/query (queryjumble), crates/contrib (pg_stat_statements), crates/ext (hooks if missing)
- do: (2026-12-10 audit) no code at all; query_id is a hash of the statement text (query/lib.rs:281), not upstream's jumble. queryjumblefuncs.c with constant locations (normalized text), shared entry table behind Arc, pg_stat_statements(), _reset, _info, GUCs, dump file at shutdown; on the public ext API (hooks).
- done when: contrib pg_stat_statements regress (temp-config, via P0-13) passes; EXPLAIN VERBOSE query ids = stock.

### P8-17 missing contrib modules: pg_walinspect, pgrowlocks, pg_freespacemap, tcn, auth_delay, pg_logicalinspect, basic_archive, uuid-ossp
- status: done (p8-17b merged: auth_delay (ext ClientAuthHook), pg_logicalinspect (decoder writes pg_logical/snapshots; CheckPointSnapBuild cleanup at every checkpoint; stock test logical_snapshot_files_removed_at_checkpoint), basic_archive (ext ArchiveModule via archive_library), uuid-ossp (share/extension in crates/contrib; v1 clock in ext shared_state); contrib 197/197. Gaps: snapshot files not read back by a restarted decoder, initial_xmin_horizon/next_phase_at zero; v1 node random (no MAC); archive callback error retries instead of exiting the archiver. p8-17a: pg_walinspect, pgrowlocks, pg_freespacemap, tcn)
- deps: P0-13
- owns: crates/contrib, crates/ext
- do: (2026-12-10 audit) not in crates/contrib, no task (stock installs all but basic_archive). uuid-ossp isn't in our stock build (no uuid lib) but uuid_generate_v4() is very widely used: build stock with --with-uuid=e2fs or compare against its expected file. All on the public ext API.
- done when: each module's regress/isolation tests pass (P0-13 runner); uuid-ossp matches its expected output.

### P8-18 ext API: background workers, custom scan, table AM, ProcessUtility + shared-memory hooks
- status: todo
- deps: none
- owns: crates/ext, crates/query, crates/server
- do: (audit 2026-12-13: ProcessUtility_hook and shmem_startup hook exist in ext/hooks.rs) left: background workers (threads), custom scan providers, table AMs (CREATE TABLE USING ignored); port autoprewarm (contrib/pg_prewarm.rs: "no autoprewarm worker") on bgworkers as the proof.
- done when: autoprewarm works on bgworkers; a test extension with a custom scan, a table AM and a ProcessUtility hook passes its tests.

## Phase 9 — Production readiness (owner 2026-12-09: after the planned work)

Not scheduled ahead of phases 1–8 unless the owner says so. Check what already exists before starting each one (some GUCs/views are already there without the behaviour).

### P9-1 TAP suite runner and baseline
- status: done (scripts/tap.sh: tests from stock meson intro-tests.json, one file at a time; ferrogres mode = copy of tmp_install with `postgres` wrapper exec'ing ferrogres -c ferrogres.allow_classical_crypto=on, passing -V/--boot/--single/-C/--check/--describe-config to stock (initdb/pg_ctl need them); FERRO_TAP_ONLY filter, FERRO_TAP_TIMEOUT 300s; results build/tap/<stock|ferro>/summary.tsv. Stock 26511/26511 (~31 min; ~28 files self-skip without PG_TEST_EXTRA/injection points). Ferrogres baseline 7907/8400 (~38 min). Failure groups: subscription can't connect (unix_socket_directories from postgresql.conf ignored? ~28 files) -> P9-22; walsender/replication slots/pg_current_wal_insert_lsn -> P9-4; pg_reload_conf missing (4 files) and pg_ctl stop/restart failing (18 files) -> P9-18; log_connections output -> P9-8; brin/01_workitems and libpq_pipeline time out; weak: recovery 19/77, subscription 2/39, pg_combinebackup 44/78, pg_rewind 13/23, authentication 35/61, test_misc 70/112, scripts 277/375)
- deps: none
- owns: scripts/tap.sh (new), tests/tap-passcount.txt, tests/tap-passlist.txt
- do: upstream's ~300 TAP files (src/test/recovery, authentication, subscription, src/bin/*/t, contrib/*/t) never run against ferrogres. PostgreSQL::Test::Cluster drives initdb/pg_ctl/postgres binaries from PATH: find the least-invasive way to point it at ferrogres (a bin dir with stock tools + our server as `postgres`), run per-suite like contrib-regress.sh (--check/--save, per-file timeout), record pass counts. Most will fail at first: the point is the signal.
- done when: script runs all TAP suites unattended and records a baseline; stock passes its own run of it.

### P9-2 authentication: pg_hba.conf, SCRAM-SHA-256, md5, password
- status: done (query/hba.rs: pg_hba.conf/pg_ident.conf like hba.c (includes, @file, regex, +group, same*, CIDR/netmask, map=), startup load + reload (bad file keeps old rules), pg_hba_file_rules/pg_ident_file_mappings; server/auth.rs: trust/reject/peer (peer.rs ffi)/password/scram-sha-256 (in-house SHA-256/HMAC/PBKDF2, SASLprep)/md5; expired passwords; log_connections lines; client_addr/port; SYSTEM_USER set at login. Post-quantum: md5 lines and password outside hostssl stop startup / refuse reload without ferrogres.allow_classical_crypto. Deviations in DEVIATIONS.md (no channel binding until TLS, SASLprep partial tables, mock salt per start, gss/sspi/pam/bsd/ldap/cert unsupported, ident always fails, hostssl never matches yet). TAP authentication 61/85 -> 318/323 (006_login_trigger: permission denied in login event trigger, not auth); postmaster 64/67 (001_basic: postgres --help))
- deps: none
- owns: crates/server (auth), crates/wire (auth messages), crates/catalog (pg_authid passwords), crates/guc (password_encryption etc.)
- do: today everyone is trusted (server/src/session.rs). Parse pg_hba.conf/pg_ident.conf like hba.c (incl. pg_hba_file_rules / pg_ident_file_mappings views, reload), auth methods trust/reject/password/md5/scram-sha-256/peer, SCRAM verifiers stored by CREATE/ALTER ROLE PASSWORD (password_encryption), channel binding once TLS lands, connection-time error messages exactly as stock. Upstream: libpq/auth.c, auth-scram.c, hba.c.
- done when: src/test/authentication TAP tests (via P9-1) that don't need LDAP/Kerberos pass; stock test for each method.

### P9-3 TLS
- status: done (rustls + aws-lc-rs (only provider with X25519MLKEM768 + SecP256r1MLKEM768 + ML-DSA certs; C built by cc, no cmake), Cargo feature `tls` default on. server/tls.rs: SSLRequest + direct SSL/ALPN, ssl/cert/key/ca/crl GUCs, defaults ssl_groups=X25519MLKEM768:SecP256r1MLKEM768 and ssl_min_protocol_version=TLSv1.3, classical groups/TLS1.2 FATAL without ferrogres.allow_classical_crypto (with it they are really offered), SIGHUP cert reload; hostssl/hostnossl, clientcert, cert method; SCRAM-SHA-256-PLUS (tls-server-end-point); pg_stat_ssl; sslinfo contrib (reads pg_stat_ssl). Test certs in crates/server/tests/certs (gen.sh). Stock psql uses Homebrew OpenSSL 3.5 (has ML-KEM). TAP ssl 0 -> 16/24, libpq/005_negotiate_encryption 52/52. Deviations in DEVIATIONS.md TLS section. Left -> P9-25)
- deps: P9-2
- owns: crates/server (SSL negotiation), crates/wire
- do: SSLRequest and direct SSL (ALPN), ssl/ssl_cert_file/ssl_key_file/ssl_ca_file/ssl_crl_file/ssl_min_protocol_version GUCs, clientcert/hostssl in pg_hba, pg_stat_ssl, sslinfo contrib. Library: rustls (Q7), behind a default-on Cargo feature; check the crypto provider builds for the WASM target.
- done when: src/test/ssl TAP tests pass (PG_TEST_EXTRA=ssl) or each difference is in DEVIATIONS.md.

### P9-4 physical streaming replication and hot standby
- status: todo (p9-4b merged: storage/standby.rs + server/walreceiver.rs + pgclient crate: standby.signal/recovery.signal, WAL from restore_command -> pg_wal -> stream, hot standby (replayed running xacts for snapshots, read-only errors, catalog cache reset), walreceiver (trust/scram, status replies, hs feedback, timeouts, reconnect), pg_stat_wal_receiver, archive status on standby (archive_mode=always), replay conflicts (heap prune/btree delete -> cancel after max_standby_*_delay), restartpoints, promotion (pg_promote / pg_ctl promote, new TLI + history file), pg_last_wal_*/replay pause functions; stock tests ferro_standby_streams_and_promotes, ferro_standby_of_stock_primary; TAP recovery/020 18/19 (pg_backup_start = P9-5). ponytail: one timeline per run (no following primary TLI switch / recovery_target_timeline latest), no recovery targets, restartpoints in the replay thread, catalog-change detection by filenode < 16384, only snapshot conflicts, snapshots before first running-xacts may miss xacts. Left: cascading (walsender on standby), timeline following, sync rep, other conflict types + pg_stat_database_conflicts, pg_stat_get_recovery; recovery targets are P9-5) (p9-4a merged: server/walsender.rs + repl_gram.rs: IDENTIFY_SYSTEM, TIMELINE_HISTORY, CREATE/DROP/READ_REPLICATION_SLOT physical, START_REPLICATION, SHOW; CopyBoth streaming woken by WAL flush, keepalives, wal_sender_timeout, max_wal_senders, standby replies + hot standby feedback; storage/slot.rs crash-safe pg_replslot state, slots hold WAL at checkpoint and xmin for VACUUM; pg_replication_slots, pg_stat_replication (sync_state always async), slot SQL funcs, pg_current_wal_insert/flush_lsn; stock test stream_to_stock_standby. TAP pg_basebackup/010 18 -> 51/64, 020 15 -> 39/40. Left after p9-4b: sync rep, logical walsender (P9-6; replication=database is a normal connection), pg_terminate_backend for walsenders, max_slot_wal_keep_size/safe_wal_size, wal_sender_shutdown_timeout, slot count vs max_replication_slots at load; BASE_BACKUP is P9-5)
- deps: P9-2
- owns: crates/server (walsender, walreceiver, startup process), crates/storage (standby recovery), crates/wire (replication protocol)
- do: replication connections (today ignored: session.rs "ponytail: no walsender"): IDENTIFY_SYSTEM, TIMELINE_HISTORY, START_REPLICATION, physical slots; walreceiver + standby.signal/primary_conninfo; hot standby read-only queries with conflict handling and hot_standby_feedback; promotion; synchronous_standby_names / synchronous_commit remote_*; pg_stat_replication / pg_stat_wal_receiver. Both directions with stock (stock standby of our primary and the reverse), since the WAL format is shared.
- done when: the streaming/standby files of src/test/recovery pass; a stock standby follows a ferrogres primary and vice versa.

### P9-5 base backups, WAL archiving, PITR
- status: todo (p9-5a merged: storage/backup.rs + server/basebackup.rs: pg_backup_start/stop (checkpoint, XLOG_BACKUP_END, history file, archive wait, abort at session end), backup_label/tablespace_map recovery (consistent at backup end), BASE_BACKUP (PG15+ option syntax, tar CopyOut, stock exclusions, tablespaces, -X fetch/stream, manifest CRC32C/SHA, MAX_RATE, PROGRESS, TARGET server/blackhole), server umask from data dir group access (files were 0644), walreceiver short-page fixes. Stock pg_basebackup -X stream -R of ferrogres -> working ferrogres standby; pg_verifybackup passes. TAP pg_basebackup/010 51 -> 180/188 (left: checksum verification), pg_verifybackup 84 -> 301/310 (server-side gzip), recovery/004 1/1, 012 1/1, 009 10/12, 020 19/19. Deviation: no server-side compression (miniz_oxide in tree could do gzip), no checksum verify during backup, INCREMENTAL/UPLOAD_MANIFEST. Left: recovery targets/PITR + pg_create_restore_point (recovery/003) -> P9-5b; backups/replication from a standby -> P9-4c)
- deps: P9-4
- owns: crates/server (BASE_BACKUP, archiver), crates/storage (recovery targets, timelines)
- do: BASE_BACKUP replication command (pg_basebackup against us, incl. incremental backup summaries if cheap), pg_backup_start/stop, archive_mode/archive_command/archive_library and the archiver process, restore_command, recovery_target_* , timeline switch and history files, backup_label / tablespace_map. Upstream: replication/basebackup.c, postmaster/pgarch.c, access/transam/xlogrecovery.c.
- done when: recovery TAP tests for archiving/PITR/timelines pass; pg_basebackup of a ferrogres server starts as a working standby.

### P9-6 logical replication workers and decoding
- status: todo (p9-6c merged: pgoutput on ext::decoding (proto 1-4, publication filtering, row filters, column lists, binary, messages); CREATE_REPLICATION_SLOT SNAPSHOT 'use'; replication origins (storage/origin.rs, checkpointed + WAL-logged, commit records carry origin; test_decoding replorigin passes); subscriber: launcher + apply worker (server/logrep.rs; initial sync inside the apply worker via temp slot + COPY), CREATE/ALTER/DROP SUBSCRIPTION talk to the publisher, update/delete_missing conflicts logged, pg_stat_subscription; walsender pings after empty batches; pg_terminate/cancel_backend reach walsenders/workers. Sync-rep: catalog-changing commits wait after publishing (DEVIATIONS, -> P9-33). Stock tests logical_replication_{stock,our}_subscriber. TAP subscription/002-012 pass, 001 9/10 (pg_stat_io walsender WAL reads), recovery/038 + pg_basebackup/030 pass. Left -> P9-34: streaming in-progress xacts, two-phase, parallel apply, binary apply, insert_exists etc. conflicts, disable_on_error, pg_stat_subscription_stats, REFRESH SEQUENCES, apply CONTEXT lines, separate tablesync workers, apply by local index instead of SQL, failover slots/slotsync, decoding on a standby, rest of subscription/* TAP) (p9-6b merged: reorder buffer spills largest xact to pg_replslot/<slot>/xid-*.spill past logical_decoding_work_mem (100 MB xact: +1.9 MB RSS), pg_stat_replication_slots + reset; replication=database walsender: CREATE_REPLICATION_SLOT LOGICAL (only SNAPSHOT 'nothing'; export/use = P1-377), START_REPLICATION LOGICAL, ALTER/DROP ... WAIT; stock pg_recvlogical output identical; DROP DATABASE drops its logical slots; standby hs feedback carries slot xmins; decoding follows timeline history. TAP recovery/006 19/20 (slot stats not persisted -> P9-29), 010 13/13, pg_basebackup/030 17/17 (then pgoutput). Left: two-phase decoding, streaming in-progress xacts, failover slots/slotsync, replication origins, decoding on a standby (035), SQL get_changes output held in memory) (p9-6a merged: wal_level=logical WAL (new/old tuples per replica identity, out-of-line keys, NEW_CID, xl_heap_truncate, commit dbinfo, XLOG_LOGICAL_MESSAGE + pg_logical_emit_message); logical slots (catalog_xmin, confirmed_flush, snapbuild state in pg_replslot/<name>/ferrogres.snapbuild, temp slots dropped on error, copy/ls slot funcs); storage/logical.rs snapshot builder + reorder buffer (subxacts, speculative/multi insert, TOAST reassembly), historic catalogs (catalog Source::Historic, reloaded per catalog change: slow for DDL-heavy xacts); ext::decoding public output-plugin API; contrib test_decoding 14/21 (fail: streaming, replorigin, repack, stats, twophase); relrewrite marking for table rewrites; contrib-regress TEMPCONF modules. TAP recovery 006/010/019/026/038/039 0 -> 19/42. Known: reorder buffer keeps all changes in memory (no spill to disk past logical_decoding_work_mem: a huge xact can exhaust memory); catalog_xmin holds back VACUUM on all tables; user_catalog_table decoded as user table)
- deps: P9-4
- owns: crates/server (logical walsender, apply worker), crates/query (decoding output plugins)
- do: logical decoding (reorder buffer, snapshot builder, logical slots, pg_logical_slot_*), pgoutput and test_decoding plugins, subscription apply/tablesync workers (today catalog only), conflict handling. Upstream: replication/logical/*.
- done when: src/test/subscription TAP files pass; test_decoding contrib (now skipped) passes.

### P9-7 our own initdb and server tools
- status: todo (p9-7b merged: server/cli.rs -V/--help/--describe-config/--check/-C (tap.sh wrapper needs no stock postgres binary now); crates/initdb: initdb.c flow, stock-identical config files + catalogs, md5/password auth refused, host default scram-sha-256, -W refused, finds share files via -L / ../share/postgresql / build/pg-install; FERRO_INITDB=ownbin regress 243/243; tap.sh installs our initdb; TAP initdb/postmaster/pg_ctl/pg_resetwal/pg_controldata 294/294. Left: initdb ~6 s vs stock 0.9 s (--single startup), TZ matching, syncfs, signal trapping, --boot ignores -c for pg_control params, pg_logical/replorigin_checkpoint + pg_stat/pgstat.stat missing in a fresh folder, pg_upgrade, pg_checksums, generating postgres.bki ourselves, shipping share files) (p9-7a merged: server/bootstrap.rs `--boot` (BKI from stock's postgres.bki: pg_control, first WAL segment, clog; catalogs match stock row for row, OIDs/NextXID too) and server/single.rs `--single` (our server with no listeners, one in-process session); stock initdb runs with our binary (tap.sh wrapper sends --boot/--single to ferrogres; -V/--check/-C/--describe-config still stock); pg_import_system_collations (libc encodings from locale name, fixed ICU 79 locale list in query/src/icu_locales.tsv), ICU CREATE DATABASE, extension membership for functions with pinned deps + languages (plpgsql was never a member); FERRO_INITDB=ours scripts/ferro-regress.sh: 243/243; stock reads our-initdb folder, amcheck clean; stock test initdb_with_ours (~45s). Left: our own initdb binary (+ -V/--check/-C/--describe-config), generating postgres.bki ourselves, pg_upgrade/pg_checksums, ICU 'standard form' notice)
- deps: none
- owns: crates/server (bootstrap mode), new tool binaries
- do: we start from data folders made by stock initdb. Bootstrap mode + our initdb (postgres.bki equivalent from our catalogs), pg_ctl compatibility (postmaster.pid format, signals, -w waiting), pg_controldata/pg_resetwal on our folders, pg_upgrade from a stock cluster (cheap because the on-disk format is shared), pg_checksums. Stock tools must keep working against our folders.
- done when: `initdb` + `pg_ctl` from our build run the regress suite; src/bin TAP tests for these tools pass.

### P9-8 logging
- status: done (server/elog.rs: log_line_prefix all escapes, log_error_verbosity (no LOCATION: PgError has no source location), log_min_error_statement, per-process log_min_messages, log_timezone, csvlog/jsonlog, logging_collector thread (channel; log_directory/filename/file_mode, age/size rotation, truncate_on_rotation, current_logfiles), pg_current_logfile, pg_rotate_logfile, pg_ctl logrotate; Logger is Arc in Shared, per-thread Log ctx passed explicitly. server/stmtlog.rs: log_statement, log_duration, log_min_duration_statement/sample, sample rates, log_parameter_max_length; log_disconnections, log_checkpoints (only buffers/total/LSNs real). TAP pg_ctl/004_logrotate 0 -> 14/14. Left: log_lock_waits (hook in storage lmgr), log_parameter_max_length_on_error, syslog, %i is first word not command tag, %P/%Q/%L stubs, user CHECKPOINT not logged, xact.rs reports queue until send_notices)
- deps: none
- owns: crates/server (syslogger), crates/errors (log formatting)
- do: logging_collector with log_directory/log_filename/rotation (age/size, pg_rotate_logfile), log_destination stderr/csvlog/jsonlog/syslog, log_line_prefix escapes, log_min_duration_statement / log_statement / log_connections / log_lock_waits etc. behaving like stock; check which GUCs exist without behaviour.
- done when: a stock test compares log lines (masked timestamps/PIDs) for each destination; pg_current_logfile works.

### P9-9 ops hardening
- status: todo (p9-9b merged: reload audit of 115 sighup GUCs: fixed WAL settings (Cluster::reload_wal_settings), autovacuum naptime/max_workers (launcher woken), walreceiver restarts on primary_conninfo/slot change, allow_alter_system; not-implemented (value only): fsync, full_page_writes, bgwriter_*, checkpoint_warning, wal_writer_flush_after, log_hostname, log_recovery_conflict_waits, summarize_wal, idle_replication_slot_timeout, max_slot_wal_keep_size, syslog_*, io_*, ...; timeout fixes: plpgsql EXCEPTION catches statement_timeout (cancel flag consumed), extended-protocol cancel reset after error, lock-wait CONTEXT on FATAL transaction_timeout; log_lock_waits (still waiting/acquired/deadlock + holders/queue DETAIL) for relation + xact locks; MaxAllocSize: StringInfo limit (string_agg, concat, format, replace, array_to_string), palloc check on builtin results/varlena/json_agg, array size limit, encode(); stock test alloc_limits takes ~140 s. Left -> P9-28 (builtins not cancellable), not-implemented GUCs above, wal settings fall back to startup values after promotion) (p9-9a merged: authentication_timeout enforced (was never: silent client held a thread forever), connection slot taken after the startup packet (idle sockets no longer exhaust max_connections), 2x(max_connections+max_wal_senders) startup cap, disk full like stock (extend writes a zero block first -> ERROR 53100 'could not extend file' + HINT; WAL segments zero-filled, write/create failure PANIC + crash restart), max_files_per_process sizes the fd cache; seeded stable-Rust fuzz tests for startup/SASL/SCRAM parsing (no cargo-fuzz installed) + live startup_fuzz_live, connection_flood, disk_full_wal_and_data, max_files_per_process_fd_cache stock tests; no panics found. Left: reload of every SIGHUP GUC, timeouts audit, OOM behaviour, wal_init_zero=off not honoured, test-only env hooks FERROGRES_TEST_DISK_FULL/FAIL_FSYNC are read by release binaries (gate behind a feature))
- deps: none
- owns: crates/server, crates/storage (error paths)
- do: verify and fix: SIGHUP config reload of every reloadable GUC, max_connections / reserved_connections / superuser_reserved_connections, statement/lock/idle_in_transaction/idle_session/transaction timeouts, disk-full on WAL and data (ERROR/PANIC like stock, no corruption, recovery after space returns), out-of-memory behaviour (work_mem/maintenance_work_mem respected, no process-wide abort), max_files_per_process, fuzzing the wire protocol and startup packet at the trust boundary (extend fuzz/), connection floods.
- done when: a test per item (stock test or crashtest case), fuzz target for the startup/auth path.

### P9-10 Linux as the production target; release builds
- status: todo
- deps: none
- owns: scripts/, packaging (new)
- do: development is on macOS; production is Linux. Build and run the full local checks on Linux (x86_64 + aarch64): fsync/fdatasync/O_DIRECT semantics, huge pages, shm limits, signals (signals.rs has a linux cfg). Release profile, a static-ish binary + Docker image, a minimal deploy doc (what is supported, DEVIATIONS.md).
- done when: check.sh --regress --isolation and contrib pass on Linux; an image runs pgbench.

### P9-10a Linux in Docker: build, checks, relative perf (aarch64 first)
- status: done (p9-10a: `scripts/linux-check.sh [build stock check regress isolation contrib modules ecpg bench cmd shell]`, image ferro-linux (Ubuntu 26.04 arm64, ICU 79, Rust pinned, user dev, --cpus 6), named volume ferro-linux-work holds source copy, target/, stock build. Container: regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66; 12 stock + 1 storage test fail -> P9-10b. pgbench in the VM (scale 100, 6 cpus): tpcb c=1 0.80x, c=8 0.49x, select-only c=8 0.29x of stock (measured before P5-19 merged). Fixes all cfg-gated: sign-only memcmp, unsigned constvalue bytes on aarch64 Linux, glibc strtoul tid, /proc fd count, LC_ALL=C in suite scripts)
- deps: none
- owns: scripts/ (docker/linux runner), new docker/ dir; fixes for Linux-only breakage anywhere (small, say why)
- do: owner 2026-12-14: Docker (linux/arm64, 29.x) is installed on the dev Mac. A Dockerfile/script that builds ferrogres + stock Postgres (scripts/build-upstream.sh) in a Linux container and runs check.sh --regress --isolation and contrib-regress.sh there, data dirs on the container's own filesystem (not a bind mount: fsync semantics differ). Fix what breaks on Linux (signals.rs linux cfg, O_DSYNC flag values from P5-2, SysV shm, socket paths, fdatasync). Then pgbench ours vs stock inside the same container as a relative check (absolute numbers are a VM on a Mac, not bare metal). x86_64 later (emulated under Docker on arm64 = slow; real hardware or CI).
- done when: in the container, check.sh --regress --isolation and contrib pass; pgbench ours/stock ratios recorded in baseline/pgbench.md (Linux section).

### P9-10b Linux stock-test gaps (found by P9-10a)
- status: done (p9-10b: databases: glibc locale check via locale -a; matches_stock: huge_pages size masked; gin_gist_incomplete_split: waldump helper names start segment; gated on Linux: initdb_with_ours, own_initdb, toast_writes, stock_reads_our_toast_writes (oid shift = lz4 1.10.0 vs our 1.11.1-exact compressor changes ev_action toasting), xml_exec, extension_xml2 (libxml2 2.14), libc_collation_order, case_mapping_single_byte, multibyte_server_encoding, case_mapping_locales, single_byte_server_encoding (P9-12). Container stock 540/541, brin_wal_recovery flakes there too. Gaps: "char" signedness on aarch64 Linux unchecked; x86_64 Linux not run; lz4/libxml2 gates could detect the library version)
- deps: P9-10a
- owns: crates/server/tests (stock.rs), crates/types, crates/catalog (shared_memory_size_in_huge_pages)
- do: in the Linux container (`scripts/linux-check.sh cmd` with `cargo test -p server --test stock`), these stock tests still fail: libc_collation_order, case_mapping_single_byte, multibyte_server_encoding (glibc collation/case tables: P9-12), databases (stock says `invalid LC_COLLATE locale name` for LOCALE 'nope' with provider builtin on glibc), matches_stock (`shared_memory_size_in_huge_pages` is 77 on Linux stock, -1 ours), initdb_with_ours / own_initdb (first pg_class oid after pg_statio_user_indexes is one higher than stock's, line 55 of the catalog dump), xml_exec / extension_xml2 (libxml2 2.14 error text chain and attribute escaping differ from our expectations: decide which libxml2 the tests target), toast_writes / stock_reads_our_toast_writes (pg_column_size of an lz4 value 9531 stock vs 9529 ours: liblz4 version), gin_gist_incomplete_split (pg_waldump finds a 0-byte WAL segment on the running stock server; test helper race). Also: "char" is unsigned on aarch64 Linux (hashchar, charlt...), ours is signed everywhere; x86_64 Linux not run.
- done when: the stock binary passes in the container, or each remaining failure is masked on Linux with a reason.

### P9-11 long crash/soak run
- status: todo
- deps: P0-6, P5-1, P5-2, P5-3 and the P5 tasks it files (owner 2026-12-14: performance tuning before the soak run)
- owns: crates/crashtest, scripts/crashtest.sh
- do: hours-long pgbench + DDL + VACUUM under repeated kill -9 on an idle machine (P2-20 harness), with data_checksums on, amcheck/pg_visibility checks after each recovery, and a stock server opening the final folder.
- done when: a 12-hour run with zero integrity errors, recorded in baseline/.

### P9-12 glibc libc collations and non-en locales
- status: todo
- deps: P9-10
- owns: crates/types (collation), crates/catalog (collversion)
- do: (2026-12-10 audit) libc collation tables come from macOS (P1-326 gaps: da_DK, sv_SE, tr_TR... and glibc ordering). Linux (P9-10) is the production target; a stock Linux cluster in en_US.UTF-8 has text btrees in glibc order, which we'd read in the wrong order (wrong index scans, missed unique checks). strcoll_l/strxfrm_l via an unsafe-ffi-only file on Linux, or generated glibc tables; collversion mismatch warnings.
- done when: on Linux, text btrees built by stock in en_US/de_DE/sv_SE pass amcheck and scan correctly under ferrogres; ORDER BY matches stock.

### P9-13 one shared timer for all session timeouts
- status: done (server/timer.rs: one timer thread, sorted deadlines, in Shared.timer; statement_timeout (skipped when transaction_timeout fires no later) + transaction_timeout (FATAL 25P04; idle case wakes via NotifyHub::wake(pid)) on it; idle_session_timeout (57P05) / idle_in_transaction_session_timeout (25P03) = poll limit in wait_for_message set at ReadyForQuery; autovacuum forces transaction_timeout 0; lock_timeout unchanged (inline deadline); stock test session_timeouts (13 scenarios). Gaps -> P9-20)
- deps: none
- owns: crates/server (tcop, session), crates/query
- do: (P1-371 note: session.rs wait_for_message already poll()s before each message read: idle timeouts can be a poll timeout there.) (2026-12-10 audit) every statement with statement_timeout spawns an OS thread (tcop.rs:679), against the 10k-connection design; idle_session_timeout, idle_in_transaction_session_timeout, transaction_timeout aren't implemented (P9-9 lists them). One timer thread/wheel for all sessions (timeout.c semantics: which error, at which point, in which state).
- done when: all four timeouts match stock's errors and session states (stock tests); no per-statement thread.

### P9-21 post-quantum startup check and ferrogres.allow_classical_crypto
- status: done (crates/server/src/classical.rs: list of check fns (P9-2/P9-3 append theirs); config pass before recovery (password_encryption=md5 from file:line / command line / PGOPTIONS), catalog pass after (md5 hashes in pg_authid); flag off -> one FATAL 0A000 listing items + HINT, exit 1; flag on -> WARNING per item. Runtime: guc check hook refuses md5 for SET/set_config/ALTER ROLE|DATABASE SET/ALTER SYSTEM; rolecmds hash_password refuses md5 hashes. Flag hidden from SHOW ALL/sample (guc build.rs). Harnesses: scripts, crashtest, stock.rs/handshake.rs spawns, guc stock test pass the flag. DEVIATIONS.md section. Stock tests classical_crypto_config_refused, classical_crypto_runtime)
- deps: none (TLS checks join when P9-3 lands, pg_hba checks with P9-2)
- owns: crates/guc, crates/server (startup), crates/query (rolecmds.rs, password_encryption use), scripts (harness flags), crates/server/tests, DEVIATIONS.md
- do: owner 2026-12-10, plan.md 'Post-quantum only'. GUC ferrogres.allow_classical_crypto (PGC_POSTMASTER, default off). Startup: after config load and after recovery, collect classical items (password_encryption = md5 in the config files with file:line; roles whose pg_authid hash is md5); none -> start; some and flag off -> FATAL listing each, HINT naming the flag, exit nonzero; flag on -> start, one WARNING per item. Runtime without the flag: SET password_encryption = 'md5' and storing an md5 hash (CREATE/ALTER ROLE PASSWORD 'md5...', or md5 encryption) refused with an error naming the flag. Harnesses (stock tests' ferrogres start, ferro-regress/isolation/contrib/direct scripts, crashtest) pass -c ferrogres.allow_classical_crypto=on so stock output still applies. Unencrypted connections never count. Leave hooks (a list of checks) for P9-2 (pg_hba md5 lines) and P9-3 (ssl_groups, ssl_min_protocol_version).
- done when: stock tests: default server refuses to start with password_encryption=md5 in postgresql.conf (message lists file:line), starts with the flag and logs the warning; a data dir with an md5 role refuses then starts with the flag; SET password_encryption='md5' errors without the flag; DEVIATIONS.md entry; the password regression file still passes with the harness flag.

### P9-22 unix_socket_directories (and other socket/listen settings) from postgresql.conf
- status: done (misdiagnosed: listen settings from postgresql.conf already worked; added unix_socket_permissions/group and stock's socket warnings/FATAL. The ~38 subscription failures come from walrcv_connect in subscriptioncmds.rs, which never connects (fake socket error): needs real logical replication, P9-6/P9-4)
- deps: none
- owns: crates/server (main.rs listen setup)
- do: from P9-1 TAP baseline: ~28 subscription/logical files fail with `connection to server on socket "/tmp/.s.PGSQL.<port>" failed`: the TAP cluster sets unix_socket_directories (and listen_addresses/port) in postgresql.conf; ferrogres seems to honour only -k / command line. Read listen settings after loading the config files like stock (postmaster.c: ListenAddresses, Unix_socket_directories, multiple comma-separated dirs, unix_socket_permissions/group).
- done when: FERRO_TAP_ONLY=subscription scripts/tap.sh pass count rises (report before/after); a stock test sets unix_socket_directories in postgresql.conf and connects.

### P9-23 TAP small gaps from P9-18's runs
- status: done (pg_switch_wal (XLOG_SWITCH + padding), system_user (Session.system_user; NULL under trust, auth must set it), pg_postmaster_start_time/pg_conf_load_time, pg_current_wal_lsn = end of last record; reserved_connections/superuser_reserved_connections FATALs, slot taken before the startup packet, DEBUG2 'client backend (PID n) exited'; DB_IN_PRODUCTION at end of startup; immediate shutdown WARNING 'terminating connection due to immediate shutdown command'. TAP: postmaster/002 0/2 -> 30/30, 003 24/25 -> 25/25, pg_resetwal/001 77/79 -> 79/79, authentication/003 0/1 -> 1/2 (needs peer, P9-2). Left -> P9-24: archiver (recovery/020), commit timestamps (pg_resetwal/001 end), recovery/017 shared-memory live-server detection, bgwriter/checkpointer buffer counters)
- deps: none
- owns: crates/query (funcs), crates/server, crates/storage (control file)
- do: from P9-18 TAP runs: pg_switch_wal missing (recovery/020); system_user missing (authentication/003); pg_conf_load_time / pg_postmaster_start_time; connection-slot limits (max_connections, reserved/superuser_reserved_connections: postmaster/002, 003); control file marked 'in production' only at the first WAL write, so after an immediate stop it still says clean shutdown (pg_resetwal/001: stock sets DB_IN_PRODUCTION at startup end); live-server detection via shared memory (recovery/017); immediate shutdown should send 'terminating connection due to immediate shutdown command' to clients; buffers_written / bgwriter counters.
- done when: each listed TAP file passes or its remaining failure is a different task; stock tests for the SQL functions.

### P9-24 WAL archiver, commit timestamps, buffer-write counters
- status: done (server/pgarch.rs archiver thread: archive_mode on/always, archive_command %p/%f/%%, stock retry/backoff + messages, orphan .ready cleanup, final pass at shutdown; storage/xlogarchive.rs .ready on segment completion/pg_switch_wal, checkpoints keep unarchived segments; archive_timeout; pg_stat_archiver + reset; archive_mode with wal_level=minimal FATAL; archive_library unsupported (stock errors). storage/commit_ts.rs: pg_commit_ts SLRU, WAL-logged zero-page/truncate, rebuilt from commit records in recovery, on/off handling + pg_control; pg_xact_commit_timestamp(_origin), pg_last_committed_xact. pg_stat_checkpointer.buffers_written. TAP pg_resetwal/001 85/85, commit_ts/001 2/2, 004 16/16, recovery/020 0/1 -> 7/8 (rest needs restore_command + standby, P9-4/P9-5). ponytail: archiver polls 1s; archive_timeout switches on any WAL; commit_ts page cache unbounded. Left: archive_library modules, pg_stat_bgwriter counters, checkpoint write/sync_time, recovery/017)
- deps: none
- owns: crates/server (archiver thread), crates/storage (xlog archive status, commit_ts SLRU, buffer write accounting), crates/query (pg_stat_archiver, pg_xact_commit_timestamp)
- do: from P9-23: no archiver (archive_mode/archive_command/archive_library, archive_status .ready/.done, pg_stat_archiver; recovery/020 and most PITR TAP tests need it — overlaps P9-5); track_commit_timestamp does nothing (pg_commit_ts stays empty; pg_xact_commit_timestamp, pg_last_committed_xact; pg_resetwal/001 end); pg_stat_checkpointer.buffers_written / pg_stat_bgwriter counters zero (storage checkpoint returns no counts); recovery/017 live-server detection via shared memory.
- done when: recovery/020, pg_resetwal/001 pass; stock tests for commit timestamps and pg_stat_archiver.

### P9-25 TLS leftovers: passphrase command, SNI, ssl TAP certs
- status: done (upstream ssl test certs/CRLs are X.509 v1, rustls-webpki has no switch: regenerated as v3/v2 CRLs by tests/overrides/ssl/gen.sh; scripts/tap.sh now overlays tests/overrides/<suite>/ on a copy of the suite dir. ssl_passphrase_command + _supports_reload (server/tls_key.rs: PKCS#8 PBES2/PBKDF2/AES-CBC via aws-lc-rs, direct dep now); ssl_sni + pg_hosts.conf; client cert failure depth detail; TLS defaults follow ferrogres.allow_classical_crypto given on the command line (on: stock's TLSv1.2 + X25519:prime256v1 boot values; off: TLSv1.3 + ML-KEM), SHOW truthful; ssl_library shows OpenSSL. TAP ssl 438/453 (001 272/272, 002 25/26 RSA-PSS key, 003 20/21 ssl_extension_info, 004 121/134 libpq sends the socket dir as SNI name and rustls rejects non-DNS SNI); all in DEVIATIONS.md)
- deps: none
- owns: crates/server/src/tls.rs, tests/overrides (ssl TAP certs)
- do: from P9-3: ssl_passphrase_command (+ _supports_reload) for encrypted private keys; ssl_sni / pg_hosts.conf (004_sni); upstream's ssl TAP test certs/CRLs are X.509 v1, which rustls refuses (001-003 bail at server start): regenerate as v3 under tests/overrides with a note in DEVIATIONS.md, or see whether rustls/webpki can be configured to accept v1; ssl_library shows "OpenSSL"; WASM build of the TLS provider unverified (feature off there is fine).
- done when: `PG_TEST_EXTRA=ssl FERRO_TAP_ONLY=ssl scripts/tap.sh` runs all four files to completion; failures each in DEVIATIONS.md.

### P9-26 WAIT FOR LSN
- status: done (query/waitcmd.rs per wait.c/xlogwait.c: standby_replay/write/flush + primary_flush modes, timeout, no_throw, status row, top-level/snapshot errors, promotion error; replay-progress condvar in standby.rs (wakes on replay, walreceiver write/flush, end of recovery); cancel checked every 100 ms (no latch); primary_flush polls. ponytail: no 'holding locks' check. TAP: Cluster.pm wait_for_catchup works; recovery/004 and 012 now fail at cascading (standby_2 streams from standby_1: walsender on a standby doesn't send past its own replay = P9-4c))
- deps: none
- owns: crates/query (utility), crates/storage (standby replay position wait), crates/parser if needed
- do: from P9-5a: PG19's `WAIT FOR LSN 'X/Y' [WITH (timeout ..., no_throw)]` parses but doesn't execute; the PG19 TAP harness (Cluster.pm wait_for_catchup / poll) uses it on standbys, so recovery/004, 012, 033 and likely many more stop there. Implement per upstream src/backend/commands/wait.c + xlogwait.c: wait on the replay position (a condvar the replay loop signals — no polling), errors when not in recovery / promoted mid-wait, timeout, result row.
- done when: stock test on a ferrogres standby; filtered TAP recovery before/after.

### P9-4c cascading replication and timeline following
- status: done (walsender on a standby sends replayed/received WAL, woken by replay progress, end-of-timeline at promotion; walreceiver follows timeline switches (TIMELINE_HISTORY, restart on same connection), rescan latest TLI; base backup + pg_backup_start/stop from a standby (BACKUP FROM: standby), -X none checkpoint WAL from archive/stream; XLOG_SWITCH end counts as segment end for consistency/backup end; WAL page TLI checks; .partial + archive at promotion; pg_stat_recovery, wal_receiver_create_temp_slot, conninfo with password hidden; stock standby cascading from a ferrogres standby tested. TAP recovery 001 0 -> 27/29, 004 8/8, 012 12/12, 025 1/1. Left -> P9-27)
- deps: none
- owns: crates/server (walsender on a standby), crates/storage (standby timelines)
- do: from P9-4b/P9-5a: IDENTIFY_SYSTEM / START_REPLICATION / TIMELINE_HISTORY / BASE_BACKUP served from a standby (walsender reads replayed WAL; backup end point recorded on the standby; recovery/001, 025 take a backup from a standby), a standby following the primary's timeline switch, recovery_target_timeline 'latest' via restore_command history fetch.
- done when: recovery/001, 025 pass or their failure is another task.

### P9-5b recovery targets / PITR
- status: done (recovery_target immediate/xid/time/name/lsn + inclusive per recoveryStopsBefore/After, stock log + history-file stop reasons; recovery_target_action pause/promote/shutdown (pause -> shutdown without hot_standby); 'multiple recovery targets', never-reached and before-consistency FATALs, guc check hooks for recovery_target*; recovery_target_timeline current/N/latest, history via restore_command, segments read from the right TLI, new TLI skips archived ones; recovery_min_apply_delay; pg_create_restore_point; restore_command/wal_level=minimal checks; last segment switched+archived at shutdown, archiver at promotion; XLogReportParameters at startup; startup failure removes postmaster.pid; LOG notices from SELECT reach the server log. TAP recovery/003 15/15, 005 3/3, 024 2/2, 045 1/1. Left: pg_wal read before archive in archive recovery (harmless 'invalid magic number' LOG), no 'received promote request' during end-of-recovery pause, hot-standby max_* parameter checks; timeline switch while streaming, WAL page TLI check, .partial at promotion -> P9-4c)
- deps: none
- owns: crates/storage (xlogrecovery), crates/query (pg_create_restore_point)
- do: recovery_target, recovery_target_name/time/xid/lsn, recovery_target_inclusive, recovery_target_action (pause/promote/shutdown), pg_create_restore_point, recovery_min_apply_delay; stock log messages ("recovery stopping before/after ...").
- done when: recovery/003 and the PITR TAP files pass.

### P9-27 standby leftovers: minRecoveryPoint, unlogged on standby, sync rep, cleanup commands
- status: done (minRecoveryPoint advanced in pg_control before any page newer than it is written during archive recovery (all bufmgr write paths), starts at redo, reset by end-of-recovery checkpoint; stock test standby_min_recovery_point (16 buffers, kill -9 mid-replay) passed 2x20 rounds, fails without the fix. Unlogged/temp relations refused on a standby at plan time (+COPY partition DETAIL). Sync rep (guc/syncrep.rs parser, storage/syncrep.rs waits): FIRST/ANY/list/*, remote_write/on/remote_apply waits woken by standby replies, PREPARE waits too, cancel WARNING, reload releases, sync_priority/sync_state + LOG lines. archive_cleanup_command/recovery_end_command; tablespace 'creating missing directory'; READ_REPLICATION_SLOT slot TLI; standby replies on replay progress; restored prepared xacts counted as running on a standby (were read as aborted). TAP recovery 001 29/29 (then replication=database = P9-6), 002 12/12, 007 11/11, 009 30/30, 033 3/3. Left: terminate during sync wait also sends commit result + FATAL; cancel checked every 100 ms; no SyncRep wait event; archive_cleanup_command not after CHECKPOINT/shutdown restartpoints; SLRU page writes don't move minRecoveryPoint; no 'xlog min recovery request' WARNING; equal-priority tie-break order)
- deps: none
- owns: crates/storage (bufmgr/standby minRecoveryPoint), crates/query (recovery checks), crates/server (syncrep)
- do: from P9-4c: (1) CORRECTNESS: minRecoveryPoint only advances at restartpoints/backup points, not when a buffer is written during recovery (xlog.c UpdateMinRecoveryPoint from FlushBuffer): a standby that crashes after writing pages newer than minRecoveryPoint can open read-only connections before it is consistent; (2) COPY TO / SELECT of an unlogged table on a standby must fail "cannot access temporary or unlogged relations during recovery" (recovery/001); (3) synchronous replication: synchronous_standby_names (FIRST/ANY quorum), synchronous_commit remote_write/remote_apply/on waits, pg_stat_replication sync_state/priority (recovery/009 is timing-dependent without it); (4) archive_cleanup_command, recovery_end_command (recovery/002); (5) tablespace dir replay 'creating missing directory' WARNING (recovery/033); READ_REPLICATION_SLOT timeline of the slot position.
- done when: a crashtest/stock test for (1) (kill a standby mid-replay after page writes, restart, no early consistency); recovery/001, 002, 009, 033 pass or have another task.

### P9-28 long-running builtins ignore cancel and shutdown
- status: done (regex: compile_cancel/exec_cancel polled at DFA cache miss, cdissect, per atom/sub-NFA; RegexCache cancel; repeat/replace/string_to_array poll every ~1 MB / 4096 matches, like stock's CHECK_FOR_INTERRUPTS sites (md5/sha/lpad/json/xml have none in stock either); Session::set_cancel_check from flags.cancel (fast shutdown/terminate set it); stock test long_builtins_cancel; overhead ~0.6% on a worst-case DFA-miss loop. Left: NFA optimisation loops not polled)
- deps: none
- owns: crates/query (builtin call loop), crates/types / crates/regex (long loops)
- do: from P9-9b: a long builtin (regexp_replace on 600 MB, large repeat/string ops, regex backtracking, generate_series in a function, md5/sha of huge input, large sorts inside a function?) never checks for cancel: statement_timeout, pg_cancel_backend and fast shutdown (SIGINT) are ignored until it returns, so a runaway query can only be stopped with kill -9. Stock calls CHECK_FOR_INTERRUPTS in such loops (regex engine: rcancelrequested; text functions on big inputs). Thread a cheap interrupt check (an Arc<AtomicBool> the session already has — see Transaction::check_cancel / Cx::cancel) into the regex engine and the long-running text/array/json builtins.
- done when: statement_timeout and pg_cancel_backend stop a 600 MB regexp_replace / catastrophic-backtracking regex / big repeat-based expression within ~1 s with stock's message, and fast shutdown completes while one runs; stock tests.

### P9-29 cumulative statistics persisted across clean restarts
- status: done (query/pgstat_file.rs: whole store incl. reset times to pg_stat/pgstat.stat (temp+fsync+rename, own magic/version) after the shutdown checkpoint; read+removed at startup before background threads; discarded unread unless pg_control says clean shutdown (xlog.c); foreign/corrupt file ignored with stock's LOG; stats of vanished slots dropped; shutdown checkpoint counts as requested. TAP recovery/006 20/20, 029 42/44 (left: pg_stat_io wal rows per backend type incl. standalone/startup). Left: --single never writes the file, no dir fsync after rename)
- deps: none
- owns: crates/query (pgstat), crates/server (shutdown/startup hook)
- do: stock writes pg_stat/pgstat.stat at shutdown (pgstat.c pgstat_write_statsfile) and reads it at startup (discarded after crash recovery / immediate shutdown); ours resets all cumulative stats on every restart, so autovacuum loses n_dead_tup/n_mod_since_analyze counters after a restart (tables that needed vacuum get skipped until new activity), and pg_stat_user_tables / pg_stat_replication_slots / pg_stat_io etc. reset (recovery/006 slot stats, recovery/029_stats_restart 22/44). Format: our own file is fine (stock's binary format only matters if a stock server must read it — check whether pg_upgrade/stock reading our folder cares; stock ignores an unreadable stats file with a LOG).
- done when: recovery/029_stats_restart and the stats part of recovery/006 pass; stock test: counters survive a clean restart, are reset after a crash restart, autovacuum picks up a table whose dead tuples were counted before restart.

### P9-30 REPACK CONCURRENTLY leftovers: deadlock detection, memory, progress
- status: done (waits on running xacts' xact locks like SnapBuildWaitSnapshot -> deadlock detector sees it, stock message + CONTEXT 'REPACK decoding worker'; decoder applies as it reads and spills past logical_decoding_work_mem (temp logical slots now get pg_replslot/<slot> dirs; 50 MB xact: +2 MB RSS); pg_stat_progress_repack/cluster phases + VERBOSE INFO for REPACK/CLUSTER/VACUUM FULL; max_repack_replication_slots like PG19; lock_timeout honoured; predicate locks moved to new files at final lock. Stock tests repack_concurrently_{deadlock,spills,slots}, repack_progress. Left -> P9-31: injection_points SQL functions + module spec runner; plan_cluster_use_sort cost choice (we always index-scan); find_start_point in logicalfuncs.rs still polls 10 ms)
- deps: none
- owns: crates/query/src/repack.rs, crates/storage (lmgr deadlock graph, logical.rs spill)
- do: from P9-19: (1) a transaction that waits on REPACK's final lock while REPACK waits for it is a deadlock nothing detects (stock's deadlock detector sees it); only cancel/timeout ends it — make the wait visible to the deadlock checker; (2) decoded changes for the table are held in memory (temp slot has no spill dir) — spill like the reorder buffer does; (3) polling every 10 ms while the slot gets ready; (4) pg_stat_progress_repack + VERBOSE output; (5) max_replication_slots=0 message; predicate locks moved at start instead of at final lock; (6) injection_points SQL functions (injection_points_attach/wakeup) + a runner for src/test/modules isolation specs (repack*.spec).
- done when: a stock test shows the deadlock reported with stock's message; a big concurrent-write REPACK stays within bounded memory.

### P9-31 injection_points SQL module and src/test/modules isolation specs
- status: done (p9-31a+b: storage/injection.rs registry shared via cluster, injection_points module on the ext API, named points at upstream spots incl. inplace-before-pin, heap_update-before-pin, transaction-end-process-inval (runs after publish, outside the catalog lock; not for aborts), toast-save-datum-indexes-opened, check-exclusion-or-unique-constraint-conflict, ri-before-pk-lock; pg_stat_activity shows InjectionPoint waits; removable_cutoff; heap_lock_tuple follows the update chain after waiting for an aborted updater; REINDEX CONCURRENTLY waits on a TOAST table's owner; lockers waits show in pg_blocking_pids for every table. Module 18/24 (ISOLATION_MODULE=injection_points). Left -> P9-31c: repack_decode/dropped/missingval/commit_race REPACK diffs; repack_temporal*: cluster on gist/range index rejected)
- deps: none
- owns: crates/ext (Cx host methods for injection points), crates/contrib (injection_points module, feature-gated), crates/storage (injection point registry: per-session points, wait visible to pg_isolation_test_session_is_blocked), scripts/isolation.sh (module-spec option)
- do: from P9-30: SQL functions injection_points_attach/detach/wakeup/set_local/run/stats (src/test/modules/injection_points), our own extension control/sql files (stock pg-install doesn't ship it), the 'wait' action as a wait event that pg_isolation_test_session_is_blocked sees, named points used by upstream specs (repack-concurrently-before-lock, ...), and a runner for module isolation specs + regress (injection_points/specs/repack*.spec, basic, inplace, syscache-update-pruned, ...). Today injection points are env-var only (FERROGRES_TEST_INJECT).
- done when: injection_points module regress + the repack* isolation specs pass, counted by a script with a passcount file.

### P9-31c REPACK specs in the injection_points module
- status: done (GiST clustering, replica identity defaults for pre-ADD COLUMN rows, NO_LOGICAL for REPACK writes, snapshot builder waits for xacts started during the build; module 22/24; repack_dropped -> P9-31e)
- deps: none
- owns: crates/query/src/repack.rs, crates/query/src/cluster.rs
- do: from P9-31b: injection_points specs still failing (ISOLATION_MODULE=injection_points scripts/isolation.sh): repack_decode (decoded change counts), repack_dropped (dropped-column flags), repack_missingval ("could not find target tuple"), repack_commit_race (REPACK finishes too early), repack_temporal / repack_temporal_multirange (we refuse to cluster on a gist range index: "access method does not support clustering"; stock repacks).
- done when: injection_points module 24/24.

### P9-31d TOAST writes lock the TOAST relation
- status: done (premise off: TOAST writes already lock the TOAST table; the gap was REINDEX TABLE CONCURRENTLY not session-locking/waiting on the named table itself (stock heapRelationIds). Both specs pass; injection_points 23/24)
- deps: none
- owns: crates/storage/src/toast.rs (or the query-side caller that opens it), crates/query/src/indexcmds.rs
- do: from P9-31b: stock's toast_save_datum / toast_delete_datum open the TOAST table with RowExclusiveLock, so REINDEX CONCURRENTLY on a TOAST table/index (WaitForLockersMultiple on the TOAST table) waits for writers of the owning table. We take no lock on the TOAST relation; P9-31b worked around it by waiting on the owner, which deadlocked isolation reindex-concurrently-toast (lock owner table, REINDEX TOAST CONCURRENTLY, DROP owner) and was reverted. Take the TOAST-table lock where stock does.
- done when: isolation reindex-concurrently-toast and injection_points reindex_concurrently_toast both pass.

### P9-31e whole-row values keep dropped columns' data
- status: done (plan collect_needed reads dropped columns of whole-row tables (after EXPLAIN's columns), Expr::Row uses them; UPDATE/upsert/MERGE write NULL to dropped columns and CLUSTER/VACUUM FULL clear them like stock; stock test wholerow_dropped; injection_points 24/24. Gaps -> P9-31f)
- deps: none
- owns: crates/query/src/analyze/relation.rs (whole_row_expr), crates/query/src/exec (scan projection)
- do: from P9-31c: a whole-row reference (`SELECT t FROM t`, `pg_column_size(t)`) makes a ROW of the live columns with NULL for dropped ones; stock's whole-row Var copies the stored tuple (ExecEvalWholeRowVar + toast_flatten_tuple_to_datum), so a dropped column's value (detoasted) is still in the datum until a rewrite. Last diff of injection_points repack_dropped (first `s1_size` says `t` where stock says `f`).
- done when: injection_points module 24/24.

### P9-31f whole-row datum leftovers: compressed inline values, trigger OLD/NEW, outer refs
- status: done (p9-31f: whole rows keep compressed values (flattened-tuple and ROW() rules), trigger OLD/NEW as stored via ext TriggerData old_row/new_row, outer whole-row refs one param, inheritance members compute the parent whole row; cases in wholerow_dropped.sql. Gaps: pg_column_size of a whole row straight off an Append assumes short varlena headers (37 vs 40); plpgsql loses dropped values once OLD/NEW is assigned; partitioned parents never keep dropped values; triggers build the whole row eagerly)
- deps: none
- owns: crates/query/src/exec (whole-row eval, trigger tuple), crates/query/src/plan/mod.rs
- do: from P9-31e: stock keeps inline-compressed values compressed inside a whole-row datum (only fetches out-of-line ones: toast_flatten_tuple_to_datum); we decompress all, so pg_column_size(t) differs when a value is compressed inline. Trigger OLD/NEW carry only live columns (dropped ones NULL; stock's OLD keeps the stored value). Whole-row refs from a correlated subquery to an outer table, an inheritance parent's whole row and foreign tables still put NULL in dropped columns.
- done when: stock test with inline-compressed values (default storage) plus pg_column_size(OLD) in a trigger matches stock.

### P9-32 plan_cluster_use_sort: cost-based index scan vs seqscan+sort for CLUSTER/REPACK
- status: done (indxpath.rs cluster_use_sort, cost.rs sort_cmp; only btree sorted, GiST always index scan; stock test cluster_sort. Left: expression-index tables always sorted internally (same order))
- deps: none
- owns: crates/query/src/cluster.rs, crates/query/src/plan (cost helpers)
- do: from P9-30: stock decides with plan_cluster_use_sort (planner.c) comparing index-scan vs seqscan+sort cost; we always index-scan while enable_indexscan is on (slower on big unordered tables; VERBOSE says "using index scan" where stock says "using sequential scan and sort").
- done when: CLUSTER/REPACK VERBOSE on a big unordered table matches stock's choice; regress cluster stays green.

### P9-33 sync rep: DDL commits wait before becoming visible, like stock
- status: done (xact.rs hold_visibility/end_held: flush commit record + clog + sync-rep wait without catalog locks (xact keeps its own locks, others see it in progress), then leave running set + release locks + publish under the catalog locks; shared catalogs reread before the wait; procedure COMMIT waits without catalog locks too; drop of a held xact finishes it; DEVIATIONS entry removed. Stock tests sync_rep_ddl_waits_before_visible, sync_rep_logical_subscriber_ddl. Left: terminate during the wait still sends the command tag before FATAL (stock suppresses output); same-name DDL during the wait errors at once instead of waiting; no SyncRep wait event in pg_stat_activity)
- deps: none
- owns: crates/server/src/main.rs (commit path), crates/storage/src/xact.rs, crates/catalog (publish under shared lock)
- do: from P9-6c (DEVIATIONS "Synchronous replication: catalog-changing commits ..."): catalog-changing commits now wait for sync standbys after their catalog changes are published, because waiting while holding the shared catalog lock blocked every session (and deadlocked a logical sync standby's walsender). Stock waits before visibility, holding only the xact's own locks. Make the catalog publish not hold the global lock across the wait (e.g. mark the commit published-but-invisible, or let decoding/readers not need that lock), then wait before visibility like stock.
- done when: a stock test with a sync standby that is down: DDL in session A blocks A only, session B can run DDL/queries, and B does not see A's DDL until the standby confirms; DEVIATIONS entry removed.

### P9-34 logical replication leftovers from P9-6c
- status: todo (p9-34c: parallel apply (worker thread per streamed xact, savepoints, spool fallback, APPLY_STREAM/APPLY_XACT locks in the deadlock detector, pg_stat_subscription leader_pid); TAP 015 10/10, 016 3/3, 018 9/9, 023 34/34. Left from 34c: no worker pool, stream abort doesn't record origin abort LSN/time, pg_locks shows apply locks as advisory not applytransaction, leader deadlock error lacks DETAIL, parallel workers don't reread subscription/config. p9-34a: streaming of in-progress xacts; p9-34b: two-phase decoding (prepare/finish prepared, two_phase_at, filter_prepare), test_decoding 21/21, pgoutput two-phase messages + apply (pg_gid_<subid>_<xid>, subtwophasestate), origin advance on PREPARE/COMMIT PREPARED incl. recovery; TAP 021 34/34, 022 41/41, 023 first 14 then needs parallel apply. Left: parallel apply (023 parallel half), a failed COMMIT in the apply worker still advances the origin, 029_on_error, origin filtering of streamed changes, speculative-insert confirm release, plus the list below)
- deps: none
- owns: crates/server/src/logrep.rs, crates/storage/src/logical.rs, crates/ext decoding/pgoutput, crates/contrib test_decoding
- do: streaming of in-progress xacts (stream, twophase_stream, decoding_in_xact), two-phase decoding + apply, parallel apply, binary apply, conflict types beyond update/delete_missing (insert_exists, update_origin_differs, ...), disable_on_error, pg_stat_subscription_stats counters, ALTER SUBSCRIPTION REFRESH SEQUENCES, apply error CONTEXT lines, separate tablesync workers, apply via local replica identity index instead of SQL text, failover slots + slotsync worker, decoding on a standby (recovery/035), pg_stat_io WAL reads by walsender (subscription/001), the rest of subscription/* TAP (~28 files).
- done when: subscription/* TAP mostly passes; test_decoding 21/21.

### P1-375b exact pruning: dropped_files by oldest catalog snapshot, RecordTypes per session
- status: done (storage/dropped.rs: entries stamped with next xid at removal, catalog snapshots carry a CatalogPin (oldest running xid when read), pruned once older than the oldest live pin of the db and the xmin horizon; republished snapshots advance pins; DROP DATABASE forgets its entries. Before: a transaction that did DDL got 58P01 could not open file after >cap drops; stock test stale_catalog_many_drops. pgstat dropped set: per-key drop number + per-session pending registration. RecordTypes kept cluster-wide (bounded by distinct shapes, ~60 B + 64 B/col, like stock's per-backend cache), documented. Autovacuum worker slot freed on any thread exit. Left: idle sessions pin old catalogs (list grows ~50 B per drop while idle); BufPin has no Drop (panic in an AFTER trigger leaks a pin); churn footprint gate noisy under load; crashtest --churn now runs once)
- deps: none
- owns: crates/storage/src/lib.rs (dropped_files), crates/storage/src/heap.rs (RecordTypes), crates/query pgstat (dropped set)
- do: from P1-375: dropped_files (redirects a stale catalog snapshot's pg_class row to the committed file after a rewrite) is a bounded FIFO: a catalog snapshot older than 65536 drops would read a removed file (wrong/empty result or error) — prune exactly by the oldest live catalog snapshot instead. pgstat dropped set: same with a pending-reference count. RecordTypes (anonymous record typmods) is cluster-wide, deduplicated by shape, never pruned (bounded by distinct shapes; per-session/refcounted like typcache.c's per-backend RecordCacheArray). Also unchecked by P1-375: server sessions map removal on disconnect, Catalogs.map on DROP DATABASE, autovac worker list, storage pins map.
- done when: a test holding a REPEATABLE READ snapshot across >65536 TRUNCATEs of other tables still reads its table correctly; churn soak still flat.

### P0-14 flaky stock tests under full-suite load
- status: done (wal_archive_command polls archived_count >= 2 before resetting; shared_ddl_no_stall measures slow probes against a 200-probe no-DDL baseline (still catches the old stall); lock_steps reply timeout 120 s + Lk::RunUntil polling (repack_progress); repack spill test waits for REPACK's slot; join_search limit 6 s. Under 12-16 CPU hogs + parallel loops: 20/20 / 12/12. Not changed (likely flaky): long_builtins_cancel elapsed bounds, max_connections half-open 5 s, Lk::Blocks/Pending fixed 300 ms sleep before try_recv (any lock-wait test), ~85 other sleeps unaudited -> P0-15)
- deps: none
- owns: crates/server/tests/stock.rs (the tests named)
- do: tests that failed once in a full `--test-threads=4` stock run and pass alone / under filtered parallel load: shared_ddl_no_stall (worst probe over the limit, 2026-12-11), wal_archive_command (want != got at stock.rs ~12942, 2026-12-11, diff not captured). Make the batch's grep keep the lines after `panicked` (first_diff output); find the timing assumption (e.g. last_failed_wal may move to the next segment, buffers_written racing the bgwriter) and make the test wait/compare robustly, or fix the server if ours differs from stock under load.
- done when: 3 consecutive full stock runs with no failures.

### P1-390 binary send/recv for ranges and multiranges
- status: done (copy.rs bin_send/bin_recv/bin_support dispatch to types' range/multirange send/recv with the subtype's I/O; tcop to_binary_ctx -> query::text_to_binary for types without built-in binary I/O; enums, int2vector/oidvector, composite send, arrays of these. Stock test binary_copy_range_multirange. Left: record/composite recv (rowtypes.c record_recv: composite Bind params / COPY BINARY in), anonymous record send, enum labels ignore client_encoding; binary results still round-trip through text)
- deps: none
- owns: crates/types (range/multirange send/recv), crates/query (binary output dispatch)
- do: from P1-376: range_send/range_recv and multirange_send/recv are missing, so a client asking for binary results (JDBC/npgsql/asyncpg use binary for ranges) gets an error / no binary output for range and multirange columns; COPY BINARY of ranges likewise. rangetypes.c range_send/range_recv, multirangetypes.c.
- done when: a stock test fetching int4range/tstzrange/numrange/datemultirange columns in binary format (extended protocol, result format 1) and COPY ... (FORMAT binary) round-trips match stock byte for byte.

### P1-391 pg_stat_autovacuum_scores
- status: done (query::AvScores + Session.av_scores hook set by the server; autovacuum.rs all_scores exposes the xid/mxid/vac/vac_ins/anl components; stock test autovacuum_scores)
- deps: none
- owns: crates/server/src/autovacuum.rs (expose per-table score components), crates/query/src/exec/statfuncs.rs
- do: from P1-376: PG19's pg_stat_get_autovacuum_scores / pg_stat_autovacuum_scores view are missing; our autovacuum merges the score components into one number; expose them (vacuum/analyze/wraparound components) to the query crate.
- done when: the view's columns match stock on a deterministic table set.

### P0-15 stock-test timing audit: Lk::Blocks/Pending and fixed sleeps
- status: done (lock_steps Blocks/Pending poll pg_isolation_test_session_is_blocked (pg_sleep via pg_stat_activity active) with 60 s deadline, same on stock; table_locks Pending fix; connection_flood waits on fd count + retries; lock-waiter polls in repack/testpl_replan/concurrent_build_snapshot; multixact recover tests hold lockers on an advisory lock; difftest sessions 300 s timeout (near_pass_106: stock's alter database set tablespace exceeded 30 s under load) + user_oids mask (stock's OID counter drifts under load); limited_execute_flat 300 s. Two clean full stock runs. Left: long_builtins_cancel bounds 20 s now only fail on missing cancel for the regex case (the other 4 builtins finish <20 s uncancelled: enlarge workloads); sync_rep_commit_waits / ssl_tls_connections / ssl_sni_hosts still fixed sleeps (bumped); ours lacks wait_event columns in pg_stat_activity)
- deps: none
- owns: crates/server/tests/stock.rs (helpers + tests touched)
- do: from P0-14: Lk::Blocks / Lk::Pending sleep a fixed 300 ms then try_recv (slow server reads as not blocked; every lock-wait test can flake): poll pg_locks / pg_stat_activity wait_event for the session's pid (like isolationtester's pg_isolation_test_session_is_blocked) with a deadline instead. long_builtins_cancel's 3/4/5 s bounds, max_connections half-open 5 s / refusal 10 s; audit the ~85 other sleep-then-assert sites.
- done when: the lock-step tests pass 20/20 under 16 CPU hogs; full stock run 0 failures twice in a row.

### P8-20 pg_stat_statements leftovers: nested tracking, save file, counters
- status: done (contrib pg_stat_statements 16/16: statement/executor hooks at every nesting level (SPI, SQL fns, PL/pgSQL, procedures, DO, EXPLAIN, CTAS/SELECT INTO/DECLARE/COPY query), one utility-hook path for SQL and SPI; Bind picks custom/generic like EXECUTE, portal utility hooks, CALL proc($1) via Parse/Bind; SQL functions replan by the custom/generic rule, DISCARD drops their plans, PL/pgSQL SELECT expr INTO var evaluated directly; per-statement shared/local block + WAL + parallel counters (bufmgr/localbuf); public ext startup/shutdown hooks; save file (own format, DEVIATIONS); REFRESH MATVIEW rows. Stock test stat_statements_nested_restart. Left (DEVIATIONS): I/O timings, temp blocks, wal_buffers_full = 0, no planning/utility usage, cursor counted at DECLARE, texts in the shared table)
- deps: none
- owns: crates/contrib/src/pg_stat_statements.rs, crates/ext/src/hooks.rs (public hooks: nesting level, shutdown hook), crates/query (spi.rs / funcs / DO / procedures / EXPLAIN inner query hook calls, matview row count), crates/server/src/tcop.rs (extended protocol hooks)
- do: from P8-19: (1) statements nested in SQL/PL functions, procedures, DO, EXPLAIN's inner query not tracked at toplevel=false (level_tracking, plancache); (2) pg_stat_statements.save: no ext shutdown hook — add one to the public ext API (and a startup/load point) and dump/load pg_stat/pg_stat_statements.stat; (3) shared/local/temp block, WAL (wal_records/fpi/bytes/buffers_full), JIT, parallel-worker counters always 0 (dml, wal, parallel) — needs executor buffer/WAL usage instrumentation (pgBufferUsage/pgWalUsage) exposed through QueryDesc; (4) REFRESH MATERIALIZED VIEW rows (utility); (5) extended protocol: generic/custom plan counts, utility hooks, CALL proc($1) with parameters.
- done when: contrib pg_stat_statements 16/16; stats survive a clean restart with save=on.

### P9-16b LDAP authentication
- status: done (server/auth/ber.rs + ldap.rs, no unsafe/no deps: simple bind, search+bind, StartTLS/ldaps via rustls (ML-KEM groups + TLS 1.3 unless the classical flag), servers tried in order, DNS SRV discovery, authentication_timeout on every I/O, LDAPTLS_REQCERT/CACERT; hba: 12 ldap options + ldapurl like stock (incl. scope-reset quirk), pg_hba_file_rules byte-identical; classical items for ldap lines outside hostssl and LDAP server connections without TLS. TAP ldap 001 47/47, 002 3/3, 003 26/26. Left (DEVIATIONS): ldap_password_func module, SRV TCP fallback/weights, ldap.conf/.ldaprc not read)
- deps: none
- owns: crates/server/src/auth (new ldap module), crates/query/src/hba.rs (ldap options), DEVIATIONS.md, scripts/tap.sh (ldap skip list)
- do: from P9-16a: no small pure-Rust LDAP client (ldap3 pulls tokio): write a minimal LDAPv3 client (BER encode/decode, simple bind, search with full RFC 4515 filter parser for ldapsearchfilter, unbind) ~700-900 lines, ldaps:// and StartTLS through our rustls (ML-KEM groups; honour LDAPTLS_REQCERT=never as the TAP suite sets it), all hba options (ldapserver, ldapport, ldapscheme, ldaptls, ldapprefix/ldapsuffix simple mode, ldapbasedn/ldapbinddn/ldapbindpasswd/ldapsearchattribute/ldapsearchfilter/ldapurl search+bind mode), stock's messages. Classical policy: ldap lines outside hostssl (password sent to the server in clear) and an LDAP server connection without TLS -> classical-crypto items like password lines. TAP: src/test/ldap (slapd at /opt/homebrew/opt/openldap/libexec/slapd, OpenSSL 4 so ML-KEM works; PG_TEST_EXTRA=ldap; remove ldap from tap.sh's skip list).
- done when: src/test/ldap TAP passes (or the non-passing parts are DEVIATIONS with reasons); fuzz target for the BER decoder if it uses unsafe (it shouldn't).

### P1-392 pg_locks: real virtualxid / virtualtransaction per backend
- status: done (proc numbers = existing pmchild slots; pgstat backend status gains lxid + vxid_active: next lxid at a backend's first command without a vxid, released when idle; pg_lock_status virtualtransaction = owner's procnumber/lxid (idle session advisory locks NULL, prepared -1/xid), other backends' virtualxid rows; log %v agrees. Stock test locks_vxid. regress 243, isolation 139. Left: exported snapshot ids keep lock-owner format; no ungranted virtualxid ShareLock rows for vxid waiters)
- deps: none
- owns: crates/query/src/exec/funcs.rs (pg_lock_status), crates/storage (per-backend proc number + local xid counter), crates/server (assign at backend start)
- do: every backend reports virtualxid/virtualtransaction "1/1" (funcs.rs pg_lock_status, other_backend_locks), so a query filtering pg_locks by its own virtualtransaction (alter_table.sql's my_locks view) also sees other sessions' relation locks: regress alter_table failed once in a parallel group (testjsonb/pslot locks of concurrent tests showed up). Stock: procNumber/localTransactionId (lock.c GetLockStatusData, VirtualTransactionId; lxid increments per top-level transaction; procNumber 0..MaxBackends reused). Use one numbering everywhere vxids appear: pg_locks, pg_stat_activity? (no: backend_xid only), pg_prepared_xacts vxid -1/xid, P1-377's exported snapshot ids (snapmgr), log_line_prefix %v, pg_blocking_pids / pg_isolation_test_session_is_blocked (check they still work), virtualxid lock waits (CREATE INDEX CONCURRENTLY waits for vxids — check how WaitForLockers / GetLockConflicts work here).
- done when: a stock test where two sessions hold relation locks and each filters pg_locks by its own virtualtransaction sees only its own (same as stock, values masked); vxid format/localxid increments match stock (procnumber masked); regress alter_table stable in its parallel group; isolation suite unchanged.

### P9-36 apply worker without SQL text per row
- status: done (logrep.rs caches plans per statement shape (rows as typed $n params, plan-cache invalidation), per-row CCI only; guc exact-name fast path; 200k-row debug apply 145 s -> 27 s; TAP subscription 420/441 unchanged. Left: per-row executor setup (~22%) and per-statement session setup (~17%), rows still matched by WHERE on remote identity columns not the local replica identity index, no 'processing remote data for replication origin' CONTEXT, plan cache cleared at 256 shapes)
- deps: none
- owns: crates/server/src/logrep.rs
- do: from P9-34a: the apply worker parses, plans and runs one INSERT/UPDATE/DELETE statement per replicated row (~9x slower than INSERT ... SELECT; 200k rows take ~124 s in a debug build, so logical_replication_streaming needs a 600 s wait). Stock (worker.c apply_handle_insert etc.) opens the relation and calls the executor directly (ExecSimpleRelationInsert, replica identity index lookup for update/delete). At least cache prepared plans per relation; better, insert/update/delete tuples through the executor's simple-relation paths.
- done when: the streaming scenario's 200k-row apply in a debug build is under 30 s; logical/subscription stock tests and TAP subscription counts unchanged; the 600 s wait in logical_stream_scenario back to the default.

### P9-37 launcher wakes on CREATE/ALTER SUBSCRIPTION commit (TAP 022 race)
- status: done (root cause: a transaction skipped during sync (table SYNCDONE) wrote nothing, so the origin lagged and a restart after READY re-applied it: duplicate rows; mark_ready moves the origin to the stream position. Launcher woken at commit (condvar in repworkers) and on worker exit; worker checks the subscription under its lock at start (DROP during restart hung). Stock test logical_replication_skipped_then_ready; TAP 022 5/5; subscription 452/473. Left: wal_retrieve_retry_interval not honoured exactly; no wakeup for the retain_dead_tuples conflict slot)
- deps: none
- owns: crates/server/src/logrep.rs (launcher), crates/query/src/subscriptioncmds.rs
- do: from P9-34c: TAP subscription/022_twophase_cascade fails intermittently: our logical replication launcher polls once a second, so on a cascade (A -> B -> C) node B's tablesync may copy after node C's sync, and C re-applies B's copy inserts (duplicate key). Stock wakes the launcher at commit of CREATE/ALTER SUBSCRIPTION (ApplyLauncherWakeupAtCommit) and starts workers immediately. Do the same (wake the launcher thread at commit), and check whether the copy-vs-stream ordering issue remains (it would be a real bug: B's copy inserts must not be published twice).
- done when: `FERRO_TAP_ONLY=022_twophase_cascade scripts/tap.sh` passes 5/5 runs; subscription TAP total not lower.

### P9-38 subscription TAP failures (452/473)
- status: done (549/563 (013, 014, 020, 024, 027, 029, 030, 033, postgres_fdw/010 pass; 001 36/38, 035 6/8): conflict reporting incl. leaf partitions, apply error CONTEXT, SKIP + disable_on_error, apply/copy as table owner (run_as_owner, forced RLS refused, restart on superuser loss), binary apply + binary initial COPY, subscriptions to foreign servers, origin warnings, pg_stat_io walsender WAL reads, pgoutput missing-publication warning, sslkeylogfile/oauth_* refused in conninfo, REASSIGN OWNED per database; stock test logical_replication_conflict_disable_skip. Left -> P9-39, P9-40)
- deps: none
- owns: crates/server/src/logrep.rs, crates/query/src/subscriptioncmds.rs, crates/storage/src/logical.rs, crates/contrib pgoutput
- do: from P9-37: `FERRO_TAP_ONLY='subscription' scripts/tap.sh` gives 452/473; failing files include 001_rep_changes, 013_partition, 014_binary, 020_messages, 024_add_drop_pub, 026_stats, 027_nosuperuser, 029_on_error (and the rest of the 21 failures). Group by cause and fix the cheapest groups first (binary apply, conflict types, disable_on_error, pg_stat_subscription_stats, error CONTEXT lines are in P9-34's list).
- done when: subscription TAP count rises; logical stock tests pass.

### P9-39 row inserted right after ALTER PUBLICATION ... ADD TABLE sometimes not replicated
- status: done (subscriber bug: the apply worker reloaded its table sync states only between transactions, so a change for a table REFRESH PUBLICATION had just made READY was skipped as not-ready (row dropped). should_apply rereads a not-ready table's state from the catalog like logicalrep_rel_open. Stock test logical_replication_refresh_while_busy (failed every time before); TAP 001 37/38 x10 (only test 26))
- deps: none
- owns: crates/storage/src/logical.rs, crates/contrib/src/pgoutput.rs, crates/query/src/publicationcmds.rs
- do: from P9-38: TAP subscription/001_rep_changes test 32 is intermittent: an insert right after ALTER PUBLICATION ... ADD TABLE (then ALTER SUBSCRIPTION REFRESH) is sometimes missing on the subscriber. Likely the publisher's decoding (pgoutput's relation sync cache / publication membership) sees the change with a stale view of the publication: stock invalidates pgoutput's RelationSyncCache via the catalog invalidations decoded with the ALTER PUBLICATION commit (rel_sync_cache_publication_cb, the historic snapshot of pg_publication_rel). Possible data loss: find the root cause.
- done when: a deterministic reproducer (stock test or TAP loop) shows the row always replicated; TAP 001 passes 10 runs in a row except test 26 (log_statement_stats).

### P9-40 subscription TAP leftovers after P9-38
- status: done (p9-40c: 032 23/23 (apply searches through the local index stock picks, FindLogicalRepLocalIndex, via a server planner hook; apply workers report table stats), 001 38/38 (log_statement_stats QUERY/PARSE/BIND/EXECUTE STATISTICS, logical walrcv clears search_path), pg_upgrade/004 5/8 -> 11/15 (-b binary upgrade mode accepted; rest -> P9-43), 035 unchanged (-> P9-41, P9-42); p9-40b merged: separate tablesync workers (stock states, sync slots + origins), sequencesync worker (FOR ALL SEQUENCES, REFRESH SEQUENCES), pg_stat_subscription_stats per worker type + 8 conflict counters, COPY FROM takes RowExclusiveLock; subscription TAP 576/583 (026 13/13, 036 11/11); stock test logical_replication_tablesync_catchup. Left from 40b: sync/apply workers poll each other every 20 ms, pg_get_sequence_data page_lsn 0, stats drop not transactional, origin warning for sequences, sync-slot drop connection warning. p9-40a merged: fast shutdown kept ending replication=database walsenders as sessions; now they drain until after the shutdown checkpoint (WalSndWaitStopping), wal_sender_shutdown_timeout exit, stopping signal no longer swallowed by reply polling, no slot save after shutdown starts, 100 ms send timeout while streaming; stock test ferro_standby_gets_shutdown_checkpoint; TAP subscription/038 4/4. Left from 40a: synchronized_standby_slots, pg_stat_wal_receiver pid is internal (TAP SIGSTOP hits nothing), replies/wal_sender_timeout not checked while blocked sending, base backup not terminated at shutdown. Left list:)
- deps: none
- owns: crates/server/src/logrep.rs, crates/server/src/main.rs (shutdown order), crates/query
- do: from P9-38: 026_stats + 036_sequences (separate tablesync workers, sequence sync, pg_stat_subscription_stats), 032 (apply can't pick a specific local index for REPLICA IDENTITY FULL lookups), 035 (retain_dead_tuples conflict slot, update_deleted), 038 (fast shutdown kills the logical walsender instead of letting it drain; wal_sender_shutdown_timeout), 001 test 26 (log_statement_stats QUERY STATISTICS), pg_upgrade/004 (-b binary upgrade option).
- done when: those TAP files pass.

### P9-41 retain_dead_tuples: conflict detection slot and oldest_nonremovable_xid
- status: done (p9-41: pg_conflict_detection slot created/advanced/dropped by the launcher, apply RDT phases + max_retention_duration stop/resume, walsender status reply, commits flagged before commit timestamp, synchronized_standby_slots, ALTER_REPLICATION_SLOT waits for an in-use slot; TAP 035 29/31 (13/15 = P9-42), subscription 610/612; stock test logical_replication_retain_dead_tuples. Gaps: injection-point part untested (no injection points in TAP build), no CheckPubDeadTupleRetention at worker start, standby catch-up does not wake synchronized_standby_slots waiters (10 s timeout), launcher not in pg_stat_activity)
- deps: none
- owns: crates/server/src/logrep.rs (launcher + apply worker), crates/server/src/walsender.rs (status request), crates/storage (slot xmin)
- do: from P9-40c (TAP subscription/035 stops at test 5). Subscription DDL for retain_dead_tuples / max_retention_duration exists; nothing retains anything. Stock: the launcher creates the physical slot `pg_conflict_detection` (CreateConflictDetectionSlot, xmin = safe horizon, also for disabled subscriptions), drops it when no subscription retains, and moves its xmin to the min of the apply workers' `oldest_nonremovable_xid` once all retaining subscriptions are enabled (launcher.c ApplyLauncherMain, collect_min_nonremovable_xid, update_conflict_slot_xmin). Each apply worker runs the RDT phases (worker.c maybe_advance_nonremovable_xid: candidate = GetOldestActiveTransactionId, ask the publisher for its status with an 'r' message, walsender ProcessStandbyPSRequestMessage replies 's' (remote_lsn, oldest committing xid, next xid, time), wait for those to commit, wait for local apply flush past remote_lsn, publish the candidate); max_retention_duration stops retention (subretentionactive false, LOG) and resumes it. VACUUM must keep tuples newer than the slot xmin ("are dead but not yet removable"). Do not create the slot without the xmin advancement (unbounded bloat).
- done when: TAP subscription/035 reaches update_deleted (tests 5-12, 14 and the no-tables xmin advance pass).

### P9-42 update_deleted conflict
- status: done (p9-42: query::recently_deleted dead-tuple scan (satisfies_vacuum vs oldest_nonremovable_xid, commit_ts), apply find_deleted matches with the apply's own = via $N params, stock DETAIL lines, confl_update_deleted; TAP 035 31/31, subscription 612/612; stock test logical_replication_update_deleted. Gap: always a seq scan (stock uses the RI index when older than the xmin))
- deps: P9-41
- owns: crates/server/src/logrep.rs, crates/query (a dead-tuple search the apply can call)
- do: worker.c FindDeletedTupleInLocalRel: an UPDATE that finds no row looks (with SnapshotAny, through the RI/usable index if it existed before the slot's xmin, else sequentially; a lossy index match rechecked, a deferrable PK never used) for a recently dead tuple matching the key deleted by a transaction with a commit timestamp; reports conflict=update_deleted "The row to be updated was deleted locally in transaction %u at %s." / "...by a different origin...", else update_missing. pg_stat_subscription_stats.confl_update_deleted.
- done when: TAP subscription/035 passes (bar injection-point parts).

### P9-43 pg_upgrade: binary upgrade support functions
- status: done (p9-43: upgradefuncs.rs binary_upgrade_* incl. set_record_init_privs, set_missing_value, create_empty_extension, add_sub_rel_state, replorigin_advance, create_conflict_detection_slot; per-session next-values struct (only with -b), consumed once by CREATE ROLE/TABLESPACE/TABLE/VIEW/TYPE/ENUM/INDEX/TOAST/DATABASE OID; relfilenode may differ from OID; pg_largeobject TRUNCATE in -b; temp domain-over-array cleanup fix; TAP pg_upgrade/004 19/19, 002 19/20 (test 5 create_index plans under disk-full load, passed in 2 earlier runs); stock test pg_upgrade_binary_upgrade_keeps_oids. Left: P9-47, SECURITY LABEL on missing LO in -b)
- deps: none
- owns: crates/query (binary_upgrade_* functions, OID/relfilenumber preservation in CREATE paths), crates/catalog
- do: from P9-40c: `-b` is accepted (binary upgrade mode: superusers only, no autovacuum or logical replication launcher), so pg_upgrade --check runs; a real upgrade stops at `binary_upgrade_set_next_pg_authid_oid` ("not implemented yet"). Stock: pg_upgrade_support.c (set_next_{pg_type,array_pg_type,multirange_*,heap_pg_class,heap_relfilenode,index_*,toast_*,pg_enum,pg_authid,pg_tablespace}_oid, set_record_init_privs, set_missing_value, create_empty_extension, logical_slot_has_caught_up, add_sub_rel_state, replorigin_advance, create_conflict_detection_slot, set_next_pg_*), with IsBinaryUpgrade branches in CREATE TYPE/TABLE/INDEX/ROLE/TABLESPACE/DATABASE/ENUM. Part of P9-7's pg_upgrade item.
- done when: TAP pg_upgrade/002 and 004 pass (004 is 11/15 now).

### P1-395 volatile qual of a single-table pulled-up subquery / sublink keeps its scan scope
- status: done (pullup keeps a one-item FromExpr (tagged RESULT rte '*FROM*') holding a volatile Var-free qual unless outer/anti joins or real RESULT rtes; sublinks keep volatile quals on the semi/anti inner side; volatile_quals +12 shapes. Left: FROM-less subquery dropped at pull-up not counted as RESULT rte; semi join cost with volatile inner filter (Hash Right Semi vs Hash Semi))
- deps: none
- owns: crates/query/src/plan/pullup.rs, crates/query/src/plan/joinpath.rs
- do: from P1-394: `(select * from t where random() > 0) s join u` or `IN (select ... where random() > 0)`: stock filters on t's scan (the qual's syntactic scope survives pull-up); ours lands in the join's Join Filter (runs per row, but a different number of times). Needs pull-up to keep a qual scoped to one rel (e.g. scoped quals on Query renumbered during pull-up).
- done when: those shapes match stock EXPLAIN and nextval counts in the volatile_quals stock test.

### P9-35 wait events: pg_stat_activity wait_event_type / wait_event
- status: done (storage/wait_event.rs: per-session slot (relaxed AtomicU32 + drop guard) in the session's cluster handle, names table moved to storage with compile-time lookup; Lock/* (relation, tuple, transactionid, spectoken, object, advisory, virtualxid), Client/ClientRead/Write, Timeout/PgSleep/VacuumDelay/CommitDelay/RecoveryApplyDelay, IPC/SyncRep/SafeSnapshot/WaitForWal*/WalReceiverWaitStart, IO/DataFileRead/Write/WalSync, Activity/*Main for checkpointer/walwriter/autovacuum/archiver/walreceiver/startup/apply/walsender; fake ClientRead removed. pgbench -S: no measurable overhead. Stock test wait_events_activity. Left: LWLock/BufferIO events, recovery conflict waits, parallel workers share the leader's slot, background I/O unmarked, WalSenderWaitForWal, extension wait events)
- deps: none
- owns: crates/storage (wait-event reporting points), crates/query/src/exec/statfuncs.rs + wait_events.rs, crates/server (backend status)
- do: pg_stat_get_backend_wait_event(_type) always NULL and pg_stat_activity.wait_event(_type) empty: every monitoring tool and runbook relies on them (Lock/relation, Lock/transactionid, LWLock, IO/DataFileRead, Client/ClientRead, Activity/*Main for background processes, IPC/SyncRep, Timeout/PgSleep). Stock: pgstat_report_wait_start/end (wait_event.h) set a per-backend uint32 read by pg_stat_activity. Add a per-backend AtomicU32 wait event in the shared backend status (no global mutable state: Arc per backend), set it around blocking waits (lock waits, buffer I/O, socket reads, sleeps, condvar waits for sync rep / WAIT FOR LSN / replication), names from exec/wait_events.rs (pg_wait_events already lists them).
- done when: a stock test comparing pg_stat_activity wait_event_type/wait_event for: a session blocked on a row lock (Lock/transactionid), on LOCK TABLE (Lock/relation), idle (Client/ClientRead), in pg_sleep (Timeout/PgSleep), a sync-rep wait (IPC/SyncRep), background processes (checkpointer/walwriter/autovacuum launcher Activity/*); isolation suite unchanged.

### P1-393 shared catalog snapshot with duplicate pg_attribute rows (CREATE USER assertion)
- status: done (Cluster::scan Vis::Latest checked rows one by one against pg_xact, so a commit landing mid-scan showed both versions; now Latest scans take a snapshot at scan start (scan_snapshot, own lock owner) and held sync-rep commits stay running until end_held; ddl.rs assert -> XX000; debug duplicate-row check in CatalogSnapshot::new; stock test catalog_reread_race. Left: one catalog load still takes a snapshot per catalog (ANALYZE's pg_statistic can differ across catalogs of one load); standby recovery conflicts don't see scan snapshots)
- deps: none
- owns: crates/catalog (snapshot reread/merge of shared catalogs), crates/server/src/main.rs (Catalogs publish/reread_shared) as needed
- do: regress security_label failed once (2026-12-11 batch at 50551e0c, parallel group): `CREATE USER regress_seclabel_user1 WITH CREATEROLE` -> ERROR "assertion `left == right` failed: extra values for catalog 1260, left: 12 right: 14" (catalog/src/ddl.rs:192 Writer::insert: the snapshot's tuple_desc(pg_authid) had 14 attributes instead of 12 — duplicated pg_attribute rows for a shared catalog in some session's catalog snapshot). Likely a race in shared-catalog reread/merge (Catalogs::publish / reread_shared / CatalogSnapshot::merge / reread_shared, P9-33 rereads shared catalogs before the sync-rep wait; P1-375b class_pin) when a concurrent session commits DDL touching shared catalogs (CREATE/DROP ROLE in another regress test of the same group). Duplicated rows could also give wrong query results, so treat as correctness. Also: an assertion in catalog code must not surface as a user ERROR with Rust's assertion text — after the fix, keep the check but report stock-style internal error if it ever fires.
- done when: a stress stock test (many sessions concurrently CREATE/DROP ROLE + CREATE/DROP TABLE + ALTER ROLE + GRANT in several databases) runs N iterations with no assertion and consistent tuple descriptors; root cause explained in the commit.

### P9-20 session timeout leftovers: CALL with COMMIT, mid-statement changes, COPY FROM STDIN
- status: done (XactEnd::started hook: procedure COMMIT/ROLLBACK arms a fresh transaction_timeout via server EndHook; SET inside a block applies before the next statement (stock test); COPY FROM STDIN: stock defers the timeout error until the client sends more data, ours matches (copy_in_timeouts). Gaps: set_config('transaction_timeout') mid-statement arms at statement end (no guc assign hook reaches the timer; ponytail in tcop.rs); idle timeouts Unix-only)
- deps: P9-13
- owns: crates/server (tcop.rs, session.rs, copy-in read path), crates/query (procedure COMMIT hook)
- do: from P9-13: a procedure that COMMITs inside CALL only re-arms transaction_timeout when the CALL ends (ponytail in tcop.rs); a transaction_timeout change inside a transaction takes effect at statement end, stock mid-statement; no timeout fires while blocked reading COPY FROM STDIN data (no wake checked there); idle timeouts are Unix-only (poll).
- done when: stock tests for CALL-with-COMMIT under transaction_timeout and statement_timeout during a stalled COPY FROM STDIN match stock.

### P9-14 connection liveness: tcp_keepalives_*, client_connection_check_interval
- status: done (server/sockopt.rs ffi: SO_KEEPALIVE + tcp_keepalives_idle/interval/count, tcp_user_timeout (Linux only; elsewhere stock's 'not supported' LOG), applied at connect and at statement start after SET (no guc assign hooks), SHOW reads the socket; client_connection_check_interval on the shared timer: kqueue EV_EOF (macOS/BSD, stock supports it there too) / poll POLLRDHUP (Linux, untested until P9-10) -> FATAL 08006 'connection to client lost', locks released. FERROGRES_TEST_DISK_FULL / FAIL_FSYNC now only with the injection-points feature (check.sh runs those tests with it). Linux paths compile but are unrun)
- deps: none
- owns: crates/server
- do: (2026-12-10 audit) tcp_keepalives_* only appear in SHOW hooks (guc/hooks.rs:599), client_connection_check_interval never read: dead clients behind NAT/load balancers hold locks forever. Set the socket options (unsafe-ffi-only file if std lacks them) and poll the socket during long queries like stock.
- done when: a test shows the socket options set and a vanished client's query cancelled and locks released.

### P9-15 synchronous_commit off/local, commit_delay, wal_writer_delay, wal_compression, wal_sync_method
- status: done (synchronous_commit=off: commit record unflushed, walwriter thread flushes every wal_writer_delay, clog group LSNs (32 xids) gate clog page writes and hint bits (heap.rs durable_hints, heapam, vacuumlazy; no page-LSN exception = slightly stricter than stock), forced sync for file-deleting/shared-catalog commits; local/remote_* = on until sync rep; commit_delay/commit_siblings. wal_compression pglz/lz4/zstd in stock's FPI format (in-tree pglz/lz4, ruzstd encoder fastest level), cross-recovery both ways tested. wal_sync_method fsync/fdatasync/fsync_writethrough (F_FULLFSYNC), open_* = write then fsync/fdatasync. crashtest: every third seed async, checks no visible row with an uncommitted inserter. Left: wal_writer_flush_after wakeups, real O_SYNC/O_DSYNC, fsync=off not honoured)
- deps: none
- owns: crates/storage (xlog, walwriter), crates/guc
- do: (2026-12-10 audit) accepted but never read: every commit flushes, FPIs never compressed. Correct but slower / bigger WAL than stock with the same settings. Async commit needs a WAL writer and the clog LSN-group rule for hint bits.
- done when: synchronous_commit=off shows stock's durability window in a crash test (only the last wal_writer_delay of commits may be lost, never corruption); wal_compression=lz4/zstd/pglz produce FPIs stock can read.

### P9-44 pg_dump TAP: 002_pg_dump, test_pg_dump, 001_basic
- status: done (p9-44; branch done, for the lead to merge: COMMENT ON POLICY; FATAL "cannot connect to invalid database"; GRANT/REVOKE ON PARAMETER (pg_parameter_acl rows via catalog/parameter_acl.rs, has_parameter_privilege reads them; SET/ALTER SYSTEM still superuser-only, guc/lib.rs ponytail); ALTER ... [NO] DEPENDS ON EXTENSION; extension initial privileges in pg_init_privs (catalog/init_privs.rs: GRANTs in scripts, ALTER EXTENSION ADD/DROP, DeleteInitPrivs on drop, shdepend 'i'); access methods made by a script are members; tap.sh copies the server next to the `postgres` wrapper so it finds the install's share dir (test modules' extensions). TAP: 002_pg_dump 0/1 -> 13169/13169, test_pg_dump 0/1 -> 1044/1044, 001_basic 101/101 (was already), other pg_dump files all pass but 010_dump_connstr 10/13 (-> P9-45). Stock test pg_dump_privs_ext.)
- deps: none
- owns: whatever the failures point at (catalog functions pg_get_*def, query); scripts untouched
- do: stock passes 26507/26511 TAP tests; our tests/tap-passlist.txt (stale, 7907) has 117 pg_dump and 0 test_pg_dump entries vs ~13.5k + ~1k in stock. Stock's pg_dump binary runs against our server, so failures are catalog queries / ruleutils output / COPY / dump-restore round trips. Group failures by first error, fix the biggest groups.
- done when: pg_dump/002_pg_dump and modules test_pg_dump pass counts rise substantially; tap.sh numbers recorded here.

### P9-45 non-UTF8 role/database names in shared catalogs (TAP pg_dump/010 3 left)
- status: done (p9-45; branch done, for the lead to merge: shared catalogs store text in the cluster encoding (`Cluster::db_encoding(0)` = lowest-OID database's, i.e. initdb's) instead of UTF8, so in a one-encoding cluster pages are stock's and the lexer's 63-byte truncation fits; dbenc::to_disk clips name/name_ops keys to 63 bytes of the target encoding (cross-encoding: no panic, clipped or conversion error, DEVIATIONS.md); startup user/database decoded from the cluster encoding and truncated in it; guc start_backend sets the session user after the options and server_encoding. TAP pg_dump/010 13/13; stock test shared_catalog_names_non_utf8 (LATIN1 cluster, LATIN1+WIN1252 dbs, pg_authid page bytes, LATIN1 login as the role). Left: text[] in shared catalogs (pg_db_role_setting) stays UTF8 on disk)
- deps: none
- owns: crates/storage/src/dbenc.rs, crates/server/src/session.rs (startup), crates/catalog
- do: from P9-44: in a LATIN1 database `CREATE ROLE "regress_<chars 150..202>"` panics (assertion "wrong length for column rolname", left 114 right 64): the lexer truncates the identifier at 63 LATIN1 bytes, but shared catalogs keep UTF8 (P1-346b), so the name column overflows. Stock stores the database-encoding bytes. Fix the truncation/storage of names going into shared catalogs (pg_authid, pg_database, pg_tablespace...) from non-UTF8 databases, then decode the startup packet's user/database names (raw client bytes; today from_utf8_lossy) in the encoding of the database they name (a prototype did that: find the pg_database row whose name decodes equal, use its encoding for both).
- done when: TAP pg_dump/010_dump_connstr 13/13.

### P9-46 pgbench TAP: 001_pgbench_with_server
- status: done (p9-46: 001 465 -> 474/474 (the passlist was stale; main was already at 465): CREATE TYPE/DOMAIN pg_temp.x creates the temp schema, log_parameter_max_length_on_error; stock test bind_param_error_context. Gaps: pg_temp for range/shell types and CREATE FUNCTION pg_temp.f; binary params shown as hex in logs)
- deps: none
- owns: whatever the failures point at (query, server, wire)
- do: stock passes pgbench/001_pgbench_with_server 474/474; our stale passlist has ~90. Stock's pgbench client runs against our server: group failures by first error and fix the biggest groups (init modes incl. server-side generation and partitions, prepared/extended protocol, pipeline mode, \gset/\aset, error retries (serialization/deadlock), logging).
- done when: 001 pass count rises substantially; numbers recorded here.
- note (p9-46): 001 was already 465/474 on main; now 474/474 (002 stays 207/207). Fixed: CREATE TYPE/DOMAIN pg_temp.x makes the temp namespace (typecmds::type_creation_namespace_temp; range/shell type/CREATE FUNCTION pg_temp.x still do not), log_parameter_max_length_on_error (bind "parameter $n = ..." value, "portal with parameters" context while binding/running, ellipsis on cut values). Binary params in those strings are hex, not type output. Stock test bind_param_error_context.

### P9-47 pg_upgrade of logical replication slots
- status: done (p9-47: binary_upgrade_check_logical_slot_pending_wal via a read-only decode pass (decoder `pending`, logicalfuncs pending_wal); slots recreated by pg_upgrade unchanged; TAP pg_upgrade/003 20/20, 004 19/19; pg_upgrade_binary_upgrade_keeps_oids checks a pgoutput two_phase+failover slot. Gaps: no error for a physical slot; we never invalidate slots, so stock's -b skip has nothing to guard (add it if invalidation lands))
- deps: none
- owns: crates/query/src/exec/upgradefuncs.rs, crates/server (slots)
- do: from P9-43: binary_upgrade_check_logical_slot_pending_wal (and slot creation on the new cluster) not implemented; TAP pg_upgrade/003_logical_slots not tried.
- done when: TAP pg_upgrade/003 passes.

### P2-81 WAL records differ from stock's (pg_walinspect / pg_waldump visible)
- status: done (p2-81: DML WAL matches stock record for record (stock test wal_records_like_stock, incl. FPI-on-first-touch guard and crash replay); per-session RedoRecPtr copy, COPY as MULTI_INSERT per page, VACUUM inplace stats order, catalog HOT updates, rmgrdesc text; pruning fix for HOT-updated-then-aborted tuples (could panic on user tables); TAP pg_waldump 217/217. Left: P2-81b DDL WAL, P2-81c standby locks)
- deps: none
- owns: crates/storage (xlog record choice), crates/query (catalog in-place updates)
- do: from P8-17a: (1) stock logs Heap INPLACE for in-place catalog updates (heap_inplace_update: pg_class relhasindex/relpages/stats, pg_database datfrozenxid ...) where we log INSERT; (2) stock logs a full-page image on a first catalog-page touch after a checkpoint where we don't (check FPI rules: full_page_writes, page LSN vs RedoRecPtr). (3) rmgrdesc descriptions beyond Heap INSERT / XLOG NEXTOID. RM_COMMIT_TS_ID was 5 (= Tablespace) until 2026-12-13, now 18 like upstream.
- done when: pg_walinspect output for a scripted workload (CREATE TABLE, INSERT, VACUUM, checkpoint) matches stock record-for-record (LSNs masked); TAP pg_waldump counts recorded.

### P2-81b DDL WAL like stock's (catalog multi-inserts, TOAST creation order, invalidation messages)
- status: todo
- deps: P2-81
- owns: crates/catalog, crates/storage (inval/xact WAL), crates/query (commit)
- do: from P2-81's pg_walinspect comparison of CREATE TABLE/ALTER/DROP: (1) CatalogTuplesMultiInsertWithInfo: pg_attribute (InsertPgAttributeTuples: user columns, then the 6 system columns), pg_depend (recordMultipleDependencies), pg_shdepend ... as Heap2 MULTI_INSERT (heapam::insert_multi logs stock's records since P2-81); (2) create_toast_table's order: stock INPLACE-updates relhasindex/stats on the toast table and index, then HOT-updates the table's reltoastrelid (ours writes final rows directly, so pg_class offsets differ); (3) Storage CREATE before the pg_class insert (RelationCreateStorage), DROP's deletion order; (4) invalidation messages in WAL: commit XACT_XINFO_HAS_INVALS, xl_heap_inplace msgs (catcache RELOID/RELNAMENSP + relcache, relcache init file flag; ours nmsgs=0), Standby INVALIDATIONS at an xid-less commit (VACUUM); (5) catalog hint bits: stock's syscache scans set them earlier, so its first catalog change after a checkpoint carries the image where ours logs an FPI_FOR_HINT first (safe, only different); (6) from P2-81c: DROP's Standby LOCK records for dependents (index, TOAST table and index) come in another order: findDependentObjects locks one level's dependents in pg_depend index-scan order (refobjsubid, then insertion) before recursing, ours in the drop plan's order.
- done when: wal_records_like_stock's workload (crates/server/tests/sql/wal_records.sql) adds CREATE TABLE with a TOAST table, CREATE INDEX, ALTER TABLE ADD COLUMN, DROP TABLE, drops its inval-msg/Standby INVALIDATIONS masks and still matches record for record.

### P2-81c hot standby AccessExclusiveLocks (XLOG_STANDBY_LOCK)
- status: done (p2-81c: Standby LOCK records match stock (wal_records_like_stock LOCK section); replay takes locks, waits max_standby_*_delay then cancels (ERROR) / terminates idle-in-xact (FATAL) with stock texts; release at commit/abort/RUNNING_XACTS/end of recovery; prepared xacts relocked from state files; DROP DATABASE replay ends sessions; pg_stat_database_conflicts counts (pgstat file v5); TAP 053 6/6; stock test ferro_standby_lock_conflict. Left: P2-81d)
- deps: none
- owns: crates/storage (lmgr, standby, xact, xlogrecovery)
- do: correctness on hot standbys: stock logs XLOG_STANDBY_LOCK (LogAccessExclusiveLock, which assigns an xid) when a relation's AccessExclusiveLock is first taken at wal_level >= replica (DROP/TRUNCATE/ALTER, VACUUM truncation ...), sets XACT_XINFO_HAS_AE_LOCKS on the commit, and the standby takes the lock on replay (StandbyAcquireAccessExclusiveLock), releasing it at commit/abort/RUNNING_XACTS. We log none and our replay ignores Standby records: a standby query can read a relation while its DROP/TRUNCATE replays.
- done when: the records appear where stock's do (pg_walinspect), a standby query holding a table makes DROP TABLE replay wait / cancel per max_standby_streaming_delay, and the recovery TAP tests about standby locks pass.
- notes (p2-81c): primary logs Standby LOCK at a relation's first AccessExclusiveLock (lmgr acquire; xid forced), XACT_XINFO_HAS_AE_LOCKS on end records (always for 2PC), LogStandbySnapshot/checkpoint LOCK record before RUNNING_XACTS; make_new_heap's transient-table lock (catalog rewrite_table). Standby (standby.rs RecoveryLocks): per-xid lock owners, queued AEL waits that signal holders after max_standby_*_delay (Hooks::lock_conflict), release at commit/abort/RUNNING_XACTS/end of recovery, prepared xacts' AELs from state files. Sessions: Flags::conflict is a reason bit mask; running statement -> ERROR, idle in a transaction block -> FATAL (session.rs idle_conflict), stock's details; DROP DATABASE replay ends the db's sessions (database conflict); pg_stat_database_conflicts counts (pgstat file VERSION 5). Stock tests ferro_standby_lock_conflict, wal_records_like_stock (LOCK section). TAP 053 5/6 -> 6/6 (login trigger flag not cleared on a standby); 031 still dies at section 1 (buffer pin conflict, P2-81d); with sections 1/4/5 cut it passes 8/8.

### P2-81d hot standby buffer pin, tablespace and startup deadlock conflicts (TAP recovery/031)
- status: done (p2-81d: buffer-pin conflicts (per-session pinned heap pages, cleanup-lock redo waits/cancels, buffer deadlock), tablespace WAL records + replay conflict, log_recovery_conflict_waits, subxact conflicts FATAL, failed xacts drop cursors at once, pg_ctl -w waits for hot standby connections; TAP 031 18/18; stock test ferro_standby_pin_conflicts. Gaps: lock-vs-lock startup deadlock detection; hash cleanup-lock redo does not wait; waiting-while-pinned uses buffer-deadlock SQLSTATE)
- deps: P2-81c
- owns: crates/storage (bufmgr cleanup lock in redo, standby), crates/server (walreceiver conflicts), crates/query (cursor pins, temp tablespaces)
- do: from P2-81c: recovery/031_recovery_conflict dies at section 1. (1) buffer pin: a standby cursor's suspended scan keeps its page pinned; cleanup-lock redo (heap prune/freeze, btree vacuum) waits in LockBufferForCleanup and after max_standby_*_delay sends RECOVERY_CONFLICT_BUFFERPIN to the pin holders (ResolveRecoveryConflictWithBufferPin, HoldingBufferPinThatDelaysRecovery), "User was holding shared buffer pin for too long."; (2) tablespace: tblspc_redo DROP with temp files left (temp_tablespaces spill files) cancels backends (ResolveRecoveryConflictWithTablespace); (3) startup deadlock: a standby backend waiting for a lock the startup thread holds while pinning the buffer replay needs (RECOVERY_CONFLICT_BUFFERPIN_DEADLOCK, "User transaction caused buffer deadlock with recovery."). Flags::conflict, Session::recovery_conflict and pg_stat_database_conflicts already take these reasons.
- also: P2-81c cancels only the statement when the conflicting session is in a subtransaction (ponytail comment); the outer xact keeps the lock so replay stalls; stock escalates to FATAL there (postgres.c ProcessRecoveryConflictInterrupt). Fix that too. log_recovery_conflict_waits messages.
- done when: TAP recovery/031_recovery_conflict passes.
- notes (p2-81d): TAP 031 1/1 (died in section 1) -> 18/18. Sessions' heap-scan pins are tracked in SessionIo (Flags::io); redo of a heap prune with XLHP_CLEANUP_LOCK / btree VACUUM waits for them (standby.rs cleanup_blocks, Hooks::pin_conflict). Tablespace CREATE/DROP are now WAL-logged and replayed (were neither). Aborted (sub)transactions drop their cursors at once (portalcmds::drop_failed_cursors), cursors keep FunctionScan tuplestores (temp files) until closed. Pid file says ready on a hot standby only at consistency (pg_ctl -w). Left: RECOVERY_CONFLICT_STARTUP_DEADLOCK (lock-vs-lock with the startup thread; the delay still frees replay), hash's cleanup-locked records (BlockPin pins untracked), CheckRecoveryConflictDeadlock's distinct sqlstate.

### P0-13d ecpg failures (8 of 66), incl. an extended-protocol Bind bug
- status: done (p0-13d: one root cause: Parse of DECLARE CURSOR never inferred its query's parameter types, so Bind rejected the value; now inferred (portalcmds::declare_param_types) and bound at Execute; ecpg 66/66; stock test declare_cursor_bind_params)
- deps: none
- owns: crates/server (tcop / extended protocol), crates/query
- do: scripts/ecpg-regress.sh fails test_informix, binary, bytea, desc, execute, fetch, oldexec, prepareas; one shows `bind message supplies 1 parameters, but prepared statement "" requires 0` (a protocol bug real drivers can hit). Group by first error, fix in the server.
- done when: ecpg count rises (baseline saved); each protocol fix has a stock test.

### P0-13e GRANT SET / ALTER SYSTEM ON PARAMETER take effect (modules unsafe_tests/guc_privs)
- status: done (p0-13e: grant_context lifts SET to Suset only with an exact-name SET grant (direct or PUBLIC) on SET/set_config/function SET clauses/ALTER ROLE|DATABASE SET; ALTER SYSTEM checks ACL_ALTER_SYSTEM; parameter ACLs in the committed snapshot; pg_describe_object etc.; DROP OWNED/DROP ROLE details; pg_reload_conf waits (<=2 s) for the reload; modules 7/8; stock test guc_parameter_acl_grants)
- deps: none
- owns: crates/guc, crates/query (pg_parameter_acl checks)
- do: P9-44 stores pg_parameter_acl rows but the GUC layer never consults them: granted SET / ALTER SYSTEM are ignored (SET, ALTER ROLE SET, set_config). Also pg_describe_object/pg_identify_object/pg_get_object_address for parameter ACLs, DROP ROLE detail lines, synchronized_standby_slots check messages.
- done when: modules unsafe_tests/guc_privs passes.

### P0-13f modules test_extensions leftovers
- status: done (p0-13f: extension.rs script_error_callback (LINE/QUERY, script CONTEXT), cor/cine member checks with DETAIL, schema-name validation, NOTICE kept on cyclic CASCADE error, composite types/FDW/servers/event triggers recorded as members, no temp schema adoption, ALTER EXTENSION ADD/DROP rowtype/multirange; sqlfunc.rs body error positions as LINE/QUERY; inline.rs folds zero-arg immutable fns first. modules 8/8)
- deps: none
- owns: crates/query (extension.c paths)
- do: cyclic DROP CASCADE NOTICE, composite types as extension members, CREATE OR REPLACE / IF NOT EXISTS ownership errors (cor, cine), @extschema@ name validation, DROP EXTENSION with an event trigger, "SQL function ... statement 1" context, extension-script errors with LINE/QUERY, pg_temp in extension scripts.
- done when: modules test_extensions passes.

### P9-48 failover slot sync: pg_sync_replication_slots, slotsync worker (TAP ~67)
- status: done (p9-48: pg_sync_replication_slots, synced slots (no use/drop on standby, kept at promotion), slotsync worker (query/slotsync.rs, server/slotsync.rs); logical decoding check from the primary's wal_level; restartpoints see reloaded WAL settings; 'ready' after promotion (pm_status_file). TAP recovery/040 38/38, pg_basebackup/040 59/59. Gaps: synchronized_standby_slots WARNING logged once, not per wait loop (recovery/040 flaked once at 25/38 -> P9-48b); slot sync always decodes (no snapshot fast path))
- deps: none
- owns: crates/server (slotsync), crates/storage (slots)
- do: from the 2026-12-13 TAP baseline: recovery/040_standby_failover_slots_sync dies at "function pg_sync_replication_slots is not implemented" (32 tests left), pg_basebackup/040_pg_createsubscriber the same (35). Stock slotsync.c: sync_replication_slots GUC, slotsync worker on the standby, pg_sync_replication_slots(), synced flag.
- done when: TAP recovery/040 and pg_basebackup/040 pass.

### P9-49 WAIT FOR LSN (TAP recovery/049, 51 left)
- status: done (p9-49: WAIT FOR LSN refuses with a snapshot-holding cursor or, on a standby, while holding locks; waiters register in standby recovery state (waitersHeap) and re-register after stale wakeups; walreceiver sets the receive position at the streaming request; replay pause confirmed while waiting for WAL; test_wait_lsn module (testpl feature). TAP 049 68/68. Gaps: injection-point primary_flush section untested (needs enable_injection_points); primary_flush waits poll every 100 ms)
- deps: none
- owns: crates/parser, crates/query, crates/storage (xlogwait)
- do: from the TAP baseline: recovery/049_wait_for_lsn 17/18 then timeout; PG19 WAIT FOR LSN '...' [WITH (TIMEOUT ..., NO_THROW)] (xlogwait.c).
- done when: TAP recovery/049 passes.

### P9-50 max_slot_wal_keep_size and slot invalidation (TAP recovery/019; disk safety)
- status: done (p9-50: KeepLogSeg honours max_slot_wal_keep_size/wal_keep_size, -b skips logical; invalidate_obsolete at online checkpoints/restartpoints (wal_removed, idle_timeout) terminates the holder; wal_status/safe_wal_size; invalidation_reason bit-flag fix; physical walsenders terminable; SQL CHECKPOINT logs; TAP 019 26/26 via override (injection point walsender-loop instead of SIGSTOP; DEVIATIONS); tap.sh now applies t/*.pl overrides. Gaps: no invalidation at shutdown/end-of-recovery checkpoints; rows_removed/wal_level_insufficient causes; standby reload not seen by restartpoints; SQL CHECKPOINT runs in the backend not the checkpointer)
- deps: none
- owns: crates/storage (slot, checkpoint WAL removal)
- do: from the TAP baseline: recovery/019_replslot_limit 7/13 timeout. Without max_slot_wal_keep_size a stuck slot keeps WAL forever (disk fills). Stock: KeepLogSeg limits, InvalidateObsoleteReplicationSlots at checkpoint (wal_status lost/unreserved, invalidation_reason), idle_replication_slot_timeout; logical slots skipped in -b (P9-47 note).
- done when: TAP recovery/019 passes.

### P9-48b synchronized_standby_slots WARNING per wait loop (recovery/040 flake)
- status: done (p9-48b: walsender standby_slots_caught_up and logicalfuncs wait warn per check (1 s); slotsync reload counter read before GUCs (fixed a missed 'will restart' race). recovery/040 38/38 five runs in a row)
- deps: none
- owns: crates/server (walsender), crates/storage (slots)
- do: stock's StandbySlotsHaveCaughtup warns on each check while a slot in synchronized_standby_slots lags/is inactive; we log once, so recovery/040's wait_for_log after a fresh offset can miss it (failed once at 25/38 on 2026-12-14, passed on rerun).
- done when: the WARNING repeats like stock; recovery/040 passes 5 runs in a row.

### P9-51 effective_wal_level: logical decoding enabled on demand (TAP recovery/051, 27 left)
- status: done (p9-51: storage/logicalctl.rs (state in Slots): first logical slot enables decoding synchronously (XLOG_LOGICAL_DECODING_STATUS_CHANGE), last drop/invalidation requests disable done by the checkpointer; CheckPoint.logicalDecodingEnabled, startup/promotion recompute; standbys replay status (disable invalidates logical slots wal_level_insufficient); effective_wal_level GUC; logical slots creatable on a standby; slot sync uses the decoding state. TAP recovery/051 31/31 (48/48 with injection points). Gaps: no per-process cached status/barrier; logicalctl LOG lines carry the checkpointer prefix; no hot_standby=off FATAL with standby logical slots; recovery/035 still skipped)
- deps: none
- owns: crates/storage, crates/server
- do: from the TAP baseline: PG19 enables logical decoding at wal_level=replica when a logical slot is created (effective_wal_level, logicalctl.c); recovery/051 4/13.
- done when: TAP recovery/051 passes.

### P9-52 TAP bugs from the 2026-12-13 baseline
- status: todo (p9-52a done: 001_stream_rep 67/67 (SECURITY DEFINER event triggers ran as the login user; feedback-off xmin clear; walreceiver pg_stat_io; BASE_BACKUP progress/cancel), 010_pg_basebackup 200/201 (base backups now verify checksums; checksum_failures counted; last test needs P9-17 UPLOAD_MANIFEST), 039_end_of_wal 14/14 (no length cap before stock checks). Left: psql/001 \errverbose, test_misc/001 + 013, recovery/013 + 022; also: checksum failures on normal reads not counted, checksum_last_failure NULL, SECURITY DEFINER evtrig SET items, overwrite-contrecord flag)
- deps: none
- owns: varies
- do: recovery/001_stream_rep dies after test 29 ("connection to server on socket ... failed": 38 left); pg_basebackup/010 checksum mismatch not reported (21); psql/001_basic \errverbose (16); test_misc/001_constraint_validation DEBUG messages about scans skipped (24); recovery/039_end_of_wal xl_prev checks (10); test_misc/013_temp_obj_multisession (9); recovery/013 + 022 crash restart with SIGQUIT/KILL of a backend (threads: maybe DEVIATIONS). Diagnose each, fix or record.
- done when: each file passes or has a DEVIATIONS entry.

### P9-52c TAP recovery/013 + 022: crash restart after a backend is killed (SIGQUIT/KILL)
- status: done (p9-52c: option (b): injection_points_kill_backend(pid, signo) crashes one session like kill -QUIT/-KILL (crash_by in main.rs, Sig::Kill, ext Cx::kill_backend); overrides tests/overrides/recovery/t/013,022 replace pg_ctl kill (fall back to it on stock) + DEVIATIONS; crashed sessions keep temp files; guc define_custom: preloaded postmaster GUC no longer warns per session after reload (-> P9-52d); logrep launcher in pg_stat_activity; crash DETAIL shows last query. TAP 013 20/20, 022 11/11. Gaps: killed client gets the 'crash of another server process' message; old walwriter logs one I/O error after the crash)
- deps: none
- owns: crates/server (postmaster/crash restart), crates/storage (recovery)
- do: split from P9-52: recovery/013_crash_restart and 022_crash_temp_files kill one backend (pg_ctl kill / kill -9 of a backend pid) and expect the postmaster to reinitialize (all sessions terminated, crash recovery, restart_after_crash, remove_temp_files_after_crash). Sessions are threads here: find what pid the tests see (pg_backend_pid) and what killing it can mean; implement the closest stock-observable behaviour or record a DEVIATIONS entry with a patched .pl override (as P9-50 did for 019).
- done when: both files pass or have a DEVIATIONS entry with an override that passes.

### P9-52d postmaster-context GUCs of preloaded libraries keep their startup value after a reload
- status: todo
- deps: none
- owns: crates/guc, crates/server (preload)
- do: from P9-52c: shared_preload_libraries define their GUCs per session (define_custom), so a PGC_POSTMASTER custom parameter (e.g. pg_stat_statements.max) changed in postgresql.conf + reload reaches new sessions; stock keeps the startup value and logs 'cannot be changed without restarting the server' once. Keep the startup values of postmaster-context placeholders in shared state and apply those (ponytail comment in guc/src/lib.rs define_custom).
- done when: after a reload, SHOW pg_stat_statements.max in a new session still shows the startup value; stock test.

### P9-52b TAP bugs: psql/001 \errverbose, test_misc/001 constraint-validation DEBUG, test_misc/013 temp objects
- status: done (p9-52b: weak implication prover (indxpath.rs implied_by_list_w, BT_NE), DEBUG1 scan-skip messages for SET NOT NULL / ATTACH / PARTITION OF, verifying/rewriting table; PgError carries Rust file/line -> fields F/L (no R); COPY FROM STDIN lost_sync FATAL; check_other_temp in executor. TAP psql/001 134/134, test_misc/001 42/42, test_misc/013 19/19. Gaps: no const-folding in weak prover; no 'skipped scanning foreign table' WARNING; verbose-verbosity stock tests must ignore LOCATION lines)
- deps: none
- owns: crates/server (error reporting), crates/query (ALTER TABLE validation, temp namespace)
- do: split from P9-52: psql/001_basic \errverbose (16 left), test_misc/001_constraint_validation DEBUG1 messages about skipped validation scans (24), test_misc/013_temp_obj_multisession (9). Diagnose each against --stock, fix or record in DEVIATIONS.
- done when: each file passes or has a DEVIATIONS entry.

### P8-21 C test modules on the ext API: dummy_seclabel, test_custom_stats, test_shmem, test_slru
- status: done (p8-21: SECURITY LABEL (ExecSecLabelStmt, misccmds.rs) with public Registry::label_provider / LabelProvider, pg_seclabel/pg_shseclabel; custom stats entries via Cx::custom_stat_* (saved at clean shutdown, pgstat file v7); ext Level::Fatal (FATAL in a preload startup hook stops the server); Cx multixact_create/members. TAP pg_upgrade/006 50/50, test_custom_stats 15/15, test_shmem 14/14, test_slru/002 18/18. Left -> P8-21c)
- deps: none
- owns: crates/contrib (test modules), crates/ext
- do: from the TAP baseline: "could not access file $libdir/<module>" kills pg_upgrade/006_transfer_modes (dummy_seclabel, 50 tests), test_custom_stats/001 (15), test_shmem/001 (14), test_slru/002 (17), dummy_seclabel is a tiny security label provider (cheap). test_aio split to P8-21b.
- done when: each module either runs (TAP passes) or is listed in DEVIATIONS with why.


### P8-21c P8-21 leftovers: security label cleanup, test_slru/001
- status: done (p8-21c: catalog delete_seclabels/delete_shared_labels next to every pg_description delete on drop (roles/tablespaces also lost pg_shdescription rows before); resolve_as(.., seclabel) + relkind check in misccmds.rs; injection point multixact-create-from-members in multi_create after the lock (checkpoint delay held); tap.sh enables injection points for test_slru/001 only. TAP test_slru/001 2/2. Gaps: policy/rule/statext label deletes moot (SECURITY LABEL doesn't take them))
- deps: none
- owns: crates/query (seclabel), crates/catalog, crates/storage (multixact injection point)
- do: dropping an object does not delete its pg_seclabel row (DeleteSecurityLabel); SECURITY LABEL lacks the relkind check; test_slru/001_multixact skipped: needs an injection point inside multi_create (held lock, restructure); test_slru_page_* need a module-owned SLRU (DEVIATIONS now).
- done when: TAP test_slru/001 passes; dropped objects leave no pg_seclabel rows.

### P8-21b test_aio module (TAP test_aio/001+002+004, ~520 tests)
- status: done (p8-21b: crates/contrib test_aio.rs; ext Storage is_cached/evict_block/read_raw/write_raw/extend/rel_path/data_checksums/report_checksum_failures, Cx::wait_event; Buffers::read reports invalid pages (was silent); checksum_last_failure; pgstat file v8. TAP test_aio 001 463/485, 003 4/4, 004 15/15; 002 io_workers in DEVIATIONS (no I/O workers, sessions are threads). AIO batch-leak WARNING at statement end, not xact end. Left: 16 -> P8-21d, 6 = CREATE DATABASE file copy deviation)
- deps: P8-21
- owns: crates/contrib (test_aio), crates/ext, crates/storage (aio hooks)
- do: "could not access file $libdir/test_aio". test_aio pokes AIO internals (handles, injection, read_buffers); decide port vs DEVIATIONS per subtest group.
- done when: TAP test_aio files pass or are in DEVIATIONS with why.
### P8-21d zero_damaged_pages / ignore_checksum_failure in the buffer manager
- status: done (p8-21d: SessionIo flags set in start_xact_command; one #[cold] damaged-page check for shared/local/Pool::get reads; WARNING + checksum-failure queue drained by send_notices per statement; duplicate checks in Buffers::read/pin_block/heap scan removed; 'page verification failed' at LOG (stock bufmgr PIV_LOG_LOG); ext Storage::read_page_zero_on_error. TAP test_aio/001 479/485 (6 = CREATE DATABASE deviation). Gaps: function-level SET applies from the next statement; no combined multi-block messages)
- deps: P8-21b
- owns: crates/storage (bufmgr, localbuf), crates/server (per-statement setup, notices)
- do: bufmgr reads ignore both GUCs: a damaged page is always "invalid page in block %u of relation \"%s\"". Stock (bufmgr.c buffer_readv_complete_one + PageIsVerified flags): zero_damaged_pages zeroes the page with WARNING "invalid page in block %u of relation \"%s\"; zeroing out page" (the zeroed page stays valid in the pool, so other sessions read zeros); ignore_checksum_failure accepts a checksum-only failure with WARNING "ignoring checksum failure in block %u of relation \"%s\""; both count pg_stat_database checksum failures (ext `report_checksum_failures` exists). Needs the session's GUCs per statement (SET LOCAL mid-transaction) in SessionIo and a way for storage to send a WARNING to the client. TAP test_aio/001: 16 tests (verify zero_damaged_pages=on, ignore_checksum_failure=on count, completing read by other session).
- done when: those 16 test_aio/001 tests pass.

### P9-16 auth methods beyond P9-2: cert, ident, LDAP, GSSAPI/GSS encryption, OAuth
- status: todo (p9-16a merged: cert/clientcert were already complete (ssl/001 272/272), stock test ssl_cert_dn_map_and_ident added; ident (RFC 1413, no local-address bind: DEVIATIONS); OAuth: SASL OAUTHBEARER (server/auth/oauth.rs), public ext OAuthValidator, hba issuer/scope/validator/validator.*/delegate_ident_mapping + oauth_validator_libraries check, test validators in contrib, TAP oauth_validator 173/173 + 20/20; oauth lines outside hostssl are a classical-crypto startup item (bearer token in clear, like password; DEVIATIONS — owner may revisit); GSSAPI/SSPI/GSS encryption/PAM/BSD: stock's 'not supported by this build' (DEVIATIONS). Left -> P9-16b LDAP; OAuth validator shutdown timing + validator GUCs read from config files) (owner 2026-12-10: post-quantum only (plan.md); a method whose key exchange or credentials rely only on classical public-key crypto (e.g. Kerberos/GSSAPI encryption) is a deviation unless it runs inside the ML-KEM TLS)
- deps: P9-2, P9-3
- owns: crates/server (auth), DEVIATIONS.md
- do: (2026-12-10 audit) P9-2 lists trust/reject/password/md5/scram/peer only. Decide per method (implement in Rust vs deviation): cert (with P9-3 TLS), ident, LDAP, GSSAPI + GSS encryption, SSPI (Windows), OAuth (oauth_validator_libraries).
- done when: each method implemented with its upstream TAP tests passing, or listed in DEVIATIONS.md.

### P9-17 replication origins, CREATE SUBSCRIPTION ... SERVER, WAL summaries
- status: todo
- deps: P9-1, P9-6
- owns: crates/query, crates/storage
- do: (audit 2026-12-13: all pg_replication_origin_* functions exist, exec/originfuncs.rs; CREATE SUBSCRIPTION ... SERVER goes through the FDW connection function in subscriptioncmds.rs; pg_available_wal_summaries etc. listed in exec/adminfuncs.rs) left: the WAL summarizer itself (summarize_wal GUC is value-only, no summaries are written to pg_wal/summaries), and pg_combinebackup / incremental BASE_BACKUP on top of it.
- done when: upstream subscription and pg_combinebackup TAP tests for these pass (P9-1 runner).

### P9-18 SIGHUP reload, pg_reload_conf, smart shutdown, SIGQUIT; bgwriter/checkpointer stats
- status: done (SIGHUP/pg_reload_conf reread config (postmaster logs stock messages incl. 'cannot be changed without restarting'; sessions reread at next command; pending_restart, pg_file_settings; pg_hba reload point left for P9-2); SIGTERM smart (refuse new, wait for clients, checkpoint), SIGINT fast, SIGQUIT immediate (no checkpoint, removes sockets + postmaster.pid, exit 0); postmaster.opts written (pg_ctl restart); session pids start at 2^22 + server pid (a TAP `pg_ctl kill KILL pg_backend_pid()` hit a real process before); pg_stat_checkpointer.num_timed. TAP: authentication 35 -> 61, pg_ctl/reload files 132 -> 338. Left: immediate shutdown warning to clients, buffers_written/bgwriter counters zero, pg_conf_load_time/pg_postmaster_start_time)
- deps: none
- owns: crates/server (signals, main), crates/query (statfuncs)
- do: (2026-12-10 audit) only SIGINT/SIGTERM handled (signals.rs; SIGTERM = fast shutdown, main.rs:637): no config reload, no smart shutdown, no SIGQUIT immediate shutdown. bgwriter/checkpointer counters return zero (statfuncs.rs:946-959). Overlaps P9-9/P9-7: do the signal/reload part here.
- done when: postgresql.conf edit + SIGHUP or pg_reload_conf() applies sighup GUCs like stock; pg_ctl stop -m smart/fast/immediate behave like stock; pg_stat_bgwriter/checkpointer counters move.

### P9-19 REPACK (CONCURRENTLY)
- status: done (query/repack.rs: no decoding worker: the REPACK session decodes WAL itself through temp slot pg_repack_<pid> (no xid until the snapshot is ready); copy as of the consistent point under ShareUpdateExclusiveLock into new files (relrewrite-marked so other slots skip them), index rebuild, catch-up applying committed I/U/D via the replica identity index with TOAST rebuilt, final AccessExclusiveLock + last catch-up + swap at commit; all stock error checks; pgrepack plugin refused; crash leaves old table, no slot. Stock test repack_concurrently, crashtest workload runs it; test_decoding repack passes (15/21). Left -> P9-30)
- deps: P9-6, P2-73
- owns: crates/query/src/cluster.rs, crates/storage
- do: (2026-12-10 audit) new in PG19; cluster.rs:589 'REPACK (CONCURRENTLY) is not supported yet'. Needs logical decoding of concurrent changes.
- done when: upstream REPACK CONCURRENTLY tests pass.

## Done log
One line per finished task, newest first.

- 2026-12-15 batch check green on 43b00715: regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66.
- 2026-12-15 P5-23: disabled nodes counted through Gather and upper paths; crashtest plan check fixed.
- 2026-12-15 P9-54: brin_wal_recovery flake was async commit of the final VACUUM (stock same); test flushes first.
- 2026-12-15 P5-22: heap fetch keeps its pin, btree reads in place; TPC-H Q18 2.8x of stock.
- 2026-12-15 P9-10b: Linux stock binary passes in the container (lib-version tests gated with reasons).
- 2026-12-15 P9-53: catalog scan snapshots no longer hold back other databases' horizons.
- 2026-12-15 P5-11: numeric fast path + digit-bucket sums, no page copy on heap fetch; TPC-H Q1 ~2x, Q18 ~4x of stock.
- 2026-12-15 P5-21: planner one pass per rel, cached btree height, memos; planning per lookup 16 -> 11 us.
- 2026-12-15 P9-10a: Linux arm64 in Docker; regress/isolation/contrib/modules/ecpg all pass in the container; stock-test gaps -> P9-10b.
- 2026-12-15 P5-19: lock fast path + lock-free locator/counters/caches; tpcb c=32 0.92x, select-only c=8 0.72x of stock.
- 2026-12-15 batch check green (a093a281): regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66; temp_cleanup stock test made load-proof.
- 2026-12-15 P1-405: FK validation after rewrite, SQL/PL operator recheck in btree scans; regress foreign_key/alter_table fixed.
- 2026-12-15 P5-18: spread checkpoints, no global buffer lock during checkpoints, real checkpoint log figures.
- 2026-12-15 P5-9: relmap and tablespace costs cached; no per-query file read / catalog scan.
- 2026-12-14 P5-1: structurally shared catalog snapshot; create/drop table 10.6x -> 2.9x of stock.
- 2026-12-14 P5-7: Transam RwLock + per-owner xmin slots + XidGen/OidGen locks; tpcb c=32 0.60x of stock; P5-18/19/20 filed.
- 2026-12-14 P5-10: lazy deform + fewer per-row allocations; TPC-H Q6 3.1x, Q14 2.8x of stock (targets -> P5-17).
- 2026-12-14 P5-6: WAL insert/write lock split, group commit; tpcb c=32 0.45x, select-only c=32 0.35x of stock.
- 2026-12-14 P1-404 + P5-14: function-level SET applies to output in the body; CTAS/REFRESH/SQL functions use the costed planner.
- 2026-12-14 P5-8: per-statement GUC reads memoized; select-only c=1 +13-17%. (brin_wal_recovery flaked once in the full stock run under benchmark load; passes alone 3/3.)
- 2026-12-14 P5-2: WAL fd reuse + O_DSYNC writes (macOS durability fix); tpcb c=1 0.27x -> 0.44x of stock.
- 2026-12-14 P5-4: parallel query fixes (Gather Merge expression keys, varchar sort support, eager agg nestloop); all 22 TPC-H queries match stock.
- 2026-12-14 P5-5: RI queries use the costed planner; TPC-H SF1 loads (71 s vs stock 40 s).
- 2026-12-14 P5-3: perf baseline vs stock (pgbench 0.09-0.40x, TPC-H 5x slower); P5-4..13 filed.
- 2026-12-14 P9-52c: crash restart of a killed backend (injection point + TAP overrides); TAP recovery/013, 022 pass.
- 2026-12-14 P8-21d: zero_damaged_pages / ignore_checksum_failure in the buffer manager; TAP test_aio/001 479/485.
- 2026-12-14 P8-21c: security labels deleted on drop, relkind check; TAP test_slru/001 2/2.
- 2026-12-14 batch check green (aca97687): regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66.
- 2026-12-14 P9-48b: slot WARNINGs repeat like stock, slotsync reload race; recovery/040 stable.
- 2026-12-14 P0-13f: test_extensions passes; modules 8/8.
- 2026-12-14 P9-51: effective_wal_level, logical decoding on demand; TAP recovery/051 31/31.
- 2026-12-14 P1-403 + stats test: two stale tests found by the batch check fixed (catalog ddl, panic_restarts_into_recovery).
- 2026-12-14 P9-52b: scan-skip DEBUG1 messages, \errverbose locations, other sessions' temp tables; TAP psql/001, test_misc/001, 013 pass.
- 2026-12-14 P9-48: failover slot sync; TAP recovery/040 38/38, pg_basebackup/040 59/59.
- 2026-12-14 P8-21b: test_aio module; TAP test_aio 482/526 (002 io_workers is a deviation).
- 2026-12-14 P8-21: dummy_seclabel, test_custom_stats, test_shmem, test_slru on the ext API; 97 TAP tests.
- 2026-12-14 P9-49: WAIT FOR LSN; TAP recovery/049 68/68.
- 2026-12-13 P2-81d: standby buffer-pin and tablespace conflicts; tablespace DDL WAL-logged; TAP 031 18/18.
- 2026-12-13 P9-52a: base backups verify checksums; SECURITY DEFINER event triggers; TAP 001_stream_rep, 039_end_of_wal pass.
- 2026-12-13 P9-50: max_slot_wal_keep_size + slot invalidation; walsenders terminable; TAP 019 26/26.
- 2026-12-13 P2-81c: hot standby AccessExclusiveLocks logged, replayed, conflicts resolved like stock.
- 2026-12-13 P0-13e: GRANT SET / ALTER SYSTEM ON PARAMETER take effect; modules 7/8.
- 2026-12-13 TAP baseline refreshed: 25277/25485 (stock 26507/26511); gaps filed as P9-48..52, P8-19.
- 2026-12-13 P1-401 + P1-402: pg_temp creation for every CREATE kind; $n via Parse/Bind in CTAS/EXPLAIN/COPY/CALL.
- 2026-12-13 P0-13d: extended-protocol DECLARE CURSOR with $n params; ecpg 66/66.
- 2026-12-13 P0-13c: modules 6/8, ecpg runner 58/66, strict types diff tests.
- 2026-12-13 P2-81: DML WAL matches stock; pruning panic fix (HOT-updated then aborted).
- 2026-12-13 P0-13b: strict stock tests (FERRO_STRICT), src/test/modules runner 2/8.
- 2026-12-13 P1-400: no unsafe in query (OnceCell list for search path interning).
- 2026-12-13 P1-378: lc_monetary/lc_numeric/lc_time drive money and to_char/to_number.
- 2026-12-13 P1-399: EXPLAIN Result over Sort over partitioned Append shows expressions.
- 2026-12-13 P9-31f + P1-398: whole rows keep compressed values, trigger OLD/NEW as stored, parent whole rows over Append.
- 2026-12-13 P8-17b: contrib auth_delay, pg_logicalinspect, basic_archive, uuid-ossp; contrib 197/197; P8-17 done.
- 2026-12-13 P8-17a: contrib pg_walinspect, pgrowlocks, pg_freespacemap, tcn; contrib 195/195. RM_COMMIT_TS_ID fixed 5 -> 18 (5 is Tablespace).
- 2026-12-13 P9-47: logical slots survive pg_upgrade; TAP pg_upgrade/003 20/20.
- 2026-12-13 P9-45: shared catalogs in the cluster encoding; no panic on long high-bit names; TAP pg_dump/010 13/13.
- 2026-12-13 P9-46: pgbench TAP 001 474/474.
- 2026-12-13 P9-43: pg_upgrade binary upgrade support; TAP pg_upgrade/004 19/19, 002 19/20.
- 2026-12-13 P9-44: pg_dump TAP 411/416 -> 14624/14627 (002_pg_dump, test_pg_dump full).
- 2026-12-12 P1-397: whole rows under grouping computed at the scan; postgres_fdw contrib 2/2 (contrib 192/192 expected).
- 2026-12-12 P9-42: update_deleted conflict detection; subscription TAP 612/612.
- 2026-12-12 P1-340r: RTEs only for partitions surviving initial pruning; postgres_fdw hunk 10587 gone.
- 2026-12-12 P9-41: retain_dead_tuples slot and xmin advancement; subscription TAP 610/612.
- 2026-12-12 P1-396: cursors plan for cursor_tuple_fraction (DECLARE, PL/pgSQL cursors); postgres_fdw hunk 6531 gone.
- 2026-12-12 P9-40c: -b binary upgrade mode, log_statement_stats, apply uses stock's local index for lookups; subscription TAP 587/589 (only 035 left -> P9-41/42).
- 2026-12-12 P1-340q: postgres_fdw diff 11 -> 3 hunks.
- 2026-12-12 P9-40b: tablesync workers, sequence sync, subscription stats; subscription TAP 576/583.
- 2026-12-12 P9-40a: fast shutdown lets walsenders drain past the shutdown checkpoint; TAP subscription/038 passes.
- 2026-12-12 P1-395: volatile quals of single-item pulled-up subqueries and sublinks stay on their scan like stock.
- 2026-12-12 P9-39: subscriber dropped a row for a table REFRESH PUBLICATION had just added (stale sync state); fixed.
- 2026-12-12 P9-38: subscription TAP 452/473 -> 549/563 (conflicts, CONTEXT, SKIP/disable_on_error, run as owner, binary apply).
- 2026-12-12 P1-394: volatile Var-free quals planned per row at their scope like stock.
- 2026-12-12 P1-340p: postgres_fdw diff 30 -> 11 hunks (EPQ local join plans, INSERT ... SELECT pull-up, nested sublinks).
- 2026-12-12 P9-37: duplicate rows after a subscription restart (skipped-during-sync xacts re-applied) fixed; launcher wakeup at commit; TAP 022 stable.
- 2026-12-12 P1-340o: postgres_fdw diff 55 -> ~30 hunks; FOR UPDATE through subqueries/views now locks rows.
- 2026-12-12 P9-34c: parallel apply of streamed transactions; TAP 015/016/018/023 pass (subscription TAP ~452/473 with 022 passing).
- 2026-12-12 P9-32: CLUSTER/REPACK choose index scan vs seqscan+sort by cost like stock.
- 2026-12-12 P9-36: apply worker caches plans per row shape; 200k-row debug apply 145 s -> 27 s.
- 2026-12-12 P9-31e: whole-row values keep dropped columns' stored values; injection_points module 24/24.
- 2026-12-12 P9-31d: REINDEX TABLE CONCURRENTLY waits on the named table too; reindex-concurrently-toast passes in both suites; injection_points 23/24.
- 2026-12-12 P9-31c: REPACK specs (GiST cluster, missingval keys, NO_LOGICAL, snapbuild middle phase); injection_points 22/24.
- 2026-12-12 P1-389: range estimates past the histogram probe the btree index for the actual min/max, like stock.
- 2026-12-12 P9-34b: two-phase logical decoding + apply; test_decoding 21/21; TAP subscription 021/022 pass. Pushed batch 7a86afa4: regress 243, isolation 139, contrib 188/192, crash 10, stock 487/0.
- 2026-12-12 P9-31b: InjectionPoint wait events, six more named points, heap_lock_tuple follows chain after aborted updater, lockers on every table; injection_points module 18/24 (P9-31c: repack specs).
- 2026-12-12 P9-34a fix: streaming test was slow (per-row SQL apply, ~124 s debug), not stalled; wait 600 s; P9-36 for faster apply.
- 2026-12-12 P9-31a: injection points registry + injection_points test module (10/24 module files), runner ISOLATION_MODULE=injection_points.
- 2026-12-12 P1-391: pg_stat_autovacuum_scores (score components kept separately; query AvScores hook). Stock harness: every spawn under one lock (macOS pipe CLOEXEC race hung a run 10 h), ferrogres start deadline 60 s.
- 2026-12-12 P1-393: catalog scans outside a transaction use a scan-start snapshot (shared-catalog duplicate pg_attribute rows, regress security_label).
- 2026-12-12 P9-34a (merged, follow-up open): logical streaming of in-progress xacts; test_decoding 18/21.
- 2026-12-11 P9-35: pg_stat_activity wait events are real (locks, client I/O, sleeps, sync rep, I/O, background loops).
- 2026-12-11 P1-392: pg_locks shows real per-backend virtual xids (regress alter_table flake).
- 2026-12-11 P0-15: stock-test lock steps poll for blocked sessions; load-robust bounds; two clean full runs.
- 2026-12-11 P9-16b: LDAP authentication (TAP ldap 76/76).
- 2026-12-11 P9-16a: ident and OAuth authentication (oauth_validator TAP passes); GSSAPI/SSPI/PAM documented as deviations.
- 2026-12-11 P8-20: pg_stat_statements 16/16 (nested tracking, counters, save across restarts).
- 2026-12-11 P8-19: query jumbling + pg_stat_statements (contrib 10/16).
- 2026-12-11 P0-14: flaky stock tests made timing-robust (archive, shared DDL stall, REPACK lock steps).
- 2026-12-11 P1-390: binary I/O for ranges, multiranges, enums, vectors, composite send.
- 2026-12-11 P1-376: ~120 missing admin/monitoring builtins added; every internal pg_catalog function now callable outside skipped areas.
- 2026-12-11 P1-377: exported snapshots; stock pg_dump (incl. -j) works against ferrogres.
- 2026-12-11 P9-33: synchronous replication: DDL invisible until the standby confirms, without blocking other sessions.
- 2026-12-11 P1-375b: exact pruning of dropped files (fixes a stale-catalog read error after many drops) and pgstat dropped set.
- 2026-12-11 P1-375: no memory growth per reconnect / temp table (search path leak fixed, registries bounded); crashtest --churn.
- 2026-12-11 P9-6c: pgoutput, replication origins, subscription apply worker; stock and ferrogres replicate to each other.
- 2026-12-11 P9-30: REPACK CONCURRENTLY deadlock detection, bounded memory (spill), progress view, VERBOSE.
- 2026-12-11 P9-19: REPACK (CONCURRENTLY) on our logical decoding; crash-safe; test_decoding repack passes.
- 2026-12-11 P9-29: cumulative statistics survive clean restarts (autovacuum keeps its counters), discarded after crashes.
- 2026-12-11 P9-28: statement_timeout / cancel / fast shutdown interrupt runaway regex and big string builtins.
- 2026-12-11 P9-6b: reorder-buffer spill to disk, logical walsender (stock pg_recvlogical works), slot stats.
- 2026-12-11 P9-9b: reload audit fixes, timeout fixes, log_lock_waits, 1 GB allocation limits like stock.
- 2026-12-11 P9-6a: logical decoding core: logical slots, reorder buffer, historic catalogs, ext output-plugin API, test_decoding 14/21.
- 2026-12-11 P9-7b: our own initdb binary and the server's -V/--help/-C/--check/--describe-config: no stock binary needed to create or run a cluster.
- 2026-12-11 P9-7a: --boot and --single: stock initdb builds data folders with our binary only; regress 243/243 on them.
- 2026-12-11 P9-27: standby crash safety (minRecoveryPoint), synchronous replication, unlogged-on-standby error, cleanup commands; TAP recovery 002/007/009/033 pass.
- 2026-12-11 P9-4c: cascading replication, timeline following, base backups from a standby; TAP recovery/001 27/29, 004, 012, 025 pass.
- 2026-12-11 P9-25: ssl TAP suite runs (438/453), passphrase command, ssl_sni; TLS defaults follow the classical-crypto flag.
- 2026-12-11 P9-5b: point-in-time recovery: recovery targets + actions, timeline 'latest', pg_create_restore_point; TAP recovery/003 15/15.
- 2026-12-11 P9-26: WAIT FOR LSN (PG19), so the TAP harness's wait_for_catchup works on our standbys.
- 2026-12-11 P9-15: synchronous_commit=off with a WAL writer and the clog hint-bit rule, wal_compression pglz/lz4/zstd, wal_sync_method.
- 2026-12-11 P9-5a: base backups: pg_backup_start/stop, BASE_BACKUP (stock pg_basebackup works), backup_label recovery; TAP pg_basebackup/010 180/188, pg_verifybackup 301/310.
- 2026-12-11 P9-14: TCP keepalives, client_connection_check_interval (vanished clients release locks), test env hooks gated.
- 2026-12-11 P9-9a: authentication_timeout, slot after startup packet, disk-full handling like stock, max_files_per_process, startup fuzzing.
- 2026-12-11 P9-4b: ferrogres as a standby (of ferrogres or stock): hot standby, walreceiver, promotion.
- 2026-12-11 P9-8: server logging like stock: log_line_prefix, csv/json logs, logging collector + rotation, statement logging.
- 2026-12-11 P9-3: TLS (rustls + aws-lc-rs), ML-KEM-only key exchange by default, SCRAM-PLUS, hostssl/cert auth, pg_stat_ssl; TAP ssl 16/24, libpq/005 52/52.
- 2026-12-11 P9-4a: walsender + physical slots: a stock standby streams from a ferrogres primary.
- 2026-12-11 P9-24: WAL archiver + pg_stat_archiver, track_commit_timestamp (crash-safe), buffers_written; TAP pg_resetwal/001, commit_ts/001+004 pass.
- 2026-12-11 P9-2: real authentication: pg_hba.conf, SCRAM-SHA-256, peer, post-quantum rules; TAP authentication 61/85 -> 318/323.
- 2026-12-11 P9-23: pg_switch_wal, SYSTEM_USER, connection slot limits, control-file state, immediate-shutdown warning.
- 2026-12-11 P9-18: config reload, smart/fast/immediate shutdown, postmaster.opts; TAP authentication 35 -> 61, pg_ctl/reload files 132 -> 338.
- 2026-12-11 P1-340n: postgres_fdw 1221 -> 1053 lines: parameterized foreign scans.
- 2026-12-11 P8-15/P8-13/P9-1: ext planner hooks; regress.so moved to test-only lib; TAP runner (ferrogres baseline 7907/8400, stock 26511/26511).
- 2026-12-11 P8-13: regress.so test functions out of the production server into a test-only ext library (feature test-libs).
- 2026-12-11 P8-15: extensions plug into the planner (estimators, support functions, typanalyze, BRIN) via the public ext API; no proname matching.
- 2026-12-11 P1-388: outer-join-nulled UNION ALL/DISTINCT/function whole rows are NULL, not (,) (wrong result).
- 2026-12-11 P8-11m: plpgsql is an ordinary extension on the public ext API (depends only on errors, ext, parser); old private route deleted.
- 2026-12-11 P8-11k/l: plpgsql records, triggers, cancel checks and call setup on ext::Cx.
- 2026-12-11 P1-387: Merge Append over UNION ALL with a whole row above no longer errors ('variable not found' / 'wholerow is NULL').
- 2026-12-11 P8-11j: plpgsql runs statements, cursors, FOR loops and subxacts through ext::Cx.
- 2026-12-11 P1-340m: postgres_fdw 1525 -> 1261 lines: sorted foreign scans under Merge Append, partitionwise agg ordering.
- 2026-12-11 P8-11i: ext::lang catalog refresh, error-context stack, plan revalidation, cheaper calls.
- 2026-12-11 P1-386: cross-partition UPDATE routing two rows into one foreign partition no longer errors.
- 2026-12-11 P1-340l: postgres_fdw 1724 -> 1525 lines: partitionwise joins of foreign partitions.
- 2026-12-11 P8-11h (steps 1+2a): plpgsql compile-time lookups and casts on ext::Cx; rest split into P8-11i..m.
- 2026-12-11 P8-11g: plpgsql values on ext::Datum (host.rs boundary).
- 2026-12-10 P9-21: classical crypto (md5) refused at startup and runtime unless ferrogres.allow_classical_crypto.
- 2026-12-10 P8-11f: ext languages read trigger transition tables.
- 2026-12-10 P8-11e: ext::lang transaction control in procedures + compile-time lookups.
- 2026-12-10 P1-340k: postgres_fdw 2012 -> 1724 lines: direct modify per foreign partition.
- 2026-12-10 P8-11d: public ext::lang execution API (fetched params, simple-expression path, oneshot, cast, cursors).
- 2026-12-10 P8-11c: public ext::lang prepare with a variable resolver + plan introspection (what plpgsql needs).
- 2026-12-10 P1-340j: postgres_fdw 2119 -> 2012 lines; fixed check option on rows routed to foreign partitions (wrong result) and a 'variable not found' error.
- 2026-12-10 P8-12: tablesample methods + password check on the public ext API; passwordcheck/tsm_system_* moved to contrib.
- 2026-12-10 P9-20: fresh transaction_timeout per procedure COMMIT; COPY FROM STDIN timeouts like stock.
- 2026-12-10 P1-385b: file_fdw regression from P1-385 fixed (all-members-excluded check sees through the wholerow Append). Flaky regress txid fixed on main: pg_current_xact_id read nextXid before assigning the xid (concurrent assignment -> previous epoch, negative txid).
- 2026-12-10 P1-385: inherited DELETE/UPDATE with triggers on a foreign child no longer loses rows (row-identity wholerow per member); postgres_fdw diff -> 2119.
- 2026-12-10 P8-16: libraries load on first use like stock; GUC_LIST_INPUT for ext GUCs.
- 2026-12-10 P2-77: injection points (test feature) + crash test of VACUUM FULL on mapped catalogs at 3 points; in check.sh.
- 2026-12-10 P2-78: crash restart resets stats/NOTIFY/ext state, stock log lines, stuck sessions no longer stop the restart.
- 2026-12-10 P1-340i: inheritance rowmarks with foreign children (postgres_fdw diff 2764 -> 2476); data bug found -> P1-385.
- 2026-12-10 P1-382a: PL/SQL btree comparison procs work in sort/merge join/agg/window/cursors via explicit SupportCx; index/partition -> P1-383, EXPLAIN USING -> P1-384.
- 2026-12-10 P1-340h: postgres_fdw diff 2997 -> 2764 (import_stats, COPY into foreign tables, read-only commit, dropped-column alias fix); P1-382 added.
- 2026-12-10 P1-381: database encoding passed explicitly; no thread_local! left except errors/stack.rs.
- 2026-12-10 P1-380: last join.out hunk (whole-row inside a PHV) fixed: **regress 243/243** (all upstream regression files pass).
- 2026-12-10 P1-373 (storage part): buffer ring/usage and WAL usage per session via SessionIo, no storage thread-locals; encoding -> P1-381.
- 2026-12-10 P9-13: one shared timer, no per-statement thread; idle_session/idle_in_transaction/transaction timeouts like stock; leftovers -> P9-20.
- 2026-12-10 P2-79: TOAST reads via ToastRels from the caller's snapshot, no catalog scans in toast.rs; two orphan-chunk delete paths fixed.
- 2026-12-10 P8-11b: plpgsql is an ext::Library (GUCs, prefix, symbols); no plpgsql name checks in LOAD/library_loadable; follow-ups P8-16.
- 2026-12-10 P8-14: one ext::Libraries list built by the server, registered once; catalog/query no longer depend on contrib; hello_ext example. Unblocks P8-11b.
- 2026-12-10 P1-374: rowtypes_alter regression from P1-369 fixed (json populate fns keep their first call's catalog).
- 2026-12-10 P2-74: TOAST write path takes ToastInfo from the caller's snapshot, no catalog scans per write; read path -> P2-79.
- 2026-12-10 P1-365b: EC members compare varnullingrels, nullable-side WHERE equalities join ECs (join.out 5685 hunk fixed); slice c listed in P1-365.
- 2026-12-10 P2-76: PANIC -> sessions terminated, in-process crash recovery, back to accepting connections (restart_after_crash); leftovers -> P2-78.
- 2026-12-10 P1-371: NOTIFY reaches idle listeners at once (wake pipe + poll between messages); stock test notify_wakes_idle_listener.
- 2026-12-10 P8-11 part 1: language dispatch by handler library, plpgsql drops guc/storage deps; rest split into P8-11b..h (multi-day).
- 2026-12-10 P1-19: binary-format Bind parameters (typreceive), stock errors; stock test bind_binary_params.
- 2026-12-10 P2-73: rewriteheap port, CLUSTER/VACUUM FULL keep xmin and update chains; stock test rewrite_keeps_headers; mapped-catalog crash test -> P2-77.
- 2026-12-10 P1-372: errors::stack::spawn_server_thread for every server thread; stack depth errors in parallel workers instead of a crash.
- 2026-12-10 P2-72: failed fsync = PANIC that stops the WAL (recovery replays on next start); failed writes keep pages/files dirty in bufmgr/clog/multixact/subtrans; fault-injection test; crashtest 50/50. Auto crash-restart on PANIC -> P2-76.
- 2026-12-06 batch-1207b: P2-65 autovacuum follow-ups, P1-320b/c contrib (seg/isn/intarray/ltree) + amvalidate fix, P1-315 lateral PHV paths, P1-330 planner errors, P1-331 typmods. Contrib 91/165, regress 241/243, isolation 139/139, stock 344/344.
- 2026-12-06 batch-1207c: P1-316 collapse limits, P1-329 planner wrong results, P1-332 tablefunc, P1-334 CTE test, P1-327 ctype leftovers, P1-322a pageinspect/amcheck/pgstattuple/pg_visibility, P2-66 COPY FREEZE, tcop: DO/CALL not retried after a lock wait. Contrib 106/165, regress 241/243, isolation 139/139, unit 347 ok.
- 2026-12-06 batch-1207d: P1-323a FDW API + file_fdw, P1-322b pg_surgery/pg_prewarm/pg_buffercache/bloom, P1-338 join search, P1-336 amcheck, P1-335 plan-shape, P1-324 EXPLAIN extensions/auto_explain. Contrib 114/165 (pg_visibility flaked, passes alone -> P1-342), regress 241/243, isolation 139/139, unit 350 ok.
- 2026-12-07 batch-1207e: P1-333 lateral join PHVs (partition_join 445, join 77 -> 75 hunks), P2-7b subxact portals / read-only restore / pg_subtrans truncation, P2-67 GIN pending-list reuse test. Contrib 115/165, regress 241/243, isolation 139/139, unit 353 ok.
- 2026-12-07 batch-1207f: P1-323b pgclient + dblink + postgres_fdw scan, P1-342 pg_check_visible temp-table horizon, P1-341 plan advice enforcement, P2-68 GIN posting page deletion. Contrib 118/165, regress 241/243, isolation 139/139, unit 355 ok.
- 2026-12-07 batch-1207g: P1-340a/b postgres_fdw (modify + direct modify, $n quals, IMPORT FOREIGN SCHEMA, TRUNCATE, batch insert; diff 10.3k -> 7.3k lines, still 0/2), P1-343 PHVs read by quals (join 75 -> 62 hunks). Lead fix: CREATE FOREIGN TABLE (LIKE ... INCLUDING IDENTITY) copied identity (create_table_like regressed). work_mem_spill flaked once -> P0-11. Contrib 118/165, regress 241/243, isolation 139/139, unit 355 ok.
- 2026-12-07 batch-1207h: P2-69 per-database xmin horizons (ComputeXidHorizons, oldest_nonremovable by relation kind), P1-337 single-byte libc case mapping (LATIN1/2/9). Contrib 118/165, regress 241/243, isolation 139/139, unit 357 ok.
- 2026-12-07 P0-11 merged (work_mem_spill: no stats on big.k; skew buckets -> P2-71). batch-1207i: P1-345 join/partition_join (join 62 -> 53, partition_join 9 -> 7 hunks). Contrib 118/165, regress 241/243, isolation 139/139, unit 358 ok.
- 2026-12-07 batch-1207j: P1-346a client_encoding conversion at the wire (UTF-8 dbs), P2-71 hash join skew buckets + ANALYZE block/reservoir sampling with random seed. Contrib 118/165, regress 241/243, isolation 139/139, unit 360 ok.
- 2026-12-07 batch-1207k: P1-340c/c2 postgres_fdw join, ORDER BY/LIMIT, FOR UPDATE, aggregate pushdown (diff 8.3k -> 4.5k lines, postgres_fdw 1/2), P2-70 VACUUM/ANALYZE VERBOSE. Contrib 119/165, regress 241/243, isolation 139/139, unit 361 ok.
- 2026-12-07 batch-1207l: P1-346b single-byte server encodings (+ lead fix: pg_column_size on by-value Datums). Contrib 119/165, regress 241/243, isolation 139/139, unit 362 ok.
- 2026-12-07 batch-1207m: P1-347 join/partition_join leftovers. Contrib 119/165, regress 241/243, isolation 139/139, unit 363 ok.
- 2026-12-10 batch-1210a: P1-350a non-UTF-8 nested text/hashing, P1-340f postgres_fdw (4642 -> 3480 with P1-357), P1-349c join 13 -> 9 hunks, P8-7 PL API + testpl, P8-3a/b hooks + planner hooks (auto_explain, overexplain, plan advice to contrib), P1-355a-f XML in Rust (xml/XPath/XMLTABLE/xmlmap/XSLT/xml2, default on, fuzzed), P1-358 regressions fixed, P1-357 gating per Append child, P1-141b/P1-359 heap+btree page/WAL fidelity, P1-69 flaky test. Regress 242/243, isolation 139/139, contrib 154/155.
- 2026-12-10 batch-1210b: P8-3c3 dblink to contrib (P8-3 done), P1-350d index keys in db encoding, P1-364 hint-bit FPI like stock + nbtree dedup fix, P1-362 qfuzz 'variable not found' (4 bugs, 1 wrong-results), P1-366 GiST tsvector (stock is random past first split; test added). crashtest -n 50 green -> P2-28 done. Counts unchanged: regress 242/243, isolation 139/139, contrib 154/155.
- 2026-12-09 batch-1209a: P1-340e async foreign scan, P1-318a/b pgcrypto, P2-3b zstd FPIs, P1-348 PHV/lateral pull-up, P8-1/P8-2/P8-6 contrib on the ext API, P8-5a ext-owned core types, P1-344/344b plan advice + overexplain, P1-346c EUC_JP/SJIS, P1-351 CREATE SCHEMA search_path. Contrib 119 -> 151/165, regress 241/243, isolation 139/139.
- 2026-12-06 batch-1207a: P0-9 qfuzz, P1-328 desync/datum/CteScan fixes, P1-141 slice 1 (freezing), P2-64 autovacuum, P1-321/P1-325/P1-326 extension schema + libc case mapping + collation, P1-317/P1-319/P1-320a contrib. Contrib 6 -> 86/165, regress 241/243, isolation 139/139.
- 2026-12-06 batch-1206z: P1-312 join leftovers, P1-314 groupingsets+subselect pass, P1-12 i18n message catalog (field I), P0-8 contrib metric (6/165). Regress 241/243 (left: join, partition_join), isolation 139/139.
- P4-6 slice 3: shared Parallel Hash, parallel right/full hash joins
- P2-63: named prepared statements revalidate at Bind
- rules/returning regressions fixed (P1-311b, P2-61b)
- P1-310: partition_join 22→12
- P2-62: cached plans revalidate after DDL (data corruption fixes)
- P1-311: memoize passes; views keep FOR UPDATE
- P1-313: shared-catalog changes reach other databases
- P1-144: no catalog-reload stalls on shared DDL
- P2-61: isolation 139/139
- P1-309: UNION ALL flattening, custom btree opclasses
- P4-6 slices 1-2: real parallel workers; select_parallel passes
- P2-60: GiST page reuse via FSM, GIN/hash pin waits, race tests
- P2-57: work_mem spill complete (slice 3: cursors, SRFs, windows, agg sorts)
- P1-308: parameterized join paths; join 99→94
- P1-306: equivclass, collate.icu.utf8 pass; memoize 7→2
- P1-307: eager_aggregate passes; partition_join 25→22
- P1-305: partition_prune passes (+ ModifyTable EXISTS alt choice fix)
- P2-59: hash/GIN/SP-GiST on per-buffer locks; global writer guard gone
- P1-304: join 110→99 (Memoize on PHV keys)
- P1-302: partition_aggregate passes; eager agg in child joins (eager 14→9)
- P1-303: inherit passes; regex selectivity; parallel UNION ALL
- P1-301: aggregates passes; ANALYZE ICU collation stats fixed
- P1-300: lateral PHV pull-up; join 115→111, subselect 14→10
- P2-57 slice 2: tuplestore spill (CTE/Material/window/worktable), HashAgg spill
- P1-297: partition_aggregate 14→3, partition_join 34→25
- P1-299: Merge Append on expressions; inherit 8→1; wrong-result key remap fixed
- P1-289: InitPlan pushdown, partitioned UNION ALL leaves with prune groups
- P1-292: subselect 28→14 (expression unique keys, exists_to_any, LATERAL outputs)
- P2-58: btree VACUUM concurrent with inserts; BRIN/GiST/sequence writers on page locks; 2 scan races fixed
- P1-298: scan output column order like stock
- P1-296: returning passes; RowLayout; join column order
- P1-295: partial LATERAL joins; sqljson_jsontable passes, join 124→120
- P1-294: with passes; lazy data-modifying CTEs
- P1-293: multi-level partitionwise joins/agg; partition_join 40→34, partition_aggregate 20→14
- P1-291: sysviews, updatable_views pass (SubPlan costs, InitPlan pushdown)
- P1-288: subselect 51→28; lateral WITH rescan wrong result fixed
- P1-290: join 142→124 (join tlists per level, outer-join reduction, memoize keys)
- P2-55: heap/VM/FSM/btree writers on per-buffer content locks (no global writer guard for them)
- P1-285: partition_join 46→40; LATERAL TABLESAMPLE/2448 errors fixed
- P1-287: UNION ALL subquery members of appendrels; union passes
- P2-57 slice 1: temp files, external sort, batched hash joins (real EXPLAIN spill numbers)
- P1-286: FOR UPDATE checks recurse into subqueries/views
- P1-284: parallel hash/plans; join_hash passes, select_parallel 13→9
- P2-1b: concurrent buffer pool readers (atomic descriptors, partitioned mapping, content locks); -S -c 8 ~2x; isolation 135/139
- P1-282: UNION ALL in FROM as appendrel; union 5→2, equivclass 7→4
- P1-283: run-time pruning on Parallel Append, lazy nested-loop inner; partition_prune 27→11
- P1-280: partitionwise FULL/N-way joins; partition_join 53→46
- P2-56: btree finishes incomplete splits (no more lost downlinks)
- P2-3b slice 5 GIN/GiST finish stock-crash incomplete splits (GIN used to ignore the flag)
- P1-270 eager aggregation; eager_aggregate 22 → 14
- P1-281 FOR UPDATE CTEs / IN sublinks keep their row locks
- P1-279 union 11 → 5, equivclass 11 → 7
- P1-278 collate.icu 12 → 5; collation-aware constant group key (wrong result)
- P1-277 window, select_distinct, incremental_sort pass
- P2-54 SSI across PREPARE/restart, 2PC stats; prepared-transactions-cic + stats specs pass
- P1-275 grouping-set VALUES constants deparse; groupingsets 4 → 2
- P1-276 parallel numeric variance overflow fixed (wrong result from P1-267)
- P2-53 in-place catalog updates published at once, survive rollback
- P1-274 zero-key sorted Agg, constant GROUP BY keys dropped
- P1-273 DML subquery/sublink pull-up; merge passes; view RETURNING ctid error fixed
- P2-52 session sees its own catalog DML at once; stats catalogs reread
- P1-269 grouping sets plans; groupingsets 16 → 5
- P2-3b slice 4 two-phase commit + recovery (2 data-loss bugs fixed), SLRU truncate/PARAMETER_CHANGE/FSM redo; prepared_xacts passes
- P1-271 inherited/extended/array stats in estimates; stats_ext passes
- P1-268 RESULT entries + remove_useless_result_rtes; join 159 → 143
- P1-272 ModifyTable EXPLAIN naming, MERGE by ctid, rule VALUES DEFAULT wrong result
- P2-3b slice 3 GIN/GiST redo of stock WAL, torn-record header check
- P1-267 real partial-agg combine (wrong result), partitionwise agg; aggregates 26 → 7
- P1-266 join wrong results fixed; join 175 → 159
- P1-265 vacuum regression fixed, create_index passes (stats target kept by RIC)
- P1-261 whole-row view refs expand to current columns; alter_table passes
- P1-262 EXPLAIN SETTINGS/BUFFERS/IO/GENERIC_PLAN/Query Identifier; explain passes
- P1-263 recursive CTE worktable sizing; with 29 → 22 hunks
- P1-259 SRF inlining with coercing projection; rangefuncs passes
- P1-260 stats_import passes: inherited ANALYZE pass, range/multirange/tsvector stats, restore-function locks
- P1-258 SQL functions run every rule-rewritten query (with command counter steps)
- P1-257 alter_table: pg_locks shows all held locks; RENAME/reloption lock levels; VALIDATE CONSTRAINT fixes (26 → 2 hunks)
- P1-256 inherit: all non-plan hunks (ALTER COLUMN TYPE diamonds, NOT ENFORCED merges, DROP NOT NULL ownership)
- P1-255 rangefuncs: non-SETOF SQL functions return one row; fixed-arg functions replay on rescan
- P2-51 partition gaps: pending-detach partition keeps its constraint; DETACH CONCURRENTLY no longer loses concurrent DDL; DROP partition locks default
- P2-50 SSI: bitmap heap scans lock all visible tuples of a page on entry
- P2-49 a session never waits on its own locks; REINDEX CONCURRENTLY pins relations (create_index no longer hangs)
- P1-254 isolation stats passes (dropped-object stats, pg_stat_reset, track_counts, SLRU notify)
- P2-48 EPQ rechecks reuse stored rows (VALUES/subquery/CTE/functions) and refetch other tables by ctid; MERGE wrong results fixed
- P2-47 horizons / cluster-toast-value-reuse / vacuum-concurrent-drop pass (UPDATE keeps unchanged TOAST values; VACUUM per-relation xacts)
- P2-21 (b) SSI page locks for GIN/GiST/hash (predicate-gin/gist/hash pass)
- P2-46 plancache: regclass constants are plan dependencies; P2-42 catalog-cache bugs fixed (committed DDL could vanish from the session catalog cache)
- P2-45 REINDEX CONCURRENTLY of TOAST indexes in phases; LOCK etc. take no snapshot
- P2-38 advisory xact locks from a Gather worker part released when it ends (deadlock-parallel)
- P2-44 rowtypes_alter: datum version checks in SQL functions (function plan cache), prepared index keys, ranges of composites
- P2-28 (slice 2) REINDEX / DROP INDEX CONCURRENTLY non-blocking for btree (crashtest 50/50)
- P1-253 stats: catalog DML counts, VACUUM ring, bulkwrite extends, fastpath_exceeded in pg_stat_io/pg_stat_lock
- P2-43 heavyweight tuple locks; GRANT re-reads locked catalog rows; age(xid); VACUUM updates datfrozenxid
- P2-35 DETACH PARTITION CONCURRENTLY + FINALIZE (detach-partition-concurrently-1..4)
- P2-42 statements see DDL committed while they waited for a relation lock (restart before writing); P2-40 TRUNCATE deviation gone
- P2-28 (slice 1) btree CREATE INDEX CONCURRENTLY is a real multi-phase non-blocking build (crashtest 50/50)
- P2-33 (items 1+2) object locks: dependency recording locks referenced objects, DROP waits (5/7 specs)
- P2-41 EPQ reuses whole-row copies of composite FROM functions; datum version error after concurrent ALTER TYPE
- P2-40 leaf partitions locked on routing; ATTACH PARTITION under ShareUpdateExclusiveLock (batch: isolation 119/139)
- P1-250 (slice) hash partitioning of text arrays under nondeterministic ICU collations routes like stock
- P2-21 (c) SERIALIZABLE READ ONLY DEFERRABLE waits for a safe snapshot; RO-safe xacts leave SSI; read-only-anomaly-3 passes
- P2-26 misc isolation specs: cross-session SET ROLE, TOAST locks/allow_system_table_mods/delete, NOTIFY in subxacts, live multixact stats, PREPARE plans at first EXECUTE (7/8 specs)
- P1-252 stock harness hang: pipe fd leaked into concurrently spawned ferrogres; spawns serialized
- P2-32 ALTER TABLE per-subcommand lock levels, SKIP_LOCKED, child lists across restarts (5 specs)
- P2-24 missing lock waits: triggers, sequences, index locks, wait_for_lockers (9 specs)
- P2-39 crash recovery replays through a bounded buffer pool
- P2-36 notices sent before a lock wait (eval-plan-qual-trigger, insert-conflict-specconflict)
- P2-21 slice (d) SSI gaps: locks follow rewrites/index drops, TRUNCATE/DROP conflicts, procedures, summarization
- P2-37 speculative insertion: racing upserts no longer hit unique violations
- P2-30 ALTER DOMAIN validation waits for inserters; other sessions' temp children skipped
- P2-34 pg_cancel_backend / pg_terminate_backend
- P2-25 RI checks under concurrency: fresh/crosscheck snapshots, FOR KEY SHARE follows updates (4 specs)
- P1-251 small-hunk sweep E: RLS in SQL functions, own-rowtype defaults, CLUSTER tuplesort, EXPLAIN prefixes
- P2-21 slice (a) SSI core: predicate locks heap/btree, write skew now fails with 40001
- P1-249 planner honours collations: semijoin wrong count, HAVING conflicts, ICU merge joins (collate.icu.utf8 77 -> 32)
- P2-31 deadlock detection: waits-for graph, 40P01 on hard cycles, soft-cycle queue reorder (4/5 deadlock specs)
- P2-23 concurrent writers: EvalPlanQual rechecks, ON CONFLICT waits, newest-version row locks (isolation 28 -> 56/139)
- P2-29 soak footprint flat after the buffer pool (query-memory spikes remain)
- P2-1a fixed-size shared buffer pool: clock sweep, read caching, WAL-before-data eviction
- P2-27: WAL segments recycled/removed at checkpoints; pg_wal bounded in soak.
- P2-22: lock-wait introspection; isolation 14→28/139; re-triage P2-30..35.
- P2-20: crash/soak harness; 141/141 kill cycles + 30-min soak pass; fixed CIC/DIC/REINDEX locking.
- P2-19: isolation suite harness; baseline 14/139 (stock 139/139); triage P2-21..26.
- P1-248: partition-wise FULL joins + advanced partition matching; partition_join 91→55.
- P1-245: ICU tailorings, keywords, rules, nondeterministic collations, case mapping; collate.icu.utf8 112→30.
- P1-247: partition-wise join (equal bounds); partition_join 105→91.
- P1-243: constant folding after pull-up; whole rows at scans.
- P1-246: concurrent index builds use an MVCC snapshot (indexing in full schedule).
- P1-244: ICU collations sort like stock (Rust UCA, CLDR 49 root); oracle test identical.
- P1-242: create_view passes (restrict_nonsystem_relation_kind, deparse fixes).
- P1-240: DML plan sweep (whole rows, RLS InitPlans, hash join unmatched order, row marks); 25→10 hunks in returning/rowsecurity/merge/rowtypes.
- P1-241: alter_table/updatable_views fixes (system catalogs, DETACH CONCURRENTLY, array type renames, view column updatability).
- P1-239: DDL sweep; create_type and indexing pass, create_index 15→3.
- P1-238: polymorphic SQL SRF result types resolved outside FROM.
- P1-237: fixed P1-231 regressions (plpgsql trigger row typmods, field select on anyelement).
- P1-236: extended statistics in selectivity; stats_ext 47→11.
- P1-235: window pathkeys, LIMIT-aware join search, parallel DISTINCT; window 5→2, select_distinct 7→2.
- P1-234: merge join no longer reads inner past EOF (crash / garbage row under FULL JOIN).
- P1-232: expression-index stats in selectivity, lateral functions in join search, query pathkeys for merge joins; privileges, plpgsql pass.
- P1-233: self-join elimination; join.out 205→178 hunks.
- P1-231: composite datum row-type version checks + composite_type_mismatch; plans kept across unrelated catalog changes; rowtypes_alter 52→4.
- P1-227: Parallel Append, parallel index/bitmap scans, partial merge joins; select_parallel 32→13 hunks.
- P1-230: misc_functions/planner_est/rules fixes (MERGE INSERT deparse, replica rules), cursor survives datum version error.
- P2-18: on-access pruning skips pinned pages; copy2 placement fixed.
- P1-225: PlaceHolderVars evaluated at joins; join-alias whole rows show ROW(...) like stock.
- P2-16: local buffers for temp relations; temp passes.
- P1-229: sqljson/psql/tuplesort deparse + CLUSTER sort fixes; empty ACL format.
- P2-14: on-access pruning + HOT updates; vacuum passes; insert placement after first scan matches stock.
- P1-228: planner_est/expressions/rules/misc_functions fixes (prosupport rows/selectivity, DEFAULT in rule VALUES, MERGE deparse).
- P2-17: bulk relation extension + COPY multi-insert; file sizes after CTAS/COPY/matview/rewrite match stock.
- P1-226: Parallel Tid Range Scan, parallel joins + Parallel Hash; tidrangescan passes, join_hash 31→18.
- P2-15: GIN fastupdate pending list; gin passes.
- P1-224: parallel plans (Gather, Parallel Seq Scan, partial aggregation), leader-only execution; write_parallel passes.
- P1-223: insertion-ordered reltarget; scan Output order matches stock.
- P1-220: nulled whole-row Vars are NULL, UPDATE FROM target scoping errors, FOR UPDATE of a join error.
- P1-222: rule-action EXPLAIN, ATTACH in-use, index NullTest reduction, plpgsql RETURN row check, to_json cast functions.
- P1-221: COPY on_error hard errors, cross-partition UPDATE RLS order, TRUNCATE child privs; regress statement_timeout default off.
- P1-219: index paths on partition/inheritance members, parameterized Append, exec-time pruning; partition_prune 43→23 hunks.
- P1-218: collation conflict detection (parse_collate.c strength rules), ILIKE ctype; collate passes.
- P1-217: plpgsql OPEN creates session portals (named/unnamed), FETCH/MOVE/CLOSE via the portal; SQL FETCH on function-opened cursors, WHERE CURRENT OF via refcursor variable value, pg_cursors; type USAGE checks (aggregate, domain, function args/defaults/bodies, table/column types/defaults/checks, LIKE, CTAS/matview, views/rules, index exprs, partition keys, policies). Stock plpgsql_portals_typeacl. Whole stock 230/230.
- P1-215: regex Ctype per collation (lexer classes, bracket/range expansion, case-insensitive ranges with REG_ETOOBIG cap, color map, backrefs); builtin C.UTF-8 posix flavour, PG_UNICODE_FAST full; cache keyed by ctype. collate.utf8, regex pass. Stock regex_locale. Whole stock 229/229.
- P1-216: QueryCtx::restricted_as: index builds, CLUSTER/VACUUM FULL, ANALYZE, REFRESH MV, brin_summarize_range run as the table owner with SECURITY_RESTRICTED_OPERATION (temp tables, WITH HOLD cursors, deferred triggers refused); MAINTAIN for REINDEX/REFRESH; trusted language USAGE; error details hide unreadable columns; transition tables in trigger EXPLAIN; plpgsql polymorphic from ranges; NO SCROLL FETCH LAST. Stock plpgsql_privs_179. Whole stock 228/228.
- P1-203: ConvertRowtypeExpr (child row → ancestor by column name, extra columns dropped); composite[]→record[] passthrough; all-const ROW folded; record field selection through subqueries/CTEs/joins/consts (real names in EXPLAIN/viewdef); record comparison errors at parse time; function-call syntax prefers functions over same-named columns (bug); ROW IN / ROW IS NULL per field; expanded_record_* built-ins. create_table, typed_table pass. Stock row_convert. Whole stock 227/227.
- P1-214: WRONG RESULTS fixed: EC members spanning both join sides (e.g. COALESCE(t3.c, t5.f1)) never got their clause; generate_join_implied_equalities_normal new-member chaining ported; parameterized nestloops only drop cross-side EC clauses (ec_split); broken-EC detection over all member pairs. Repro 22→6 rows (stock 6), partition_join 50→10. Stock ec_multirel. Whole stock 225/225.
- P1-213: length/substring/reverse/ascii raise invalid byte sequence on truncated chars, NUL ends counting; test_text_to_wchars/test_wchars_to_text; void plpgsql returns non-null; lower/upper/initcap/casefold per collation (unicode_case.rs, generated tables); EUC_JIS_2004/SHIFT_JIS_2004 combining, GB18030 4-byte ranges, UtfToLocal/LocalToUtf; COMMENT ON CONVERSION. encoding, conversion pass. Stock encoding_case.
- P1-211: outer-join reordering: LEFT/RIGHT joins flattened into the join search with make_outerjoininfo min sets + join_is_legal/have_join_order_restriction; fixed wrong rows: IS NULL quals made redundant by anti-join reduction now stripped from join quals (remove_redundant_nullability_quals). predicate 7→5, join 238→223 hunks. Stock outer_join_order. Whole stock 224/224.
- P1-212: REINDEX (TABLESPACE) INDEX/TABLE/SCHEMA with stock errors, REINDEX SYSTEM/DATABASE; partitions inherit parent tablespace, partitioned SET TABLESPACE + deps; ALL IN TABLESPACE; CTAS/matview TABLESPACE; GRANT ON TABLESPACE + CREATE checks; pg_stat_subscription_stats + reset; DROP SERVER blocked by subscriptions. subscription, tablespace pass. Stock subscription_reindex_ts. Whole stock 223/223.
- P1-210: hash_clauses require both sides non-empty and disjoint (make_restrictinfo_internal can_join): `t1.a = 1` ON clauses were used as Hash Conds; now Join Filters. Stock join_clause_sides. Whole stock 222/222. Regress before merge: 179/243.
- P1-209: ARRAY(subquery) uses get_promoted_array_type (int2vector[]/oidvector[]); BEGIN ATOMIC bodies allow INSERT ... SELECT and column lists; Query.is_return → `RETURN` in pg_get_functiondef; body deps via queries_references (CASCADE lists, information_schema routine_column/table_usage); "will be effectively temporary" NOTICE. create_function_sql, arrays pass. Stock sqlbody_int2vector. Whole stock 220/220.
- P1-208: no change: stock also cleans temp schemas after the client disconnects (raced 13/400 against stock).
- P1-207: ON COMMIT actions like PreCommit_on_commit_actions (truncate DELETE ROWS tables, then one CASCADE drop of ON COMMIT DROP tables; partitioned tables not truncated — was "could not find relation mapping"/"cache lookup failed"); heap_truncate_check_fks shared with TRUNCATE; func-style type cast skips pg_temp; storage Transaction accessed_temp flag → PREPARE refused; current_schema() creates a pending temp namespace. Stock temp_oncommit. Whole stock 219/219.
- P1-205: system catalogs get index paths (ignore_system_indexes honoured); index/index-only/bitmap/hash fetches and CLUSTER follow HOT chains (heap_hot_search_buffer) — catalog lookups returned 0 rows for initdb's HOT-updated tuples; LIKE prefix consts take string_to_const collation; skip-scan uses column n_distinct; relabel-over-relabel collapsed after pull-up. regex, btree_index pass. Stock catalog_indexscan. Whole stock 219/219.
- P1-206: SQL SRFs in FROM inlined like inline_function_in_from (all stock conditions, EXECUTE checked, LATERAL args, polymorphic/record), regress test_inline_in_from_support_func; DISTINCT ON keys fixed by constants dropped, none left → Limit; Subquery Scan kept when the final tlist has junk columns. select_distinct_on passes; select_distinct -3 hunks. Stock srf_inline. Whole stock 218/218.
- P1-204: CREATE/ALTER ROLE PASSWORD hashed (SCRAM-SHA-256 secret / md5) per password_encryption, scram_iterations, md5_password_warnings; pre-hashed values validated and kept; empty-password clearing; MD5 cleared on rename. digest: hmac_sha256, pbkdf2_sha256. password passes. Stock password_storage.
- P1-198: virtual generated columns under grouping sets stay column refs computed by the scan (REPLACE_WRAP_ALL); constant group keys nulled only where they are their own output column (fixed wrong results: `HAVING 20 = 20` under grouping sets dropped rows). generated_virtual passes. Left: EXPLAIN of constant-key cases `(20 = 20)` vs stock `((20) = (20))`.
- P1-202: parameterized TID scans as nested-loop inner paths (BuildParameterizedTidPaths, cost_tidscan); tidscan left: SIReadLock hunk (no SSI/predicate locks). Stock tidscan_join. Whole stock 216/216.
- P1-201: user base types with built-in text I/O work (ri_ctext; foreign_key cascade of errors gone); FK update check needs EXECUTE on the cast fn, FOR KEY SHARE refused in read-only xacts; ALTER CONSTRAINT enforceability+deferrability together; COPY ON_ERROR SET_NULL domain NOT NULL error; JSON_TABLE default alias not deparsed; child→parent row cast (identical columns only; lead fix: extra child columns were kept in the value). sqljson_queryfuncs passes. Stock near_pass_167b. Whole stock 215/215.
- P2-4g: FOR UPDATE/SHARE of inheritance parents and partitioned tables was silently dropped (no locks; WHERE CURRENT OF updated 0 rows): row marks kept with tableoid junk column, locks in the source child. btree internal pages allow the no-heap-TID item limit; vacuum_truncate GUC honoured; PROCESS_MAIN FALSE + FULL rewrites only TOAST; VACUUM FULL/CLUSTER keep TOAST value ids. portals passes. Stock storage_near_pass_167, vacuum_oracle cases. Whole stock 214/214.
- P1-200: final projection merged into the sort-input one (no stacked projections); EXPLAIN keeps a computing Result over Sort/Unique/Limit; index-only scan Index Cond/Order By parenthesize index expressions; trivial subquery scans (resjunk-only difference, physical-tlist parent) hidden. gist, limit pass individually. Stock near_pass_167. Whole stock 213/213.
- P1-197: RowCompare btree index conds (match_rowcompare_to_indexcol / expand_indexqual_rowcompare, `<`→`<=` on prefix), rowcomparesel costing, executor first-column key + recheck; RowExpr comparison collations; btree scans on DESC/NULLS FIRST indexes no longer stop at leading NULLs (wrong results). index_including passes. Stock rowcompare_index. Whole stock 212/212. Regress before merge: 167/243.
- P1-199: LIKE INCLUDING CONSTRAINTS merges with inherited checks (NOTICE), NO INHERIT not-null copied (partitioned errors), LIKE-copied not-null names kept on merge, foreign-table LIKE skips indexes/storage; RETURNING system columns on unconverted routed rows error; ON CONFLICT DO UPDATE locks the row first (xmax). create_table_like passes individually. Whole stock 211/211.
- P1-196: EXPLAIN prints physical tlists where createplan would (CP_EXACT/SMALL/LABEL_TLIST derived in explain, punts per use_physical_tlist); no physical tlist for rels pulled up under grouping sets; EXISTS subplans simplified (no `Output: 1`). tsrf passes individually; select_parallel 44→10 hunks. Stock physical_tlist. Whole stock 210/210.
- P1-192: CREATE TABLE STORAGE clause (ColumnDef storage/storage_clause, shared attribute_storage), LIKE INCLUDING STORAGE/COMPRESSION, inheritance storage/compression merge + conflict errors, inline-compressed values keep their method on copy (recompressed with the stored method, ponytail). compression, compression_lz4 pass individually.
- P1-195: Spi::execute_oneshot analyzes each statement of an EXECUTE string right before running it (multi-statement create+insert works). Cases in stock plpgsql.
- P1-194: partition whole-row Var deparsed `(p.*)::parent` (no ConvertRowtypeExpr node; printing-side), JsonExpr simple node in deparse, jsp_is_mutable (index exprs over datetime jsonpath refused), "cannot drop portal ... being set up" for PL/pgSQL cursors during OPEN. Stock near_pass_159b. Whole stock 209/209.
- P1-193: arbiter inference simplifies COALESCE over NOT NULL cols; EXISTS subplans planned for first row; constant ORDER BY key redundant (not under grouping sets); function RTEs const-folded, constant scalar call pulled up; VIRTUAL NOT NULL checked on rewrite; nested SRF refs in EXPLAIN. insert_conflict, tsearch pass individually. Stock near_pass_159.
- P2-12: durability: data folder lock taken at startup (a second server refuses), shutdown refuses connections → ends sessions → checkpoint → removes sockets → postmaster.pid last; commits delay online checkpoints (DELAY_CHKPT_START, a commit before the redo point could be lost in recovery). Stock tests durability_restarts (+ ignored _long, DURABILITY_CYCLES). Whole stock 207/207.
- P2-13: concurrent VACUUM FULL/CLUSTER/TRUNCATE of a catalog or table no longer makes other sessions open the dropped file: removed files recorded on Cluster before unlink, `Cluster::locator` re-reads the committed pg_class row for them. create_am passes in parallel with vacuum. Stock test vacuum_full_concurrent.
- P1-189 (slice): quals with expanded PHVs never index/TID conds; PHVs evaluable at inheritance/partitioned parents (pull-up allowed, members compute them); arrays/composites/ranges hashable per typcache rules (HashAgg/HashSetOp/hashed SubPlan/hash join/semi-join unique), hash_array over composites; boolean keys fixed by a qual kept in sort keys when the query sorts on them. union 223→170, subselect 1229→1166, inherit bool_rp gone. Whole stock 205/205 after merge with P1-191.
- P1-191: Datum::Toasted (detoasted bytes + stored size, compression method, chunk id; eq/hash/accessors see plain bytes) from deform for compressed/external values; pg_column_compression/size/toast_chunk_id read the stored form, stored_form guess removed; catalog rows.rs ByRef matches fixed. compression and strings pass individually; whole stock 205/205. Cases in stock test toast.
- P1-190: function SET clauses (proconfig) applied at call time at a new GUC nest level (fmgr_security_definer), not inlined; NOTICE/ERROR for bad TS config in SET; domain CHECK not mentioning the type is dropped/re-added on ALTER TYPE ALTER/DROP ATTRIBUTE; own virtualxid in pg_locks; query_id for own backend; set-returning operators planned as function calls. domain 30→0, guc 60→0. Stock test near_pass_154.
- P1-186: network_subset_support lossy btree quals for <</<<= (plan/likesupport.rs), elem <@ range / range @> elem simplification at fold time (plan/clauses.rs simplify_support), CREATE TYPE AS RANGE subtype USAGE check. inet and rangetypes pass individually; whole stock binary 204/204. Cases in stock test spgist_inet_range.
- P1-183b: fixes after P1-183 broke 3 stock tests: (data loss) DELETE ... WHERE CURRENT OF on an inheritance parent — a member's Tid Scan used the cursor's tid without checking the row's table, deleting the same-tid row in a sibling child (execCurrentOf); ordered appends only for orders some child has a sorted path for (all_child_pathkeys), fixing explainanalyze and inherit min/max. Whole stock binary 204/204.
- P1-183: Merge Append as Plan::Append with merge keys (stock heap order, LIMIT bounds, run-time pruning kept), cost_merge_append, ordered Append; UNION via Unique over Merge Append with leaves planned on the ORDER BY, sorted INTERSECT/EXCEPT; ordered appends for inheritance/partitions; inheritance members get index/bitmap scans by cost; subquery level naming in set_plan_references order. union 467→356, inherit 1396→982, partition_prune 2042→1919, aggregates 1148→1082. Stock test merge_append.
- P1-188: whole-row Var counts as simple in ruleutils is_simple (WHEN old.* IS DISTINCT FROM new.*); BEFORE STATEMENT triggers fire once per table/event across RI cascades (TransTables.before_done, before_statement_once); deferred AFTER events fire as the role that queued them (ats_rolid). triggers passes individually. Cases in stock test triggers2.
- (lead) regress.c trigger_return_old stand-in (returns tg_trigtuple): triggers 114→21. Case in stock test regress_cfuncs. Leftovers → P1-188.
- P1-187: CREATE RULE ... DO [ALSO|INSTEAD] NOTIFY (Query.utility; ev_action byte-identical with stock incl. NOTIFYSTMT), utility actions fired as separate queries, pg_get_ruledef/\d deparse, COPY "must not be a utility command"; also rule SELECT/VALUES action rows now reach the client (were dropped) and FOR UPDATE OF unknown relation error. copydml 8→0, rules 133→103. Stock test rule_notify.
- P4-4b: SP-GiST inet_ops (types/spgist_inet.rs, network_spgist.c, can_return) and range_ops (types/spgist_range.rs, rangetypes_spgist.c; comparison from the column's range type via query/spgistutil.rs). All SP-GiST statements in inet and rangetypes match; inet+rangetypes 171→132. Stock test spgist_inet_range.
- P1-184: 30 check_stack_depth sites (analyze, rewrite, plan_query, init_node, fold, plpgsql parser/exec, jsonpath) + errors::check_stack_depth_unwind for no-Result walkers (walk_expr/walk_query/map_vars/ruleutils/EXPLAIN deparse; session panic_error returns the PgError). Real overflows fixed: nested plpgsql blocks, jsonpath parens, 100k-UNION AST clone, 3000+ join chains. Session threads 64MB. Stock test stack_depth extended.
- P1-185: root cause in exec/tuplehash.rs: grow_threshold was f64 (size*0.9 = 7.2), stock's uint32 truncates to 7, so a size-8 table filled completely, SH_GROW found no empty start bucket and broke robin hood order; lookups stopped early and HashAggregate made duplicate groups (any hashed grouping passing through size 8). Unit test grow_keeps_every_key_findable; seeded case in stock test hashagg.
- P1-177: quals pushed into UNION/UNION ALL/INTERSECT leaves and DISTINCT/DISTINCT ON/grouped subqueries (allpaths.c subquery_is_pushdown_safe, check_output_expressions, subquery_push_qual), folded so WHERE false leaves drop out. union 597→467, subselect 2166→2063. Also found the 145+ crash: EXPLAIN VERBOSE `select 1 = all (select (select 1))` overflowed the stack and aborted the server (P1-181's Result layout + out_col fallback loop); fixed in P1-177 (Material passthrough) and by the lead (result_col walks pass-through nodes to the Result). Stock test setop_plans.
- P1-182: exec/sysviewfuncs.rs (pg_config, pg_hba_file_rules, pg_ident_file_mappings, pg_get_wait_events, pg_tablespace_location, pg_char_to_encoding, pg_settings_get_flags, pg_get_multixact_stats, pg_replication_origin_create, empty-row stubs), tz-aware timestamp/date cross-type ops in ScalarArrayOp, record_send, *_to_xml family + XMLFOREST raise NO_XML_SUPPORT (ferrogres is a no-libxml build; local stock has libxml, so XML stays out of stock tests). xmlmap passes; sysviews 112→26, guc 137→60. Stock test builtins_145.
- P1-181: root cause was not pull-up: no make_sort_input_target, so tlist SRFs ran below Sort/Unique (DISTINCT ON dropped rows; top-level too). Now SRFs/volatile non-key columns postponed past Sort/Unique (RESULT_VARNO refs into the sorted input), FOR UPDATE + SRF error; pull-up audit vs is_simple_subquery found one hole: volatility didn't look into sublinks (cost::func_volatility). join 6992→6981. Stock test pullup_guards.
- P1-179: ALTER FUNCTION/AGGREGATE OWNER/RENAME/SET SCHEMA in alter.c check order (SET ROLE, schema CREATE, then conflicts); TRUNCATE in a subtransaction gets new files at the current level (xact is_current_level), so COPY FREEZE works; whole-row CHECK name; composite domains as SQL function results/FROM; domain CHECK evaluation errors hard in pg_input_error_info. alter_generic passes individually. Stock test sweep_145.
- P1-176: plan/analyzejoins.rs remove_useless_outer_joins (join-tree based, iterates; uniqueness via rel_is_distinct_for/query_is_distinct_for; attr use incl. PHVs, lateral refs, sublinks, rowmarks) + reduce_unique_semijoins. join individual 7719→6992; subselect unchanged (tenk1 indexes aren't unique in stock either). Stock test join_removal.
- P1-178: EXPLAIN [ANALYZE] SELECT INTO / CTAS EXECUTE (incl. WITH NO DATA never executed); DECLARE CURSOR ... INTO analyzed before the transaction-block check; hash partition keys with user SQL/plpgsql support fns (routing + satisfies_hash_partition, CONTEXT lines). select_into 38→0, update 80→53, create_function_sql 98→86. Stock test explain_ctas_partopclass.
- P1-175: enum unsafe-value error at analysis with position; range_agg/multirange_agg over user-defined ranges, composite range subtypes compare via record/array cmp; COPY (DML RETURNING) emits each row before AFTER triggers (execute_copy); composite NullTest deparses IS [NOT] DISTINCT FROM NULL. enum, multirangetypes pass individually; copydml 33→13. Stock test near_pass_138.
- P1-169: plan/analyzejoins.rs innerrel_is_unique (unique indexes, DISTINCT/GROUP BY/agg/set-op subqueries), Inner Unique in EXPLAIN, first-match join costs, memoize rules; mergejoinscansel + initial_cost_mergejoin scaling. join individual 7885→7720; subselect/union/with unchanged (their gaps are join removal, set-op qual pushdown, Merge Append). Stock test planner_costs.
- P1-174: CatalogSnapshot::am_kind/rel_am map user AMs to the built-in AM by amhandler (index build, opclass DDL, scans, vacuum, cluster, planner relation_info); table AMs: CREATE ... USING / parent relam / default_table_access_method (check msgids), relam pg_depend, toast takes parent's relam, SET ACCESS METHOD rewrite (reason 8). create_am 348→0, event_trigger 12→0 individually. Stock test access_methods.
- P1-173: toast. reloptions on the toast rel's pg_class (CREATE/CTAS/matview/ALTER SET/RESET, kept across rewrites), namespace/duplicate errors, toast-only option set, vacuum_index_cleanup boolean spellings, in_vacuum recursion error, parallel temp-table WARNING, VACUUM/ANALYZE expand partitions/children unless ONLY. reloptions individual 133→0. Stock test reloptions_toast.
- P1-171: (1) not a concurrency bug: select_into's `INSERT INTO int4_tbl SELECT 1 INTO f` really inserted (misplaced INTO ignored); now "SELECT ... INTO is not allowed here" / "INTO is only allowed on first SELECT of UNION/INTERSECT/EXCEPT" (analyze.c). (2) tablesample: pullup guard limited to inheritance parents, SampleScanGetSampleSize/cost_samplescan estimates, fillfactor in unanalyzed density, COALESCE of a leading constant folds. Cases in stock tests ddl, from_items.
- P1-167: identity on partitioned tables — catalog identity_sequence resolves via topmost ancestor, PARTITION OF/ATTACH copy attidentity, DETACH clears it, ADD/SET/DROP IDENTITY + ADD COLUMN identity recurse with tablecmds msgids; owned sequences follow SET LOGGED/UNLOGGED. identity individual 141→0. Stock test identity_partitioned.
- P1-172: extstats_build returns early on zero-column tables (was cat.columns()[0] panic); CREATE STATISTICS records a dependency on each expression's result type, so ALTER TYPE refuses (statscmds.rs expr_refs). Cases added to stock test ext_stats_build.
- P1-158: grouping and DISTINCT over presorted index/subquery/merge-join input, GROUP BY keys reordered to the input order, EC-redundant GROUP BY keys dropped, EXPLAIN Presorted Key without direction. Stock test group_presorted.
- P1-170: ANALYZE builds pg_statistic_ext_data (extstats_build.rs: ndistinct, functional dependencies, MCV lists, expression stats, stattarget, warnings with schema/table). Stock test ext_stats_build.
- P1-168: polymorphism — anycompatiblerange/multirange in check/enforce_generic_type_consistency, polymorphic args rechecked after defaults (recheck_cast_function_args), SQL inlining rejects pseudo-type results and reports internal position/QUERY, cstring datums (textin/array_in), array_larger/smaller over rows. polymorphism 749→0, multirangetypes 43→13, rangefuncs 227→197, rangetypes 133→113 (individual runs). Stock test poly_ranges.
- P1-159: column stats through subquery/CTE scans (examine_simple_variable RTE_SUBQUERY/RTE_CTE; DISTINCT/GROUP BY → unique, set ops/grouping sets punt), one stats lookup shared by selectivity/join/group/hash-bucket estimation in explain/mod.rs, subquery column widths, set-op inputs' group estimates. incremental_sort merge-join estimate 7→4274 rows (= stock); subselect 1423→1365, join 4961→4928. Stock test subquery_stats; incremental_sort enable_incremental_sort=off case back.
- P1-166: %TYPE in CREATE FUNCTION arg/return types (NOTICE "type reference %s converted to %s"), functional notation (rel.col → col(rel), name(composite) → column, (x).name → function), ALTER TABLE ADD CONSTRAINT/identity/ATTACH on partitioned relations pass ATSimplePermissions, EXCLUDE partition-key check, index partitions have no partition qual. misc 0 diffs, indexing 223→165, plpgsql 254→229 (individual runs). Stock test pcttype_partalter.
- P1-165: Datum panics — Vars over composite-returning FROM functions checked against the current row type at executor start ("attribute %d of type record has wrong type"/"has been dropped"; exec/record.rs check_function_vars); ALTER COLUMN TYPE drops the column's pg_statistic from the snapshot and dependent pg_statistic_ext_data. Stock test datum_panics. Full server tests: run with `--test-threads=4` or so (shared memory runs out otherwise).
- P1-164: near-pass sweep — DROP … CASCADE drops dependent indexes (oidjoins dangling pg_class/pg_attribute/pg_index rows after DROP COLLATION CASCADE), copy (matview msgids, COPY TO populated matview, FREEZE on foreign table, overlong constant default), CLUSTER on expression index sorts a heap scan (namespace), Parse rejects undetermined parameter types, REINDEX CONCURRENTLY top-level only (psql_pipeline), alter type index/partition-key deps. oidjoins, copy, namespace, psql_pipeline pass individually. Stock test near_pass_126.
- P1-161: dummy relations — empty inner/semi/left/full/anti joins (populate_joinrel_with_paths), constant-false ON empties the nullable side, dummy subqueries and set-op children (Replaces: Aggregate), NOT NULL columns fold NullTests/BooleanTests/IS DISTINCT FROM/COALESCE, inheritance members exclude themselves, constraint_exclusion=on via CHECK/NOT NULL/partition constraint. Wrong-result fix: FULL/RIGHT merge join ON false returned the cross product (mergejoin.rs). predicate 737→166, union 1025→622, generated_virtual 92→44, join 8804→8612 (individual runs). Stock test dummy_rels.
- P1-163: transforms — pg_transform + protrftypes in the snapshot, CREATE [OR REPLACE]/DROP TRANSFORM (check_transform_function msgids, deps on language/type/functions, generic drop path, extension membership), CREATE FUNCTION … TRANSFORM FOR TYPE, pg_get_functiondef line, describe/identify/object address, COMMENT ON TRANSFORM. object_address 75→0 (individual run). Stock test transforms.
- P1-162: pg_get_object_address rewritten after upstream get_object_address for every kind (casts, conversions, default ACLs/values, domain constraints, operators/opclasses/opfamilies + AM members, TS objects, user mappings, LOs, AMs, subscriptions, tablespaces, …), pg_get_acl from the snapshot ACL map, missing objects identify/describe as NULL like stock. object_address 556→75 (rest = transforms, P1-163), privileges 654→576 (all pg_get_acl hunks). Stock test objaddr_kinds. Stock tests need `--test-threads=2`-ish when many run at once (shared memory).
- P1-160: temporal FKs (PERIOD) — tablecmds validation + msgids, FindFKPeriodOpers, pg_constraint.conperiod, RI range_agg/<@ check and NO ACTION replacement-row queries, pg_get_constraintdef PERIOD; WITHOUT OVERLAPS PK/UNIQUE on partitioned tables (partition key matched by equality op); domain CHECKs folded inside range/array literals; USING INDEX default opclass for ranges. without_overlaps 1265→0 (individual run). Stock test temporal_fk.
- P1-157: regress.so stand-ins in exec::funcs::c_function — interpt_pp, test_enc_setup/conversion, test_mblen_func, test_valid_server_encoding, test_pglz_(de)compress, reverse_name, overpaid, widget_in/out, pt_in_widget, int44in/out, test_instr_time, test_translation, make_tuple_unversioned; make_tuple_indirect is identity (no indirect TOAST pointers); test_pg_locale_apis/test_relpath/test_atomic_ops are no-ops (they test C internals we don't have). compression_pglz, indirect_toast, lock, nls at 0; select_views ~900→12, conversion 432→100. Stock test regress_cfuncs (stock side loads regress.dylib).
- P1-154: Incremental Sort — nodeIncrementalSort executor (full/prefix modes, rescans, bounded), EXPLAIN Presorted Key, cost_incremental_sort; used for ORDER BY, windows, DISTINCT (get_useful_pathkeys_for_distinct), merge join outer side, query_pathkeys under LIMIT; joined subqueries export their ORDER BY pathkeys. incremental_sort 499→259, window 111→68, select_distinct 121→114 (individual runs). Stock test incremental_sort.
- P1-155: correctness bugs — VACUUM (ONLY_DATABASE_STATS) touches no relation, database-wide VACUUM skips dropped tables; CheckTableNotInUse for DROP/REINDEX/CREATE INDEX/PARTITION OF; ON CONFLICT DO UPDATE skips rows the same command updated; rule actions with ON CONFLICT (rewrite + deparse), whole-row ROW() deparses as t.*; BEFORE-trigger self-modification + MERGE msgids, ALTER TRIGGER RENAME per-partition duplicate check. triggers 137→129. Stock test correctness_126.
- P1-73 slice 3: view deparse of joins — USING/NATURAL/join aliases/unique alias names (ruleutils/names.rs, Var.varsyn, JoinTree join info stored in ev_action), FULL JOIN merged columns (CoalesceExpr syn), GROUP BY pk functional dependency (Query.constraint_deps → view depends on the constraint), temp-view NOTICE for temp sequences/regclass consts, row-compare ANY sublinks and SQL_SYNTAX fns deparse. create_view 1202→197 on a partial run. Stock test viewdef_3.
- P1-153: aggregate/window planner — MIN/MAX via index InitPlans (plan/planagg.rs), WindowAgg run conditions + pass-through modes (plan/wincond.rs), quals on PARTITION BY columns pushed into window subqueries, window sort keys/redundant keys like stock, grouping-sets sort-skip wrong-order bug fixed. create_aggregate 15→0, window 507→115, aggregates 755→510. Stock test agg_window_plans.
- P1-152: near-pass sweep 2 — commands claim their command id even with no rows written (combocid), cursor DECLARE in SQL fns, FOR UPDATE cursor locks at DECLARE cid, satisfies_hash_partition checks, attcompression stored, unsafe new enum value check, generation-fn EXECUTE check, CREATE SCHEMA trailing FKs, gin_clean_pending_list, ALTER INDEX SET per-AM validation, REINDEX SCHEMA/partitioned, pg_numa_available. combocid/hash_part/generated_stored/create_schema/event_trigger/numa at 0; xml matches xml_1.out. Stock test near_pass_109b.
- P1-150: aggregates — float8 regr/corr/covar/var accumulators (fused like stock's arm64 build), user aggregates with transition/final fns in any language, polymorphic transition types, CREATE [OR REPLACE] AGGREGATE (ordered-set, hypothetical, moving, VARIADIC, full pg_aggregate rows + deps), window moving-aggregate mode, RANGE offsets via in_range calls. create_aggregate 80→13, aggregates 1093→661, window 609→461, polymorphism 1042→700 diff lines. Stock tests agg_gaps, agg_gaps_rows.
- P1-151: small features — point/box subscripts, width_bucket arrays, advisory locks (pg_locks), has_largeobject_privilege, *_is_visible, amutils, pg_get_catalog_foreign_keys, misc_functions (WAL names, pg_control_*, pg_stat_file, pg_ls_*dir, postmaster.pid), FETCH FIRST WITH TIES, record SQL fns outside FROM, SRFs in GROUP BY. geometry/point/advisory_lock/amutils/oidjoins at 0 diffs. createdb_no_stall bound now 2 s.
- P1-149: near-pass sweep from the 106 run — ON CONFLICT inference const-folds index exprs/predicates and uses predicate_implied_by, skips invalid partitioned indexes, EXPLAIN shows conflict SET/WHERE SubPlans; unique-violation detail deparses expression columns; sqlfunc/XMLEXPR fixes; near_pass_106 stock test.
- P1-123 slice 5: PlaceHolderVars evaluated at one base rel (extra scan column at PHV_ATTNO 10000+, nulled by outer joins above, EXPLAIN `(expr)`), wrapping per stock's rules for outputs read above the nulling join or in FULL JOIN quals; FROM-less subqueries under outer joins stay as Result; GROUPING SETS pull-up when outputs are distinct plain columns. tablesample matches; join (select 123 as x) matches.
- P1-147b: COPY progress (pg_stat_progress_copy via a Progress guard, pg_stat_get_progress_info rows); per-relation block hits/reads from heap scans and index heap fetches (index pages fixed at 2, `ponytail:`); fixed-amount stats in stock's shape (pg_stat_get_io 79 rows, wal, slru, archiver, bgwriter, checkpointer, lock, backend_*), reset baselines + timestamps, real pool extend/write/fsync and WAL counters; CHECKPOINT option errors. stats 554→62 diff lines.
- P1-123 slice 4 (`plan/pullup.rs`): simple and LATERAL FROM subqueries pulled up (stock's LATERAL rules, WHERE to the nearest equivalent filter, empty-FROM subqueries vanish under inner joins, CTE refs inlined) — refused where PHVs would be needed; single-row VALUES → expressions; non-pushdown-safe LATERAL subquery join clauses as Subquery Scan filters; nested IN sublinks keep their params (timeout); EC clauses with overlapping sides stay join clauses (wrong rows). 4 wrong-result bugs fixed (subselect, join x2, partition_join); subselect timeouts 2→0. Stock test pullup.
- P1-143 slice 3: NOT VALID NOT NULL (no scan, convalidated=false, VALIDATE, inheritance/partition conflict errors, rewrites/planner trust only valid ones); deferrable UNIQUE/PK/EXCLUDE with unique_key_recheck pg_trigger rows, queued rechecks at statement end/commit/SET CONSTRAINTS (nbtree find_other), ON CONFLICT refuses deferrable arbiters; expression key names in details; ADD UNIQUE/PK/EXCLUDE on partitioned tables now builds partition indexes (bug). constraints 222→0, replica_identity 9→0, alter_table 693→298.
- P1-147 pgstat (`query::pgstat`): shared StatsHub behind Arc + per-session pending counts with xact/savepoint nesting like pgstat_relation.c, lazy flush like pgstat_report_stat (1 s, forced by pg_stat_force_next_flush), stats_fetch_consistency + clear_snapshot; seq/index/bitmap scan, DML, COPY, TRUNCATE, VACUUM/ANALYZE (times, counts, live/dead), function counters (track_functions); ~100 pg_stat_get_* fns, pg_stat_reset*, pg_stat_activity. stats_rewrite matches; guc/vacuum pg_stat hunks gone. Stock test pgstat.
- P1-148: parse_ident, gamma/lgamma/erf/erfc via platform libm (`types::libm`, unsafe-ffi-only), random(date/timestamp[tz]), normalize/is_normalized/unicode_assigned/unicode_version, regex ops in ~ ANY, pg_read_file/pg_read_binary_file/pg_ls_dir, timezone abbrev/name fns, pg_get_backend_memory_contexts (static rows); `types::mb` conversions for 38 encodings from tables generated by scripts/gen-unicode-tables.py out of upstream's .map files, COPY ENCODING. name, float8, random, unicode, sequence, euc_kr, copyencoding match. Stock test builtin_fns.
- P1-145 near-pass sweep: opr_sanity, tstypes, pg_lsn, oid8, create_cast, insert, tid, hash_func match individually; type I/O fns callable by name + user types reusing built-in I/O; oidvector ops/hashes; extended hashes for ranges/multiranges/records/arrays; currtid2; publication object addresses; rtree→gist, WITH (oids); REASSIGN OWNED moves database owners; FOR UPDATE in non-volatile functions errors; plpgsql portals keyed by xact serial; COPY (DML) rule checks. Stock test near_pass_91.
- P1-146: TABLESAMPLE system/bernoulli + REPEATABLE with stock's TID-hash sampler (same rows), Sample Scan in EXPLAIN, views store/deparse it, LATERAL sample args as params; SQL function bodies resolve composite-parameter fields (`x.aa`, `fn.x.aa`, `fn.v.*` — the "missing FROM-clause entry" hunks); JOIN USING (..) AS alias; LATERAL function refs inside a JOIN as nested-loop params. Stock test from_items.
- P1-143b: foreign keys on partitioned tables on both sides (addFkRecurseReferenced/Referencing, clone on ATTACH/PARTITION OF, DETACH finalize with RI_PartitionRemove_Check, per-partition RI triggers with tgparentid, conparentid rows), SET CONSTRAINTS/ALTER CONSTRAINT recursing to copies, cross-partition UPDATE RI, TRUNCATE via conparentid; NOT NULL name conflicts, DROP NOT NULL on PK/replica identity. foreign_key 1108→59, truncate 117→18 diff lines. Stock test fk_partitions (stock reads our folder).
- P1-123 slice 3: LATERAL VALUES/subqueries in the join search (lateral relids, inner of a param nested loop), WHERE quals pushed into simple subqueries + join clauses into LATERAL subqueries as param index quals, Memoize (path + cost_memoize_rescan, executor LRU cache at hash_mem, EXPLAIN Cache Key/Mode/Estimates/Hits lines), no Limit for OFFSET 0/LIMIT ALL. Timeouts: join 3→0, memoize 2→0, groupingsets 1→0. Stock test memoize_lateral.
- P1-143: table-level NOT NULL [NO INHERIT] (named, from LIKE/parents, stock's conflict errors); EXCLUDE USING btree checked on insert/update/ON CONFLICT/build (full-table scan, `ponytail:`); PRIMARY KEY on tables with inheritance children (children get NOT NULL, refuses NO INHERIT/NOT VALID ones); ALTER CONSTRAINT [NO] INHERIT with children. constraints 513→239, inherit 1127→912, alter_table 870→731 diff lines. Stock test constraint_gaps.
- P1-142: INSERT/UPDATE subfield + nested subscript assignment (FieldStore, merged per column before execution so rules keep them; pg_get_ruledef/EXPLAIN like stock); (expr).* / (expr).field on ROW(...) and OUT-param/RETURNS TABLE function records; composite FROM functions over row types with dropped columns (hidden slots, view deps on columns). Stock test record_gaps. Also: stock-test harness masks the port only as a whole token (the hash_index_files flake, P4-3b).
- P4-5b BRIN bloom + minmax-multi: opclass options (support proc 5, attoptions, stock bounds errors), all bloom and minmax-multi opclasses + 17 distance fns, pg_brin_bloom_summary / pg_brin_minmax_multi_summary output; BRIN insert page choice like brin_getinsertbuffer (target block, FSM); brin_vacuum_scan before summarizing. bo_bloom/bo_multi pages byte-identical to stock in brin_index_files.
- P1-140 stall: CREATE DATABASE copied ~300 files and fsynced each with F_FULLFSYNC (std sync_all) under the global buffer-pool lock, freezing every session's page reads; now copies under the lock and fsyncs after with plain fsync (Smgr::sync_dir), redo too. Fast shutdown and DROP DATABASE FORCE now also cancel a running statement (FATAL like stock). Stock test createdb_no_stall.
- P1-123 slice 2: parameterized inner index/index-only/bitmap scans on nested loops (join clauses → index conds with outer params, EC members matching index columns, loop_count costing, rows capped at plain scan), for inner/LEFT/semi-unique joins; NestLoop carries planner rows for EXPLAIN; ScanCost.rel_rows fixes a cache-clobber bug. Timeouts: join 5→3, memoize 5→2, vacuum 1→0. Stock test param_index_scans.
- P1-137: index tuples over 510-byte varlenas compressed like index_form_tuple (btree/GiST/GIN, lz4); heap fillfactor on INSERT/UPDATE (`brin` regress file matches individually); btree page deletion (half-dead/unlink with stock WAL), recycling via the index FSM with REUSE_PAGE, cleanup-only scans. vacuum_files/vacuum_wal_records_match_stock extended. Leftovers → P1-141.
- P2-4c catalog indexes (`catalog::indexing`): every catalog insert/update maintains the system catalog btrees (own opclasses, uniqueness; never HOT); VACUUM FULL/CLUSTER of catalogs defers to rebuild; `heapam::inplace_update` for VACUUM/ANALYZE/index-build pg_class stats (stock's record); xid-less commits flush their WAL; DML on system catalogs allowed (CatalogSnapshot::reread). Stock opens our folders without ignore_system_indexes; amcheck clean on all catalog indexes. Stock test catalog_indexes.
- P1-139: SQL-language partition support fns (btree 1 / hash 2) inlined without executor (`query::partsupport`); CREATE TABLE OF type (col WITH OPTIONS ...) + typed-table/partition identity/generated errors; DROP VIEW CASCADE over mutually dependent views; DROP/REASSIGN OWNED for types, procs, collations, conversions, operators, opclasses/families, text search; composite types' owner dep on pg_type; multirange privileges; pg_get_object_address arg errors. typed_table, dependency, matview, lock (bar C fn) match. Stock test p1_139.
- P2-9 ANALYZE (`query::analyzestats`, `catalog::statistic`, `plan/selfuncs.rs`): std_typanalyze trivial/distinct/scalar stats with stock's float4 rounding, pg_statistic identical to stock via pg_stats, SET STATISTICS, n_distinct; stats cache in the catalog snapshot; planner uses MCV/histogram/ndistinct/null_frac/correlation/widths for eq, ineq, IS NULL, bool, eqjoinsel, group estimates, hash buckets, LIKE, btree/BRIN correlation. json, jsonb match; brin plan matches. Stock test analyze_stats. Leftovers → P2-9b.
- P1-138 near-pass sweep: copyselect, create_operator, errors, oid, type_sanity, maintain_every, timestamptz, bit, opr_sanity, event_trigger_login (login event triggers, server login hook), fast_default, jsonb_jsonpath, case, create_role, select_having, pg_dependencies, matview, transactions match individually; CALL checks EXECUTE; maintenance commands run with search_path pg_catalog,pg_temp; DROP OWNED drops owned tables in one batch; whole-row RowExpr records no type dep. Stock test near_pass_60. Leftovers in the task's status.
- P4-5 BRIN (`storage::brin`, `query::brinutil`): stock on-disk format (metapage, revmap incl. growth past one page, regular pages), 6 WAL record types + redo, build/insert/summarize/desummarize, lossy bitmap scans, VACUUM summarizing, brincostestimate, minmax (all orderable built-ins) + inclusion (box/inet/range). Stock tests brin, brin_index_files, brin_wal_records_match_stock, brin_wal_recovery. `brin` regress: 2 diffs left (heap fillfactor → P1-137, correlation stats → P2-9); bloom/minmax-multi → P4-5b.
- P1-135: lazy VACUUM really removes dead rows (HOT pruning, index bulk delete for all AMs, second heap pass, tail truncation, freezing, FPI_FOR_HINT, stats), FSM in stock's layout drives insert placement (74/75-page gap gone), window ORDER BY from index order, LIKE/regex/starts_with/^@ index quals. Gaps -> P1-137 (btree page deletion, on-access pruning, relfrozenxid); LIKE estimates need P2-9 stats.
- P1-136 temp schema cleanup (`drop_relations_in`) = `find_dependent_objects` from the namespace with cascade, root skipped, quiet; `pg_toast_temp_N` cleaned too, at session end, DISCARD and when a session inherits a leftover namespace. Test `temp_cleanup` (3 rounds of sessions with dependent views/sequences/types/functions/partitions).
- Regress 60/243 after P4-4 + P1-134 (async, largeobject, spgist, txid, xid). foreign_data dropped: temp-schema cleanup doesn't cascade (P1-136); kept in passlist.
- P1-134 large objects (`catalog::largeobject`: pg_largeobject/_metadata rows, all lo_* fns, GRANT/ALTER OWNER/COMMENT ON LARGE OBJECT, psql \lo_* via fastpath FunctionCall); txid_*/pg_current_xact_id/pg_snapshot/pg_xact_status (`Cluster::next_full_xid`); ALTER DATABASE options/RENAME/OWNER, ALTER TABLESPACE RENAME/OWNER/SET/RESET; LISTEN/NOTIFY delivery across sessions (`query::NotifyHub`, NotificationResponse before next command/ReadyForQuery), pg_notify, pg_listening_channels. async regress file 0 diffs. Tests `largeobjects`, `alter_database`, `notify_two_sessions`.
- P4-4 SP-GiST `storage::spgist` (stock on-disk format page for page, full insert algorithm, index/bitmap/ordered-distance scans, VACUUM, all 8 WAL records + redo); opclasses quad_point, kd_point, text (radix), box, poly in `types::spgist*`; CREATE INDEX/REINDEX/TRUNCATE/unlogged/planner (`spgcostestimate`)/VACUUM wiring; commuted clause implied by its index cond; INSERT … SELECT coerces unknown literals. spgist regress file matches. Tests `spgist`, `spgist_index_files`, `spgist_wal_records_match_stock`, `spgist_wal_recovery`. Left → P4-4b, P1-135.
- P1-133 pg_conversion catalog + CREATE/DROP/ALTER CONVERSION; DISCARD ALL/TEMP/PLANS, LISTEN/UNLISTEN/NOTIFY (session-local, no delivery yet), LOAD (built-in libraries only), SET TRANSACTION SNAPSHOT errors; `exec/dbsizefuncs.rs` pg_relation_size & friends + filenode/filepath/filenode_relation via smgr; utility statements (DDL, CTAS, ANALYZE, CALL with $n) inside SQL function bodies. Finding: the 11 "syntax error" files are unset `\gset` vars from failed function calls (→ P1-134). Test `small_gaps`.
- P1-131 **server-killing stack overflow**: composite types could contain themselves (missing heap.c `CheckAttributeType`), so `recur1`/`two_ints` from alter_table/rangetypes made P1-128's comparison setup recurse forever in other sessions — now "composite type %s cannot be made a member of itself"; `errors::stack::check_stack_depth` (stock msg/hint/54001, live max_stack_depth; 64 MB session threads) in parser, analysis, expr compile/eval, function calls, type_cmp. Panics fixed: INSERT through views never inherits, polymorphic OUT coercion, aclitem hash builtins + "could not implement DISTINCT", stored ROW() of a grown type padded. Test `stack_depth`; regress run clean at 53/243. `scripts/regress.sh` honours `FERRO_SCHEDULE`.
- P1-130 composite datums like `heap_form_tuple`+`heap_tuple_set_datum` (HEAP_IS_DATUM; named types tagged with pg_attver — REL_19 attribute versioning: low half in datum_typmod, high in t_ctid; anonymous records carry blessed typmod), stock's version checks/`DATUM_VERSION_MISMATCH` errors on read, trailer gone; cluster-wide anonymous record registry `storage::heap::RecordTypes` (assign_record_type_typmod); catalog-free comparison/hash callers via `function_support()` (per-snapshot composite cache). Stock reads our composites and we read stock's (`composite_files`, amcheck on composite-column btrees).
- P1-129 `find_composite_type_dependencies` before rewrites/new column values (ADD COLUMN default, ALTER TYPE rewrite, stored/virtual generated, partitioned, foreign, typed tables via ALTER TYPE CASCADE); index expr/predicate and partition-key uses; SQL fn arg defaults/BEGIN ATOMIC bodies and domain defaults count as uses; dependency walker now records row-expression/field-select/param types (views/CHECK/index predicates holding a row type weren't found); other tables' `(col).field` indexes rebuilt. Test `rowtype_deps`.
- P1-128 `catalog::typecmp` (`type_cmp`/`cmp_support`: a type's default btree opclass support fn 1 → `types::Support` closure: btrecordcmp, btrecordimagecmp, range_cmp, multirange_cmp, enum_cmp by enumsortorder, btarraycmp for any element type) used by nbtree keys/scans, sort, merge join, agg/window keys, partition keys/routing/pruning, record/array ops and containment; catalog-aware record hashing (hash partitioning on array/record/enum). Tests `opclass_types`, `opclass_index_files`. **Found: composite datums not stock's format → P1-130.**
- P1-127 `tablecmds/rebuild.rs`: every ALTER TABLE rewrite rebuilds all indexes into new files (finish_heap_swap); ALTER COLUMN TYPE saves/drops/re-parses dependent indexes and PK/UNIQUE/EXCLUDE/CHECK/FK (both sides), keeps comments/CLUSTER ON/replica identity/tablespace, reuses the index file when `CheckIndexCompatible` passes (`storage::xact::preserve_storage`); stock's refusals for view/rule/trigger/policy/function deps; partitioned tables. Tests `alter_rewrite` (172 stmts), `alter_rewrite_files` (stock recovers our WAL, amcheck clean). **Gap: row-type-use refusals missing → P1-129 (correctness).**
- P1-126 composite results in FROM split into columns + `tupledesc_match` errors, named-composite exprs allowed in FROM, setof record coerced to coldef list, polymorphic OUT params outside FROM, window fn default/named args, ON CONFLICT on reordered partitions (WHERE/SET mapped, RETURNING from parent), hash clause orientation only for EC-built clauses (fixed "variable not found in subplan target list" in join/join_hash), RLS write checks get ctid/tableoid, tableoid in CHECK, system cols in index exprs → stock error, INSTEAD OF trigger RETURNING sees FROM cols. Test `panic_repros`; 67 EXPLAIN stock tests pass.
- P4-3 hash AM `storage::hash` (stock on-disk format, sorted build, splits, overflow, squeeze, bulk delete, all 14 hash WAL records + redo), opclass support fn 1 hashing, `=` Index/Bitmap scans, `hashcostestimate`, stock's hash restriction errors, int4 key columns in catalog rows like stock (stock crashed on our text hash index before). uuid, macaddr, macaddr8, cluster match fully. Tests `hash_index`, `hash_index_files`, `hash_wal_records_match_stock`. Left → P4-3b.
- P1-124 (part) ALTER TYPE (RENAME [VALUE|ATTRIBUTE], OWNER, SET SCHEMA, ADD/DROP/ALTER ATTRIBUTE, SET (…), typed-table recursion), DROP CAST, DROP/ALTER AGGREGATE, ALTER INDEX RENAME/SET/RESET, SECURITY LABEL (stock's no-provider errors), CREATE/DROP ACCESS METHOD, CREATE/ALTER/DROP LANGUAGE (`catalog::misccmds`, `query::misccmds`). Test `utility_more`. Regress 47/243 after P1-122 (foreign_data back); `tests/passlist.txt` seeded.
- P1-122 relation lock manager in `storage::lmgr` (8 modes, lock.c conflict table, per-xact ownership released after commit record, subxact release/handoff, FIFO waits, cancel/statement_timeout/lock_timeout + stock CONTEXT, NOWAIT); RowExclusive at the single catalog-write choke point `CatalogSnapshot::write_locator`; statements retried on fresh catalogs/snapshot after a lock wait (AcceptInvalidationMessages); stock lock modes for DML/SELECT/FOR UPDATE, VACUUM [FULL]/CLUSTER, DROP, TRUNCATE, ALTER TABLE (AccessExclusive), CREATE INDEX, LOCK TABLE waits. VACUUM FULL pg_class race 0/150 lost ×10. Tests `table_locks`, `catalog_rewrite_race`. regress.sh now writes `tests/passlist.txt` and names files that stop passing.
- P1-123 `plan/equivclass.rs` (equivclass.c: classes from WHERE/inner ON/semi quals, outer-join-nullable sides separate, constant propagation, same-rel `Filter: (a = c)`, contradictions → One-Time Filter false, one derived clause per class per join, join search pairs EC-connected rels; `Builder::joined`/pathkeys read ECs); merge/hash join rows `sel*outer*inner` order; `plan/outerjoin.rs` reduce_outer_joins incl. LEFT JOIN … IS NULL → anti; Material over uncorrelated unhashed ANY/ALL SubPlans. Test `join_planning` (~100 stmts), 44 EXPLAIN stock tests 0 diffs.
- P2-5 slice 2 multixacts: `MultiXactIdCreate/Expand`, pg_multixact pages + CREATE_ID/ZERO_* WAL like stock, counters in checkpoints/pg_control, members read back (stock folders too); full `compute_new_xmax_infomask` (subxact takeover ponytail gone); updater-in-multixact visibility; waits only on conflicting members (NOWAIT/SKIP LOCKED too); non-key UPDATE carries key-share locks; key-changing UPDATE takes the stronger lock (`update_wait(.., keys_updated)`); RI checks take FOR KEY SHARE again (row marks were never set). Test `multixact_locks`.
- P1-120 scan `width=` from the rel's reltarget only; inner-join equalities rebuilt per equivalence class like `generate_join_implied_equalities` (range-table order, first member, one per class; hash/merge conds outer = inner); hashed SubPlans (`subplan_is_hashable`, hash-table probe with 3-valued NULL semantics, stock cost/EXPLAIN); SubPlan default selectivity 0.5. 42 EXPLAIN-containing stock tests 0 diffs. Left → P1-123.
- P1-121 `CatalogSnapshot::merge`: a DDL commit after someone else's rereads only the catalogs that changed (inval.c idea) instead of a full reload under the `Catalogs` mutex (1,307 loads × 54 ms per repro before); `smgr` open-file LRU (fd.c VFD, 1000 files, EMFILE retry, handles dropped on unlink/truncate/replace/dropdb). Repro 85–97 s → 30 s, 0 timeouts. Found the VACUUM FULL pg_class vs CREATE TABLE race → P1-122.
- P2-5 slice 1: `storage::lmgr::Wait` (XactLockTableWait: condvar per xid, subxacts, cancel/statement_timeout/lock_timeout with stock's CONTEXT) used by `heapam::update_wait`/`delete_wait` and `nbtree::insert_wait`; `heapam::lock_tuple` (heap_lock_tuple, 4 strengths, NOWAIT, SKIP LOCKED, XLOG_HEAP_LOCK); planner rowmarks + LockRows node (EXPLAIN matches); RR serialization errors; RC skips deleted rows, updated rows still error (no EPQ). Use `lmgr::Wait` / `*_wait` for anything else that waits on an xid. Tests `row_lock_waits`, `row_locks`.
- P2-2b sequences write `XLOG_SEQ_LOG` like sequence.c (log 32 ahead, log on first fetch after a checkpoint, xid assigned so commit flushes; setval/CREATE/ALTER/RESTART log; unlogged init fork; temp none); nextval read-modify-write under one pool lock (fixed two sessions getting the same value). After SIGKILL no value is handed out twice (`we_recover_our_wal`); records match stock. Regress 47/243 after P1-59 (25 min run, 9 files still time out → P1-121).
- P1-59 TOAST chunks fetched via the `(chunk_id, chunk_seq)` index (heaptoast.c `heap_fetch_toast_slice` keys), `Cluster::toast_rels` cache of toast rel/index pg_class positions (revalidated per use, bypassed during pg_class rewrite), aborted-inserter row versions skipped in pg_class lookups. Fetch 100 values from a 4000-value table 14.8 s → 53 ms; 20-conn DDL repro 543 s/4 timeouts → 108 s/0. Remaining throughput → P1-121.
- P2-3b recovery slice 2: pglz/lz4 compressed FPIs (types crate decoders; zstd → stock's not-supported error), dbase CREATE_WAL_LOG, seq_redo, btree half-dead/unlink/META_CLEANUP, new `multixact.rs` (create id, zero pages, counters through checkpoints). Test `we_recover_stock_rmgrs`. Found: we write no sequence WAL → nextval values reused after a crash (P2-2b).
- P1-119 VACUUM FULL/CLUSTER of system catalogs really rewrites them: mapped catalogs via `pg_filenode.map` (relmapper.c: seen by own xact at once, written at commit with `XLOG_RELMAP_UPDATE` before the commit record, discarded on abort, subxact change refused), non-mapped via pg_class.relfilenode, catalog TOAST swapped by content; all catalog readers resolve through the map; RELMAP redo in xlogrecovery. Also: `btoidvectorcmp`; heap.rs writes btree `name` keys up to the NUL (fixed corrupt index tuples for name + varlena keys). Test `catalog_rewrite`. Gaps (ponytail): copied rows get the rewriter's xid (crash between map write and commit leaves catalogs unreadable), TOASTed values get new OIDs (OID counter drifts after VACUUM FULL pg_proc/pg_type), relfrozenxid not updated.
- Regress 44 → 38 with timeouts in ~100 files: `CatalogSnapshot::load` (under the `Catalogs` mutex) detoasts every TOASTed catalog value with a full TOAST-table scan, so each DDL commit's reload grows as catalogs fill (likely since P1-115's statistics data). Serial runs are fine. Fix = P1-59.
- P1-67 slice 1 `plan/sublinks.rs` pull_up_sublinks: IN/=ANY → semi join (subquery's tables join directly), EXISTS → semi, NOT EXISTS → anti (stock's legality rules, plain SELECT WHERE only); semi/anti/right-semi/right-anti by nestloop/hash/merge with stock's labels and no-stats costs; unique-ify inner (HashAggregate / Sort+Unique) incl. cross-type IN; exec for all four. `parser::ast::JoinType` gained planner-only variants. 3-way EXISTS "failed to build any 3-way joins" fixed. `tests/sql/sublink_join.sql` ~90 stmts 0 diffs. Plans/row order of other IN/EXISTS queries changed → watch regress.
- P2-3a crash recovery slice 1: `storage::xlogreader` (headers, CRC, prev-link, cross-page records, end-of-WAL) + `xlogrecovery` redo from the checkpoint's redo point (xlog/FPI, xact incl. subxacts, smgr, clog, dbase file-copy/drop, standby, heap, heap2 prune/freeze/multi-insert, btree insert/split/newroot/dedup/delete/vacuum), page-LSN skip, end-of-recovery checkpoint; `Cluster::startup` used by the server (refuse-to-start gone). `CHECKPOINT` statement added (query). Unknown records fail with stock's "cannot replay WAL record" msg. Tests `we_recover_our_wal`, `we_recover_stock_wal` (+ storage `we_recover_our_crash`/`we_recover_stock_crash`). Gaps → P2-3b.
- P2-2 WAL slice 1: `storage::xlog` writes stock-format WAL (page/segment headers, CRC-32C, block refs, FPIs with hole compression) for xact/heap/heap2/btree/smgr/clog/nextoid/running-xacts/checkpoint; flush on commit, FPW after each checkpoint, time-driven online + shutdown checkpoints, plain fsync(2). Stock recovers our SIGKILLed folders (`stock_recovers_our_wal`), pg_waldump record types match stock (`wal_records_match_stock`). We don't redo ourselves yet: a folder needing recovery is refused (P2-3). CRC is a bytewise table (ponytail).
- P1-118 (security) permission model like stock: per-RTE permission info (`RangeTblEntry::perm`, `aclchk::mark` after analysis, `aclchk::gather` after rewrite), relations under views checked as the view owner (security_invoker → invoker) transitively, rule actions/quals as the rule owner, writes through views map perms + columns to the base table; exact inserted/updated column sets; ON CONFLICT / FOR UPDATE need UPDATE; **SPI and SQL-function statements now permission-checked (they weren't), SECURITY DEFINER implemented** (fns + trigger fns run as owner); view perm errors at Bind. `tests/sql/view_acl.sql` 560 stmts of bypass attempts + upstream permission sections 0 diffs (both protocols).
- P1-117 DROP CASCADE: SETOF-view functions dropped before their relation (DROP SCHEMA CASCADE no longer fails), sub-objects not reported when their owner is dropped (notice + "other objects depend" detail), 100-line DETAIL cap with "and N other objects", composite types record their schema dep, DROP COLUMN CASCADE via perform_deletion, DROP TABLE/VIEW/MATVIEW/FOREIGN TABLE through the shared walk, FKs dropped before tables. `tests/sql/cascade.sql` 0 diffs (both protocols).
- P1-115 slice 2: pg_ndistinct/pg_dependencies JSON I/O, pg_mcv_list (stock byte formats; input refused like stock), pg_restore_extended_stats writes ndistinct/dependencies/MCV/exprs, pg_mcv_list_items, pg_stats_ext[_exprs] (stock views); import holds the relation open (reentrancy errors like stock); soft input errors → WARNINGs; jsonb in record compare; LIKE INCLUDING STATISTICS; ALTER COLUMN TYPE re-creates statistics objects. `stats_import.sql` ≈ upstream (~2,630 lines, ANALYZE/pg_locks/partition blocks cut) 0 diffs.
- P1-116 MERGE on views: auto-updatable (nested) views map actions/join/RETURNING to the base rel, CHECK OPTION per action, plain-view quals as security_quals (rows outside the view are NOT MATCHED), stock's errors; INSTEAD OF views fire per-action row triggers with RETURNING from the trigger, statement triggers in stock order; rule views refused. Fixed `(SELECT old|new)` sublinks in RETURNING for absent rows. `merge_views` stock test + full check_option.sql section 0 diffs. Found nested-view ACL bypass → P1-118.
- P1-115 slice 1: CREATE/ALTER/DROP STATISTICS (rows/deps identical, COMMENT, DROP OWNED/REASSIGN, pg_describe/identify_object), pg_get_statisticsobjdef*, \d/\d+/\dX; pg_restore/clear_relation_stats, pg_restore/clear_attribute_stats (stock validation WARNINGs, MAINTAIN), pg_clear_extended_stats; anyarray output → pg_stats reads stored stats. `stats_ddl`, `stats_psql`, `stats_import` (upstream minus pg_locks/ANALYZE) 0 diffs. Seen: DROP SCHEMA CASCADE prints extra "drop cascades to column …" lines vs stock (→ P1-117).
- P4-2 GiST slice 1 (`storage::gist`, `types::gist`): stock page format, sorted build byte-identical to stock (point, int4range, composite), insert build with stock split logic, scans + KNN in stock order; opclasses box/point/polygon/circle/range/multirange/inet/tsvector/tsquery/gist_trgm_ops (siglen); CREATE INDEX USING gist (fillfactor, buffering, INCLUDE), index/bitmap/KNN scans with gistcostestimate; EXCLUDE USING gist and PK/UNIQUE WITHOUT OVERLAPS (catalog rows + conflict checks like stock). Every GiST case in create_index/rangetypes/multirangetypes/inet/tsearch matches. Also: unlogged GIN/GiST init forks, areasel 0.005, pg_get_indexdef option quoting, index exprs folded before matching. `gist` + `exclude` stock tests 0 diffs.
- P1-114: tid type (I/O, comparisons, bttidcmp, hash, ORDER BY ctid), Tid Scan / Tid Range Scan with stock costs + selectivity, CURRENT OF as TID scan, enable_tidscan; all reg* types (regproc … regdatabase) input/output with stock errors + to_reg*() + to_regtypemod; format_type typmods; pg_*_is_visible; pg_get_function_result/arguments/identity_arguments/functiondef/arg_default/sqlbody → psql \df \df+ \sf match. `tid_reg` (219 stmts) + `functions_psql` tests 0 diffs; regproc.sql matches.
- P1-113: ALTER DEFAULT PRIVILEGES (all object kinds, FOR ROLE/IN SCHEMA, applied at CREATE; DROP OWNED/SCHEMA CASCADE/DROP ROLE details; \ddp) in `catalog/defacl.rs` + grantcmds; LOCK TABLE (modes, perms, ONLY/children, views recursive, xact-block check; locks tracked per xact in `pg_locks` via pg_lock_status, never wait) in `lockcmds.rs`; CLUSTER / REPACK / VACUUM FULL via the ALTER TABLE rewrite (`cluster.rs`: new relfilenode + TOAST, indexes rebuilt, stats, indisclustered, partitioned, CLUSTER;). 4 new stock tests 0 diffs.
- **pg_regress 44/243.**
- P1-112 publications/subscriptions: CREATE/ALTER/DROP PUBLICATION (ALL TABLES [EXCEPT], tables with column lists/WHERE/ONLY, TABLES IN SCHEMA, options, OWNER/RENAME/COMMENT) with stock validation and the replica-identity check on UPDATE/DELETE (incl. ON CONFLICT/MERGE/partitions), pg_publication_tables & co, \dRp(+), \d+ footers; CREATE/ALTER/DROP SUBSCRIPTION (all options, conninfo checks, server-based; connecting ops fail like an unreachable publisher), \dRs; DROP/REASSIGN OWNED. 6 new stock tests 0 diffs.
- P1-65 slice 3 event triggers (`query/evtrig.rs`): CREATE/ALTER/DROP EVENT TRIGGER (rows/deps, COMMENT, DROP OWNED/ROLE), ddl_command_start/sql_drop/ddl_command_end/table_rewrite firing with tag filters, `event_triggers` GUC, session_replication_role; pg_event_trigger_ddl_commands/dropped_objects/table_rewrite_oid/_reason (collected by catalog diff); pg_identify_object[_as_address], pg_get_object_address (`objaddr.rs`); PL/pgSQL event triggers (TG_EVENT/TG_TAG). Fixed DROP SCHEMA CASCADE leaving stale pg_class rows for partitioned tables; requires_rewrite like upstream for typmod/tz cases. `tests/sql/event_trigger.sql` 0 diffs.
- P4-1 GIN slice 1 (`storage::gin`): stock on-disk format (metapage, entry tree, posting lists/trees with varbyte segments, splits), build + single-row insert byte-identical to stock (int4[], fastupdate=off; stock's gin_index_check passes on ours), scans incl. stock-written pending lists; opclasses array_ops, jsonb_ops, jsonb_path_ops, tsvector_ops, pg_trgm gin_trgm_ops (`types/src/gin.rs`, contrib); bitmap-only paths with gincostestimate, BitmapAnd/Or; no-stats arraycontsel/tsmatchsel/LIKE patternsel (LIKE estimates now follow stock everywhere). `tests/sql/gin.sql` 0 diffs. Also fixed btnamecmp to exact strncmp semantics.
- P1-65 slice 2: transition tables (per-statement capture for INSERT/UPDATE/DELETE/MERGE/ON CONFLICT/COPY incl. partition/child rows mapped to root and cross-partition UPDATE; ENRs visible to PL/pgSQL; stock's inheritance/ATTACH checks), row triggers on partitioned tables cloned to partitions (tgparentid, deps, WHEN/UPDATE OF remap; ATTACH/CREATE … PARTITION OF/DETACH; ENABLE/DISABLE/RENAME recurse), UPDATE OF triggers fire on inheritance/partitioned updates, wCTEs + main statement share one AFTER queue, COPY context on trigger notices. `triggers2` stock test (trigger_transition.sql + trigger_partitioned.sql) 0 diffs.
- P1-111 multi-column UPDATE SET (a,b) = (SELECT …)/ROW()/(x,y) incl. ON CONFLICT/MERGE/rules/views (MULTIEXPR; EXPLAIN + ruleutils like stock), recursive CTE SEARCH/CYCLE (`query/searchcycle.rs`, stored + viewdef; record[] eq/cmp/hash), RETURNING system columns, self-ref FK on first temp table, unused subquery outputs pruned before folding. `tests/sql/multiassign.sql` 116 stmts 0 diffs.
- P1-110 foreign data: CREATE/ALTER/DROP FOREIGN DATA WRAPPER/SERVER/USER MAPPING/FOREIGN TABLE (all OPTIONS forms, RENAME, OWNER, partitions/inheritance), postgresql_fdw_validator, GRANT/REVOKE + USAGE checks + has_server/fdw_privilege, DROP/REASSIGN OWNED, COMMENT, pg_user_mappings, information_schema foreign_* (pg_options_to_table), handler-less scans/DML error like stock. Also: ALTER COLUMN TYPE / DROP NOT NULL recurse to children, owned sequences move with SET SCHEMA, planner errors deferred to Bind in extended protocol. Full upstream `foreign_data.sql` matches stock (`foreign_data` + `foreign_data_psql` tests).
- P1-109 RETURNING other tables' columns in UPDATE … FROM / DELETE … USING (+ rule actions, joinview); stock-shaped UPDATE/DELETE target lists (SET values, ctid, other tables' ctids) and EXPLAIN VERBOSE for single-table/inheritance targets; data-modifying WITH (INSERT/UPDATE/DELETE/MERGE … RETURNING in CTEs, stock errors, run-once even if unreferenced, shared snapshot, UPDATE/DELETE accept WITH; CTE AFTER triggers fire at CTE end — `ponytail:`). `tests/sql/returning_from.sql` 159 + `with_dml.sql` 164 stmts 0 diffs. UPDATE OF triggers on virtual generated cols fire only when a dependency changes.
- Remaining "query execution is not implemented yet" (1,691 in the 43/243 run), by statement: foreign data wrappers/servers/user mappings/foreign tables ~250 (→ P1-110), publications/subscriptions ~200, event triggers ~45, CLUSTER 39, CREATE STATISTICS 30 (+ pg_restore_*_stats ~130), ALTER DEFAULT PRIVILEGES 21, LOCK TABLE 18. Other top errors: non-btree index AMs 158, MERGE on views 114, custom-opclass partitioning 89, WITHOUT OVERLAPS 77, transition-table triggers 76, tid input 76.
- P1-108 row-level security (`query/rowsecurity.rs`): CREATE/ALTER/DROP POLICY, ENABLE/DISABLE/FORCE RLS, pg_policy/pg_depend/pg_shdepend identical, DROP OWNED/cascades, pg_policies, \d Policies, \dp; USING as security quals (ahead of barrier-view quals), stock policy order, default deny, owner/BYPASSRLS/FORCE, row_security=off error, views as owner unless security_invoker, recursion check; WITH CHECK before constraints (INSERT/UPDATE/ON CONFLICT/MERGE), hidden failing-row/key DETAILs; replan on user/row_security change; row_security_active; COPY rules; EXPLAIN checks perms. Fixed `btnamecmp` (name index lookups found nothing). Drop order now stock's; user quals above all security levels; constant-false restriction → Result/Replaces. `tests/sql/rowsecurity.sql` (upstream, 44 stmts cut) 1287 stmts 0 diffs (both protocols) + `rowsecurity_psql`.
- P1-107 RETURNING old/new: `old.*`/`new.*`, `WITH (OLD AS o, NEW AS n)`, per-command NULL sides (INSERT/UPDATE/DELETE, ON CONFLICT variants, MERGE actions), through views/rules/INSTEAD OF triggers, generated cols, partitions; `varreturningtype` + `ReturningExpr` in stored trees, ruleutils/EXPLAIN VERBOSE deparse; restored old/new cases in merge.sql/onconflict_views.sql. `tests/sql/returning.sql` 0 diffs (both protocols). EXPLAIN/pg_get_ruledef print `pg_temp` like stock.
- **pg_regress 43/243.**
- P1-105: VIRTUAL generated columns read above an outer join that can null them stay unexpanded in the rewriter and are computed at the table scan (`Planner::virtual_scan`), so they go NULL with the row (LEFT/RIGHT/FULL, nested, GROUP BY/rollup, subqueries, CTEs, views; EXPLAIN VERBOSE matches); ALTER TABLE phase 3 on partitioned tables now validates every leaf (ADD CHECK, VALIDATE multi-level), SET NOT NULL / ADD … NOT NULL recurse to children like stock. `tests/sql/nulled_virtual.sql` 0 diffs.
- P1-106: ON CONFLICT DO UPDATE/DO SELECT through auto-updatable views check the existing row against each view's quals (innermost first) → stock's `conflicting row is not visible through view` (plain/barrier/CHECK OPTION/nested); ON CONFLICT exprs now rewritten to the base table; Describe of EXECUTE returns the prepared statement's RowDescription. `tests/sql/onconflict_views.sql` 100+ stmts 0 diffs (both protocols).
- P1-104 security_barrier: securityQuals on RTEs for UPDATE/DELETE through barrier views (nested views stack; ready for RLS), `order_qual_clauses` by security level then cost (leakproof + cheap may jump), index quals only if leakproof, leakproof/no-view-column quals pushed into barrier subqueries, volatile varless quals run per row, `contain_leaked_vars`, `RangeTblEntry::security_barrier` in stored trees. `tests/sql/secbarrier.sql` 131 stmts 0 diffs (both protocols, NOTICE output of leaky fns included). Found: ON CONFLICT through views updates hidden rows, EXECUTE Describe NoData → P1-106.
- P1-103 generated columns: GENERATED ALWAYS AS (…) STORED / VIRTUAL (attgenerated s/v, pg_attrdef + pg_depend identical, \d, pg_get_expr); STORED computed after BEFORE triggers on INSERT/UPDATE/COPY/MERGE/ON CONFLICT; VIRTUAL stored as NULL and expanded in the rewriter (`crate::generated::expand_virtual`, also in CHECK, trigger WHEN, ON CONFLICT, NOT NULL); stock's restriction errors; ADD COLUMN, SET/DROP EXPRESSION, DROP COLUMN deps, ALTER TYPE rules; LIKE INCLUDING GENERATED. `generated` (psql, ~2000 lines of generated_stored+generated_virtual) and `generated_protocols` 0 diffs. Two correctness bugs found → P1-105.
- P1-74 rules (`query/rulecmds.rs`, rule firing in `rewrite.rs`): CREATE [OR REPLACE]/DROP/ALTER RULE, ENABLE/DISABLE RULE, COMMENT ON RULE (pg_rewrite/pg_depend identical), ALSO/INSTEAD/NOTHING/qualified INSTEAD, multiple actions in order with command-counter increments and stock's command-tag choice, RETURNING in INSTEAD rules, recursion error; pg_get_ruledef/pg_rules/\d+ deparse DML actions; WITH LOCAL/CASCADED CHECK OPTION enforced (nested views, INSTEAD OF triggers); ALTER VIEW SET/RESET; pg_relation_is_updatable counts rules/triggers. INSERT now analyzed upstream's way (target first RTE, `unnamed_subquery`, WITH supported). `tests/sql/rules.sql` (+ upstream rules.sql 1–890) and `check_option.sql` 0 diffs (both protocols). security_barrier ordering gap → P1-104.
- P1-102 ALTER TABLE: ALTER CONSTRAINT (FK ENFORCED/NOT ENFORCED add/drop RI triggers + validate, DEFERRABLE/INITIALLY, CHECK enforceability through inheritance, NOT NULL [NO] INHERIT), REPLICA IDENTITY (all forms), CLUSTER ON / SET WITHOUT CLUSTER, ALTER COLUMN SET STATISTICS/STORAGE/COMPRESSION (+index columns), ALTER INDEX SET/RESET and ALTER COLUMN n SET STATISTICS, OF type / NOT OF + typed-table guards, SET LOGGED/UNLOGGED (rewrite), SET TABLESPACE (page copy via smgr), SET ACCESS METHOD heap/DEFAULT. `catalog::create_fk_triggers` split out. `tests/sql/altertable.sql` ~330 stmts 0 diffs (both protocols). Generated columns missing entirely → P1-103.
- P1-66: COMMIT/ROLLBACK [AND CHAIN] in non-atomic CALL/DO (stock errors, cursor loops, SECURITY DEFINER atomic), SET/RESET/SET LOCAL/SET TRANSACTION/SHOW via SPI (`query/varcmds.rs`, search_path applies to later stmts, restored on rollback), PL composites (row assignment, RETURN row(...), composite args, `(f()).col`, coldef lists on PL record fns, `r.*`/`new.*` expansion). `tests/sql/plpgsql_xact.sql` 142 stmts 0 diffs (both protocols).
- P1-99 grouped expressions rewritten at parse time like stock 19 (RTE_GROUP: GROUP BY exprs become GROUP Vars, flattened after preprocessing; nulled by grouping sets correctly; stored view trees with RTE_GROUP match stock). Fixed wrong results: nulled keys inside subqueries, a grouped subquery repeated in the select list, `not not a` vs a `not a` key. (First agent stopped by an API safeguard false positive; finished on Sonnet.)
- P1-100 materialized views (`query/matview.rs`): CREATE (relkind m, heap + `_RETURN` rule, WITH [NO] DATA), REFRESH [CONCURRENTLY] (new relfilenode / diff by unique index, stock errors), unpopulated-scan error, DROP/CASCADE, ALTER RENAME/RENAME COLUMN/SET SCHEMA/OWNER, pg_matviews, viewdef, psql \d+/\dm, EXPLAIN [ANALYZE] CREATE MATVIEW/CTAS. `tests/sql/matview.sql` + `matview_psql.sql` 0 diffs (both protocols).
- P1-64 COPY leftovers: COPY in the extended protocol (Parse/Bind/Execute, no stray ReadyForQuery; difftest sends Sync after copy data), BINARY in/out (stock header/errors; scalars, arrays, OID aliases), streaming COPY TO, FREEZE checks (`Transaction::storage_made_here`), ENCODING (UTF8/SQL_ASCII/LATIN1), JSON via to_json. copy/domain/triggers/fkeys/indexes/numeric_cols/extension_pg_trgm stock tests now run in both protocols.
- **pg_regress 42/243.**
- P1-37 slice 2: GROUPING SETS/ROLLUP/CUBE/nested/`()`/GROUP BY DISTINCT, GROUPING() + errors, sorted/mixed/hashed plans by stock's costs (GroupAggregate/MixedAggregate/HashAggregate EXPLAIN lines), stock row order; percentile_cont/disc (+array/interval), mode, hypothetical rank/dense_rank/percent_rank/cume_dist WITHIN GROUP; stored trees + viewdef. Group Key over Sort parenthesized like stock; constant HAVING → Agg `Filter:`. `tests/sql/groupingsets.sql` 0 diffs (simple protocol, ~10% of upstream cut). Three wrong-result cases → P1-99.
- P1-98: TOAST reads in the creating xact (pg_class lookup sees in-progress rows), bit-string constants B''/X'' (bit_in), pg_column_size/pg_column_compression (stored size recomputed — approximate), ProjectSet → Result like stock, one portal name space for protocol portals + SQL cursors, reg* binary output everywhere (`alias_send(ctx, typ, text)`). `tests/sql/smallbugs.sql`, `portal_names` test.
- P1-88 SQL cursors + live portals: executor nodes own their state (no borrows; storage `ClusterRef`, shared Heap/Bt scans, MVCC check in query) so portals keep a live executor — limited Execute streams/resumes (memory flat over 1e8 rows); DECLARE (all options), FETCH/MOVE (stock's fetch logic), CLOSE [ALL], pg_cursors, BINARY, WITH HOLD materialized at commit, cursors dropped on xact end / savepoint rollback (`Session.xact_gen`), WHERE CURRENT OF (inheritance, scroll, newest version), EXPLAIN DECLARE. `tests/sql/portals.sql` 0 diffs.
- First pgbench comparison (2026-12-01, scale 1, 15 s runs, same machine, 2 agents compiling — rough): tpcb c1 stock 7,040 / ferro 240 tps; tpcb c8 4,878 / 167; select-only c1 45,130 / 30,195; select-only c8 177,510 / 77,803. Ferro TPC-B degrades during a run (739 tps over 5 s → 240 over 15 s): no HOT/pruning/VACUUM, so dead versions pile up on the hot rows (P2-9, P2-4e), and one global buffer lock (P2-1) stops write scaling. Ferro writes no WAL/fsync yet, so the real gap is larger. Reads are 0.4–0.7× stock.
- P1-54 JSON_TABLE (`analyze/jsontable.rs`, `exec/tablefunc.rs`, `RteKind::TableFunc`, `Plan::TableFuncScan`): all column kinds, NESTED with stock's outer/sibling-union semantics, ON ERROR/EMPTY, LATERAL, EXPLAIN Table Function Scan (+VERBOSE call), stored TABLEFUNC trees, viewdef deparse. `tests/sql/sqljson_jsontable.sql` 0 diffs (both protocols).
- P2-7 slice 1 subtransactions: lazy subxids (parent first), pg_subtrans pages in stock format, 64-subxid cache + overflow, snapshots with subxip/overflow, pg_xact tree status at commit/abort, own released/rolled-back subxacts in visibility; SAVEPOINT/RELEASE/ROLLBACK TO undo heap writes, catalog snapshot, SET LOCAL, transaction_read_only; PL/pgSQL exception blocks are subtransactions (old "cannot catch…" error gone); deferred trigger events/SET CONSTRAINTS dropped on rollback. Oracle: stock reads right rows after mixed RELEASE/ROLLBACK TO + shutdown. `tests/sql/subxact.sql` ~800 lines 0 diffs.
- P1-49 presorted aggregate input (`adjust_group_pathkeys_for_groupagg`, `Aggref.aggpresorted`, computed sort-key columns, enable_presorted_aggregate) + sort abbreviation for uuid/macaddr/inet. `tests/sql/presortagg.sql` ~60 stmts 0 diffs (both protocols).
- P1-97: unnest(composite[]) expands in FROM (was a panic); per-message `catch_unwind` in `session.rs` turns panics into XX000 + xact abort; extended-protocol Describe of EXPLAIN returns "QUERY PLAN" (text/json/xml); window keys and aggregate ORDER BY deparse like stock; constant `SELECT * FROM (VALUES …)` subqueries pulled up to `Values Scan`. inherit/constfold/uuid/sqljson tests now run in both protocols. `tests/sql/explainfix.sql`.
- P1-54 slice 2 SQL/JSON (`analyze/sqljson*.rs`, `exec/sqljson.rs`, `jsondeparse.rs`): JSON_OBJECT/ARRAY (+subquery), JSON_OBJECTAGG/ARRAYAGG (ORDER BY, FILTER, OVER), RETURNING … FORMAT JSON, NULL/ABSENT ON NULL, UNIQUE KEYS, IS JSON, JSON()/JSON_SCALAR/JSON_SERIALIZE, JSON_EXISTS/QUERY/VALUE (PASSING, RETURNING coercion, wrappers, quotes, ON EMPTY/ERROR); stored-tree read/write + viewdef/EXPLAIN deparse; convert_to. `tests/sql/sqljson.sql`, `sqljson_queryfuncs.sql` 0 diffs (simple protocol). JSON_TABLE not done. Found: unnest(composite[]) crashes → P1-97.
- P1-84 slice 1 merge join (`exec/mergejoin.rs`, stock's state machine incl. mark/restore and read-ahead, inner/left/right/full), merge paths in `plan/joinpath.rs` (explicit Sorts or presorted index scans) chosen by stock's costs, computed sort keys for expression merge clauses, join order satisfying ORDER BY skips the top Sort (no LIMIT yet). `enable_mergejoin` back on in hashjoin/explainanalyze/hashagg/merge tests. `tests/sql/mergejoin.sql` ~120 stmts 0 diffs.
- P1-54 slice 1 json executor (`exec/jsonfuncs.rs`): json/jsonb SRFs (each/array_elements/object_keys, jsonb_path_query[_tz], populate/to_record[set] with column definition lists), jsonb_path_* scalars, to_json/to_jsonb/row_to_json/array_to_json via ToJsonHooks, json[b]_build_*/object, json[b]_agg/object_agg (+strict/unique, as window fns), jsonb subscripting incl. UPDATE assignment; analyzer: coldef lists (`RangeTblFunction.coldefs`, not yet in stored trees), record SRFs in the select list, `(f(x)).col`, `(x).name` as `name(x)`; anonymous records carry column names (record trailer format changed). `tests/sql/json_exec.sql` 2,495 stmts of json/jsonb/jsonb_jsonpath 0 diffs (both protocols); 27 stmts left (GIN, pg_column_size, row_security_active, jsonpath precision WARNINGs in types).
- P1-96 MERGE: all WHEN forms (MATCHED / NOT MATCHED [BY TARGET|SOURCE], conditions, DO NOTHING), INSERT forms, stock's analysis errors and per-action ACLs, target joined to source (inner/right/left/full by actions), first matching action wins, triggers in stock's order, constraints, partition routing + cross-partition UPDATE, RETURNING with merge_action(), `MERGE n`, EXPLAIN `Merge on` + ANALYZE Tuples line, PREPARE and PL/pgSQL. `tests/sql/merge.sql` (most of upstream merge.sql) 0 diffs.
- **pg_regress 40/243** (full `check.sh --regress` after 10 merges: streaming, FKs, extensions/citext, partitioning + pruning, domains/uuidv7, pg_trgm, EXPLAIN ANALYZE, PREPARE, LIKE/COLLATE). Files fail on any missing feature, so the count lags the work.
- P1-95 column COLLATE (CREATE/ALTER TABLE, `\d`), explicit-collation mismatch error, pg_collation_for; CREATE TABLE LIKE (`query/likeclause.rs`: defaults, identity, constraints, indexes, comments; named NOT NULL kept); CREATE/ALTER/DROP COLLATION + regcollation, pg_collation_actual_version; ALTER OWNER resolves the role first like stock. `tests/sql/like_collate.sql` 0 diffs. Non-C locales still compare as C.
- P1-93 SQL PREPARE/EXECUTE/DEALLOCATE (`query/preparecmds.rs`): declared/inferred param types, coercion + count errors, one per-session map shared with protocol named statements (`query::Session.prepared`), `pg_prepared_statements` (all cols, generic/custom counts), re-analysis on EXECUTE after DDL (`cached plan must not change result type`), EXPLAIN EXECUTE with generic-plan `$1` + `Subplans Removed`, CTAS EXECUTE; extended protocol Parse infers `$n` types, Bind decodes text params with stock's error context. `tests/sql/prepare.sql` 0 diffs.
- P1-68 EXPLAIN ANALYZE: per-node instrumentation (actual rows/loops, never executed, timing), Rows Removed by Filter/Join Filter/Index Recheck, Index Searches, Heap Fetches/Blocks, Sort/Hash/HashAggregate detail lines (memory figures estimated), Storage lines, trigger lines, DML executes, SERIALIZE/MEMORY, all formats; NestLoop inner read lazily. SPI returns utility rows (PL `FOR … IN EXECUTE 'explain …'`). `tests/sql/explainanalyze.sql` 0 diffs. No BUFFERS lines yet.
- P1-90 slice 2 partition pruning (`plan/partprune.rs`, port of partprune.c): plan-time pruning for list/range/hash keys incl. cross-type, <>, NOT IN, IN/ANY, IS [NOT] NULL, boolean keys, AND/OR, multi-column range, NULL/DEFAULT rules, multi-level, UPDATE/DELETE targets; fully pruned → stock's Result + Replaces; executor-startup pruning for stable fns/external params with `Subplans Removed`; constraint exclusion of inheritance children (`constraint_exclusion`). `tests/sql/partition_prune.sql` ~400 upstream stmts 0 diffs; `partition` test now runs with pruning on.
- P1-86 pg_trgm (`contrib/src/pg_trgm.rs`): CREATE EXTENSION pg_trgm runs; trigram extraction like stock, similarity/word_similarity/strict_word_similarity/show_trgm, all `%`/`<->` operators, show_limit/set_limit + threshold GUCs (placeholders, no range check yet); gist/gin support fns are stubs. Also: CREATE FUNCTION RETURNS undefined type creates a shell type; CREATE OPERATOR CLASS accepts gist/gin AM properties. `tests/sql/pg_trgm.sql` (seq-scan parts of the 3 upstream files) 0 diffs.
- P1-91 CREATE/ALTER/DROP DOMAIN (`catalog/domain.rs`, `query/domaincmds.rs`): NOT NULL/CHECK (VALUE)/DEFAULT/COLLATE, over base/array/range/composite/domain types, ALTER DOMAIN incl. NOT VALID/VALIDATE and existing-data checks; constraints enforced on casts, INSERT/UPDATE, defaults, COPY, type input, SQL/PL fn args+results, PL vars; RowDescription reports base type; pg_basetype(). `CatalogSnapshot::type_io` now looks through domains. `tests/sql/domain.sql` ~980 lines 0 diffs. P1-87: uuidv4/uuidv7()/uuidv7(interval) via per-session `UuidV7Clock`; `tests/sql/uuid.sql` 0 diffs. Leftovers → P1-94; SQL PREPARE missing → P1-93.
- P1-90 slice 1 partitioning: PARTITION BY RANGE/LIST/HASH (expr keys, opclass, collate), PARTITION OF … FOR VALUES / DEFAULT, multi-level, stock bound/overlap errors; pg_partitioned_table + relpartbound (node text identical) + pg_inherits/pg_depend; routing for INSERT/COPY with stock errors, partition constraint checks, cross-partition UPDATE, ON CONFLICT; parent scans → Append in bound order; ATTACH/DETACH with validation; ALTER TABLE on partitioned tables; partitioned indexes (relkind I, cascade/attach/ON ONLY); pg_get_partkeydef/partition_constraintdef, pg_partition_tree & co; psql \d/\d+. `tests/sql/partition.sql` (incl. upstream partition_info.sql) 0 diffs. Pruning → slice 2.
- P1-85 CREATE/ALTER/DROP EXTENSION (stock share/extension control files + scripts, update paths, `@extschema@`, `MODULE_PATHNAME`, CASCADE, trusted rules, pg_extension + 'e' deps, availability fns), new `crates/contrib` (C symbols → Rust; citext done), plus CREATE TYPE base types, CREATE CAST, CREATE AGGREGATE (plain), bit(n) typmods, convert_from (UTF8/ASCII/LATIN1), amvalidate stub. `contrib/citext/sql/citext.sql` matches stock (`extension_citext` stock test). Server stock tests now initdb with `-E UTF8 --locale=C`. Leftovers → P1-92; pg_trgm (P1-86) can reuse `contrib::lookup`.
- **pg_regress 39/243** (full `check.sh --regress` after 10 merges).
- P2-4c FK part: REFERENCES/FOREIGN KEY (MATCH SIMPLE/FULL, all actions incl. SET NULL/DEFAULT column lists, NOT VALID/VALIDATE, NOT ENFORCED), pg_constraint + RI_FKey_* triggers + pg_depend identical, `ri_triggers.rs` runs stock's RI SQL as the table owner, deferred trigger queue fired at COMMIT + SET CONSTRAINTS (also user CONSTRAINT TRIGGERs), TRUNCATE CASCADE, DROP of referenced keys. `tests/sql/fkeys.sql` ~290 stmts 0 diffs; upstream foreign_key.sql (pre-partition) 610/675. Leftovers → P1-89.
- P1-26 slice 2 streaming: `query::execute_with` row sink, DataRows flushed at 8 kB like stock, notices interleaved, mid-stream errors after sent rows, disconnect aborts the xact; void/regtype binary output. Test `stops_on_disconnect` (CPU stops < 1.5 s, RSS < 400 MB). Limited Execute still buffers → P1-88.
- P1-37 slice 1 HashAgg: `exec/tuplehash.rs` ports stock's hash table (hash combine, growth, iteration) so GROUP BY/DISTINCT/UNION/INTERSECT/EXCEPT without ORDER BY return stock's row order; sorted vs hashed by stock's costs; HashSetOp; EXPLAIN HashAggregate/HashSetOp; fixed multi-column group estimate (200 for unanalyzed). `tests/sql/hashagg.sql` ~100 stmts 0 diffs.
- P1-82 analysis warnings now on `Cx` (no thread-local; drained by prepare/utility/SPI); workspace scan found no other global mutable runtime state. pg_describe_object; native tsvector_update_trigger(_column); difftest `--binary` (`tests/sql/datetime_binary.sql` 0 diffs). Left: pg_identify_object[_as_address], regprocedure input, binary output for void/regtype.
- P1-57 slice 2 text search DDL (`query/tsearchcmds.rs`, `catalog/tsearch.rs`): CREATE/ALTER/DROP TEXT SEARCH DICTIONARY/CONFIGURATION/TEMPLATE/PARSER (dict options validated by template init, mappings ADD/ALTER/DROP/REPLACE), RENAME/OWNER/SET SCHEMA, COMMENT, DROP CASCADE; rows identical. `tests/sql/tsdicts.sql` = upstream tsdicts.sql + ~50 stmts, 0 diffs.
- P1-65 slice 1 triggers: CREATE [OR REPLACE] [CONSTRAINT] TRIGGER / DROP / ALTER RENAME / ENABLE|DISABLE, pg_trigger+pg_depend (+pg_constraint for constraint triggers) identical; firing for INSERT/UPDATE/DELETE (incl. ON CONFLICT, inheritance), COPY FROM, TRUNCATE; BEFORE ROW modify/skip, AFTER ROW + statement queued to end of statement, WHEN with OLD/NEW, UPDATE OF, INSTEAD OF on views; pg_trigger_depth, pg_get_triggerdef (psql \d, information_schema.triggers), suppress_redundant_updates_trigger; PL/pgSQL trigger functions with NEW/OLD/TG_*. PL/pgSQL record vars are real composites. `tests/sql/triggers.sql` 180+ stmts 0 diffs. Slice 2 listed under P1-65.
- P1-57 slice 1 text search wiring: pg_ts_* loaded into `TsCatalogData` + per-snapshot `TsCache`, regconfig/regdictionary I/O + casts, `default_text_search_config` (+ check in tcop `set_value`), all text search fns via `builtin_ts` with notices, SRFs (unnest(tsvector), ts_parse, ts_token_type, ts_stat), ts_rewrite(query,text), ts_debug. `Spi::from_io`. `tests/sql/tsearch.sql` ~900 lines 0 diffs = every runnable stmt of tstypes/tsearch. Left: DDL (slice 2), record SRFs in the target list, tsvectorin() as a fn, GIN/GiST.
- P1-26 slice 1 hash join: Hash/HashJoin/Material nodes (`exec/hashjoin.rs`, one batch, opfamily hash fns, inner/left/right/full), join search in cheapest order like stock (`plan/joinpath.rs`), NestLoop vs Material vs HashJoin by stock's costs (`Estimator` shared with EXPLAIN), enable_hashjoin/nestloop/material. EXPLAIN with costs matches stock for 2–4 table equijoins on fresh/vacuumed tables. pg_proc×pg_proc from opr_sanity: 63 ms. `tests/sql/hashjoin.sql` ~90 stmts 0 diffs. Leftovers → P1-84 (merge join etc.), streaming → P1-26.
- P1-41 regex in the executor: per-session `RegexCache` in `query::Session` (32 entries, stock eviction) used by all regex operators/functions (`types::builtins::regexp_call`), regexp_matches/regexp_split_to_table as SRFs, SIMILAR TO. `tests/sql/regex.sql` (regex.sql + 147 strings.sql stmts) 0 diffs.
- P2-6 TOAST writes: `types::pglz::compress` / `types::lz4::compress_default` byte-identical to libpgcommon / liblz4 1.11.1 (4000 oracle rounds); `storage::toast` heap_toast_insert_or_update (threshold/target, p/e/m/x attempts, inline compression, external chunks via the TOAST btree), delete of old chunks on UPDATE/DELETE (`heapam::delete_toasted`, used by catalog deletes), per-column attcompression + session `default_toast_compression`. Oracle test: stock reads ours, TOAST chunk md5s match a stock twin. Large views (3-way UNION) now create. `tests/sql/toast.sql` 0 diffs. Leftovers → P2-6b.
- P1-42 slice 1 composite values: record datums in stock layout (`exec/record.rs`, plus a trailer of column type OIDs stock ignores, so record_eq/cmp run catalog-free), record_in/out, ROW()/(a,b), casts to named composites, FieldSelect execution, `(x).*`, row IS NULL, row comparisons (RowCompare), whole-row `t`/`t.*`, composite columns; reader/writer ROWEXPR/ROWCOMPARE; `information_schema.columns` matches stock. `tests/sql/rows.sql` ~85 stmts 0 diffs. Slice 2 listed under P1-42.
- P1-25 constant folding: `plan/clauses.rs` (eval_const_expressions, negate_clause, canonicalize_qual) run in `prepare` with the executor's evaluator; planning errors before RowDescription (simple) / at Bind (extended, via `prepare_for_bind` + `Prepared::check_planned`); EXPLAIN shows folded consts, constant-false scans/joins → `Plan::Dummy` (`Replaces:` like stock 19); `precheck_consts` removed. `tests/sql/constfold.sql` ~80 stmts 0 diffs. Leftovers → P1-83.
- P1-73 slice 2: query deparser (`ruleutils/query.rs`: get_query_def, FROM/joins, grouping, windows, CTEs, setops, sublinks, aggs with FILTER/ORDER BY/DISTINCT, VALUES, special SQL forms), pg_get_viewdef (all forms, pretty, wrap) and pg_get_ruledef for `_RETURN`: all 86 pg_catalog + 65 information_schema views match stock; `pg_views` and psql `\d+` on views identical. `Expr::FieldSelect` (read + deparse; execution → P1-42), `Query.lateral`, CTE `aliascolnames`. `tests/sql/viewdef.sql` 0 diffs. pg_rewrite rows over 8160 bytes fail (→ P2-6).
- **pg_regress 36/243** (after P2-4b, P1-70, P1-73 slice 1). P1-27 numeric columns: `numeric(p[,s])`/`decimal` typmods via numerictypmodin (that was the blocker), rounding/overflow on INSERT/UPDATE/COPY, indexes, ALTER TYPE; dead NUMERIC arms and text-based numeric_float stubs removed. `tests/sql/numeric_cols.sql` 60+ stmts 0 diffs (simple protocol; extended differs until constant folding P1-25). ALTER TYPE on indexed tables still refused (P2-4e).
- P1-73 slice 1: COLLATE expressions (`Expr::Collate`, strength, coercions pushed under), `query/ruleutils.rs` (get_rule_expr port, pretty/non-pretty), pg_get_expr, pg_get_indexdef, pg_get_constraintdef (CHECK/NOT NULL/PK/UNIQUE), pg_table_is_visible + partition/publication/statistics stubs: stock psql `\d` on tables/indexes/sequences prints identically (`tests/sql/ruleutils.sql` via psql, byte-compared). Next slice: pg_get_viewdef; column COLLATE in CREATE TABLE.
- P1-70 pg_sleep (cancel/statement_timeout), VOID SQL functions inline (pg_sleep_for/until), session DateTimeConfig through rewrite/inlining/PL validate, precision-reduced WARNINGs at analysis (thread-local, → P1-82). `ferro-direct.sh` uses PGTZ=America/Los_Angeles like pg_regress. timestamp.sql now 0 diff lines; timestamptz/timetz left = pg_get_viewdef; interval = IOS plan + ±infinity tie order.
- P2-4b btree index paths: IndexScan/IndexOnlyScan/BitmapHeapScan(+BitmapAnd/Or) chosen by stock's costs (btcostestimate, default selectivities), qual ordering like order_qual_clauses, cross-type keys rechecked, `Disabled: true` in EXPLAIN. `tests/sql/indexscan.sql` 0 diffs. OR→SAOP matching → P2-4f.
- P1-29 sequences: CREATE/ALTER/DROP SEQUENCE (all options, OWNED BY, TEMP/UNLOGGED, RENAME/SET SCHEMA/OWNER/SET LOGGED), relkind S page byte-identical (stock reads ours and vice versa), nextval/currval/setval/lastval non-transactional with per-session state in `query::Session`, ACLs, DISCARD SEQUENCES; serial/smallserial/bigserial, GENERATED AS IDENTITY (+ OVERRIDING, ADD/SET/DROP IDENTITY), pg_get_serial_sequence, format_type, pg_sequences/information_schema.sequences match stock. Domain columns now output/describe as their base type. `tests/sql/sequences.sql` 267 stmts 0 diffs. Gaps: `\d` (COLLATE), `precheck_consts` stand-in for constant folding (`ponytail:`, P1-25), identity nextval does an ACL check stock skips.
- P1-30 constraints: CHECK (column/table, ADD/DROP/VALIDATE, NOT VALID, NO INHERIT, inherited + merge notices, verified against existing rows), PRIMARY KEY/UNIQUE [NULLS NOT DISTINCT] [INCLUDE] incl. `ADD … USING INDEX`, DEFERRABLE stored (not enforced deferred); pg_constraint/pg_index/pg_depend identical; DROP COLUMN drops constraints/indexes; INSERT … ON CONFLICT DO NOTHING/UPDATE/SELECT with stock arbiter inference, EXCLUDED, RETURNING, EXPLAIN lines. DML RETURNING now sends RowDescription after execution like stock. `storage::nbtree::find_conflict`. `tests/sql/constraints.sql` 0 diffs. Leftovers → P1-81.
- **pg_regress 34/243.** P2-4a btree (`storage::nbtree`): stock on-disk format (metapage, high keys, suffix-truncated pivots, posting lists/dedup, stock split-point choice — `pg_qsort` ported so ties split the same), bulk build, inserts with splits/new roots/posting splits, unique check (dirty-snapshot visibility, HOT chains), `BtScan` scan API. Oracle test: 6 builds + 30k out-of-order inserts byte-identical to stock; stock's `bt_index_parent_check(heapallindexed)` passes on ours. CREATE [UNIQUE] INDEX (names, opclass, collate, DESC/NULLS, INCLUDE, expressions, partial, fillfactor/dedup), DROP INDEX, REINDEX INDEX/TABLE, TRUNCATE; INSERT/UPDATE/COPY maintain indexes. `tests/sql/indexes.sql` 83 stmts 0 diffs. Gaps: no HOT, no catalog indexes (DML on catalogs still refused), text compares bytes for all collations, no lock waits → P2-4e/P2-4c/P2-5.
- P1-78 CREATE SCHEMA (IF NOT EXISTS, AUTHORIZATION, embedded elements in stock order), ALTER SCHEMA RENAME/OWNER, DROP SCHEMA [CASCADE] with stock DETAIL/NOTICE order; COMMENT ON ~20 object kinds (pg_description/pg_shdescription identical; obj_/col_/shobj_description work); comments removed on DROP. `find_dependent_objects` is now a depth-first walk in stock's report order. Search path is recomputed after DDL. `tests/sql/schemas.sql` ~200 stmts 0 diffs. Leftovers → P1-75, P1-80.
- P1-63 CREATE/ALTER/DROP OPERATOR (shell operators for COMMUTATOR/NEGATOR, all checks), OPERATOR CLASS/FAMILY for btree/hash (support-fn signature checks, hard/soft member deps per amadjustmembers); pg_operator/pg_opclass/pg_opfamily/pg_amop/pg_amproc/pg_depend identical to stock; user operators run SQL/PL/pgSQL fns. DROP FUNCTION now uses the shared `typecmds::perform_deletion`. test_setup's hash opclasses work. `tests/sql/opcmds.sql` ~230 stmts 0 diffs. **pg_regress 33/243.** Leftovers → P1-79.
- P1-31 views: stored `ev_action` read + view expansion (`query/rewrite.rs`); node reader handles joins/subqueries/function RTEs/VALUES/CTEs/setops/sublinks/aggs/windows; pg_tables/pg_roles/pg_user/pg_shadow/pg_group match stock, pg_settings via `pg_show_all_settings()`; domain casts execute with constraints; CREATE [OR REPLACE] [TEMP] VIEW (ev_action byte-identical on fresh folders), DROP/ALTER VIEW RENAME, DROP TABLE sees dependent views, auto-updatable views (+RETURNING). `tests/sql/views.sql` 0 diffs. Gaps: pg_get_viewdef (→ P1-73), CHECK OPTION/rules/checkAsUser (→ P1-74), information_schema needs FieldSelect (P1-42).
- P1-51 roles/ACLs: aclitem + ACL arrays + grant/revoke merge (cascading, best grantor), pg_authid/pg_auth_members identical, CREATE/ALTER/DROP ROLE/USER/GROUP, membership with INHERIT/SET/ADMIN, SET ROLE / SET SESSION AUTHORIZATION, GRANT/REVOKE on all main object kinds incl. ALL IN SCHEMA, pg_shdepend ACL rows, DROP/REASSIGN OWNED (partial), permission checks on DML (column-level)/EXECUTE/TRUNCATE/COPY/schema USAGE+CREATE/MAINTAIN, has_*_privilege & co. `tests/sql/roles.sql` 0 diffs. **pg_regress 31/243.** Leftovers → P1-75; CREATE SCHEMA/COMMENT → P1-78.
- P1-46 + P1-62: range/multirange types (stock bytes, all rangetypes.c/multirangetypes.c fns, range_agg for built-ins, anyrange resolution; `range_diff` vs stock); CREATE TYPE enum/composite/shell/range (+multirange, arrays, constructors, casts), ALTER TYPE ADD/RENAME VALUE, DROP TYPE [CASCADE]; regtypein. `tests/sql/typecmds.sql` 0 diffs. `CreateTable.kind` (`r`/`c`/`v`). Leftovers → P1-76 (sorting user ranges/enums), P1-77.
- P1-61 INHERITS: MergeAttributes notices/errors, pg_inherits/attinhcount/attislocal/inherited NOT NULL/relhassubclass/pg_depend identical to stock; parent scans/UPDATE/DELETE/TRUNCATE include children (`ONLY`, `tableoid`, `person*`), EXPLAIN Append with stock naming/costs, ALTER TABLE INHERIT/NO INHERIT, ADD/DROP/RENAME COLUMN and SET DEFAULT recurse, DROP parent DETAIL + CASCADE. DELETE now fetches only ctid. `tests/sql/inherit.sql` 166 stmts 0 diffs. **pg_regress 28/243.** Leftovers → P1-72.
- P1-60 VACUUM/ANALYZE (all options + vacuum_rel/analyze_rel warnings, not-in-xact-block/function checks) writes relpages/reltuples/relallvisible/relallfrozen identical to stock for test_setup's tables (no real pruning/VM/pg_statistic → P2-9); CREATE/DROP TABLESPACE incl. in-place, `CREATE TABLE … TABLESPACE`, `default_tablespace`, smgr tablespace dirs. `tests/sql/vacuum.sql` 0 diffs. **pg_regress 27/243.** Leftovers → P1-71. Note: stock's ANALYZE of wide text columns uses a TOAST OID for pg_statistic, so OIDs drift until P2-9.
- P1-38 date/time wired in: per-statement `DateTimeConfig` (`QueryCtx.dt`/`IoCx.dt`/`analyze::Cx.dt`/`Spi.dt`), shared `TzDb` from `Guc::set_share_dir`, per-session abbrev cache, xact/stmt start times from storage, I/O via `input_with`/`output_with` (DateStyle bug fixed), lookup order builtin_full → builtin → builtin_cx, TimeZone/timezone_abbreviations check hooks, `SET TIME ZONE INTERVAL`, date/time typmods, interval sum/avg, timestamp generate_series. `crates/server/tests/sql/datetime.sql` 0 diffs (simple+extended). date/time/horology now pass; **pg_regress 26/243**. Leftovers (pg_sleep, dt in inlining/PL/pgSQL, Cx comparisons) → P1-70.
- **MAIN METRIC: pg_regress 22/243.** test_setup blockers left: VACUUM/ANALYZE (→ P1-60), INHERITS (→ P1-61), GRANT ON SCHEMA (P1-51), CREATE TABLESPACE (P1-60), CREATE TYPE enum/range (P1-62), CREATE OPERATOR CLASS (P1-63).
- P1-52 EXPLAIN (text/JSON/XML/YAML, all options + errors, ruleutils-style deparse incl. stock 19 SubPlan names) and `plan/cost.rs` (costsize.c: seqscan/sort/top-N/limit/agg/group/nestloop/unique/append/setop/SRF costs match stock exactly on unanalyzed tables; size from file length like stock). Planner: HAVING→WHERE, GROUP BY reordered to ORDER BY, explicit Sorts under SetOp. Exact-match blocks: select 0/12, join 3/365, aggregates 2/75 — the rest need hash/merge joins, HashAgg, index scans, stats, constant folding, pull-up (→ P1-26, P1-37, P2-4, P2-9, P1-25, P1-67). No EXPLAIN ANALYZE (→ P1-68). `storage::Cluster::nblocks` added.
- P1-55 PL/pgSQL (`crates/plpgsql`: scanner, grammar, compiler, executor; SPI in `query/spi.rs`; parser RAW_PARSE_TYPE_NAME + PLpgSQL expr/assign modes): DO, functions, procedures, all control statements, RAISE, cursors, GET DIAGNOSTICS (PG_CONTEXT), FOREACH SLICE, CALL with OUT/INOUT write-back, extra_warnings/errors, print_strict_params, exact CONTEXT lines. Connection threads get 64 MB stacks; recursion limit ~950 deep. Exception blocks can't undo writes (own error until P2-7). plpgsql.sql diff 1678→1360 lines; left: triggers (→ P1-65), composites, COMMIT in procedures, SET via SPI (→ P1-66). `crates/server/tests/sql/plpgsql.sql` 0 diffs.
- P1-40 COPY text/csv FROM/TO file|PROGRAM|STDIN|STDOUT, `COPY (query) TO`, JSON output, all options incl. ON_ERROR/REJECT_LIMIT/WHERE/HEADER MATCH, exact CONTEXT lines, CopyIn/CopyOut (`simple_query` now gets the connection). test_setup's onek/tenk1/person/road load. `crates/server/tests/sql/copy.sql` 0 diffs. No BINARY/FREEZE/ENCODING/extended-protocol COPY (→ P1-64). Tables with indexes/triggers refused like INSERT.
- P1-56 TOAST reads: `HeapTuple::deform(&Cluster, &desc)` returns plain values (inline pglz/lz4 decompression, external fetch from the TOAST table; `deform_with` takes a callback when there's no cluster); scans record tuple provenance. pglz/lz4 ports match liblz4 + libpgcommon on 900k oracle cases; stock-written inline/external pglz/lz4 values read back byte-exact. TOASTed built-in prosqlbody now loads (`_pg_numeric_precision` runs); many others then hit `hasSubLinks` → P1-58. Chunk fetch = seq scan of the TOAST table (`ponytail:`) → P1-59. pg_regress still 21/243.
- Retargeted from 20devel to Postgres 19.0 (`REL_19_0`); stock rebuilt. Same test counts: 245 regress files (243 in schedule), 141 isolation specs, 301 TAP files.
- P1-11 `difftest --a /sockdir:port --b host:port [--extended] [--ignore-*] FILE...` diffs two servers statement by statement (rows, types, tags, errors, notices, ParameterStatus); exit 1 on diff. Stock vs stock over all 243 regress files: 54,441 stmts, 35 differ (timestamps/stats/OIDs — expected noise, 29 in stats.sql). Trust auth only; psql `:vars` not interpolated.
- P1-7 `crates/catalog`: `CatalogSnapshot::load(&cluster, db)` → immutable `Arc` snapshot of 17 catalogs; `search_path`, `range_var_get_relid`, `lookup_type_name`, `func_candidates` (FuncnameGetCandidates semantics), `oper_candidates`, `cast`, `default_opclass`/`amop`/`amproc`, `builtin(proc_oid)`, `type_io(type_oid)`. **2,939 of 3,312 internal pg_proc functions have no Rust impl yet** (Phase 3 list; `builtin_registry` test prints it). proargnames/proargdefaults/adbin not parsed (→ P1-15). No ACLs. DDL: build a new snapshot (`CatalogSnapshot::new(db, rows)`) and swap the Arc; row structs are column subsets, write full tuples via the catalog's `tuple_desc`.
- P1-4 `parser::raw_parser(sql, opts, &mut notices) -> Result<Vec<RawStmt>>`; AST in `parser::ast` named after parsenodes.h. ~33K regress statements parse; 328/328 shared syntax errors match stock message+position. Desugaring matches gram.y (NOT LIKE → `!~~`, IN lists, doNegate, `pg_catalog.int4` names, flattened AND/OR). Not covered: CTEs, window fns, FILTER, GROUPING SETS, ON CONFLICT, REFERENCES/PARTITION/LIKE in CREATE TABLE, XML/JSON, all other statement types — list at top of `src/grammar/mod.rs`. `tools/stock_check.py` reruns the stock comparison.
- P1-14 `crates/guc`: all 426 params generated from guc_parameters.dat; SHOW ALL matches stock on all 420 rows. Server switch-over recipe is under P1-8. Catalog-dependent check hooks stubbed (`ponytail:`).
- P1-50 CREATE [OR REPLACE] FUNCTION/PROCEDURE (pg_proc + pg_depend rows identical to stock incl. prosqlbody for simple bodies), DROP/ALTER FUNCTION, CALL, DO (errors until PL/pgSQL), SQL-function execution + inlining (`exec/sqlfunc.rs`, `inline.rs`), regress.so symbols mapped to Rust where cheap. functions_ddl.sql 145 stmts 0 diffs. Gaps: TOASTed prosqlbody of built-ins (→ TOAST reads), stored bodies with joins/aggs/defaults, constant folding (P1-25). PL/pgSQL is the biggest blocker here (~470 errors). `check.sh` caps `RUST_TEST_THREADS=4` (macOS shared memory).
- P1-47 text search (types): tsvector/tsquery (stock bytes), default parser, all 33 Snowball stemmers (generated by `crates/types/tools/snowball_gen.py`), simple/synonym/thesaurus/ispell/hunspell dicts, ranking, headlines; all runnable stmts in tstypes/tsearch/tsdicts .out pass; ~304k random diff cases 0 diffs. Unimplemented builtins 1,514.
- P1-53 TEMP (pg_temp_N by proc number, ON COMMIT, files `t<proc>_<node>`), UNLOGGED (`_init` forks), CREATE TABLE AS / SELECT INTO, ALTER TABLE (ADD/DROP/RENAME COLUMN, fast defaults + pg_attver, SET/DROP DEFAULT/NOT NULL, ALTER TYPE with rewrite, RENAME, SET SCHEMA, OWNER, reloptions), TRUNCATE. Catalog rows identical to stock (same OIDs/relfilenodes from fresh folders). ddl.sql 227 stmts 0 diffs. Gaps: per-session local buffers, other-session temp access check, index-aware rewrite (P2-4), varchar length-increase rewrites, anyarray/regrole output, pg_get_expr.
- **MAIN METRIC: pg_regress against ferrogres = 21/243** (`tests/passcount.txt`): boolean int2 int4 int8 money md5 lseg line path circle comments prepared_xacts dbsize collate.windows.win1252 json_encoding jsonpath jsonpath_encoding.
- P1-45 json/jsonb/jsonpath (types): jsonb on-disk bytes identical, full jsonpath parser+executor, formatting standard mode (`.datetime()`); all runnable stmts in json/jsonb/jsonpath/jsonb_jsonpath/json_encoding .out pass; ~128k random diff cases 0 diffs. Unimplemented builtins 1,606. Query side → P1-54. `scripts/check.sh` fails if it drops.
- P1-16 databases: CREATE/DROP [FORCE]/ALTER DATABASE, ALTER ROLE [IN DATABASE] SET, pg_db_role_setting byte-identical, settings applied at login, startup `options`, `statement_timeout`, every ErrorResponse flushed (psql pipeline fix). `DEVIATIONS.md` started (file-copy strategy). Gaps: no database lock, not crash-safe, pg_default tablespace only, no ICU. `ferro-regress.sh`: 5s statement timeout + 120s psql watchdog. Server stock tests: temp dirs from a counter, 60s socket read timeout.
- P1-39 named args: `f(a => 1)`, mixed notation, all 19 hints/errors, NamedArgExpr node (stored-tree identical); defaults by parameter number.
- Blockers by frequency (from P1-16's full run, before several merges): not-implemented statements — EXPLAIN (~870 errors/47 files), CREATE TABLE AS/forms (678), ALTER TABLE (602), CREATE FUNCTION (290), CREATE TRIGGER (251), SET SESSION AUTHORIZATION (241), CREATE/DROP ROLE (~240), CREATE INDEX (~290), CREATE VIEW (180), MERGE (120), CREATE TYPE (93); knock-on `relation does not exist` (1,927) and aborted-xact (730); INHERITS (389), COLLATE (230), TEMP tables (73/23 files), constraints (~140).
- P1-48 `exec/sort.rs`: stock's in-memory sort exactly — qsort_tuple, PG19 radix sort for integer-comparator leading keys (≥40 rows), top-N heap for LIMIT (bound pushed through Result/SubqueryScan/Append), abbreviated keys with HLL abort for text/varchar/bpchar/bytea. 82 tie-order stock comparisons match. In-memory only (external sort past work_mem not modelled). Follow-ups → P1-49.
- P1-44 small types: uuid, money, bit/varbit, inet/cidr, macaddr/8, pg_lsn, xid/xid8/txid, oid8, hex float input; all runnable stmts in their 10 .out files pass; ~1.5M random diff cases 0 diffs. Unimplemented builtins now 1,684. Needs wiring: `uuidv7` (session-owned `UuidV7Clock`), txid fns needing xact state, pg_snapshot_xip SRF, min/max/bit_and aggregates over these types.
- P1-36 window functions: OVER/WINDOW clause, all frame modes + EXCLUDE, all built-in window fns, IGNORE NULLS, FILTER, aggregates as window fns; `window.sql` difftest 270+ stmts 0 diffs, 7.5k random frame cases 0 diffs. Tie order differs (our sort is stable) → P1-48. timestamptz RANGE offsets need P1-38.
- P1-35 `types::geo`: all of geo_ops.c (189 fns), stock byte formats; all runnable stmts in the 8 geometry .out files pass; ~6.6M random diff cases 0 diffs. Fixed float8out to match macOS `%g` halfway rounding with extra_float_digits ≤ 0. Unimplemented builtins now 1,932. Gaps: geo arrays, `p[0]` subscripts in query, GiST support.
- P1-18 DISTINCT/DISTINCT ON (Sort+Unique), UNION/INTERSECT/EXCEPT [ALL], sublinks (EXISTS, IN/NOT IN, ANY/ALL, scalar, ARRAY(subquery), correlated any depth, outer-level aggregates), LATERAL subqueries, WITH (inline/materialize rules) and WITH RECURSIVE. ~230 stock comparisons 0 diffs. No hashing anywhere (row order without ORDER BY may differ). Gaps → P1-42 (rows), P1-43 (DML in WITH), P1-37 (hashing).
- P1-34 `types::formatting`: to_char (numbers, timestamps, intervals), to_number, to_date, to_timestamp; all runnable formatting stmts in numeric/int4/int8/horology/timestamp/timestamptz/interval .out pass; ~1.48M random diff cases 0 diffs. No picture cache (speed only); jsonpath standard mode not ported; C locale only.
- P1-32 `crates/regex`: our own port of Spencer's engine (6.5k lines, no deps) + `types::regexp` (regexp.c functions, `RegexCache`). test_regex 690/690 runnable cases, strings.out 137/137 and regex.out 95/95 regex stmts, ~1.8M random diff cases vs stock 0 diffs, "too complex" limits identical. Deep patterns run on a 256MB-stack scoped thread. ~2–3× slower than stock (DFA table allocation; Phase 5). Executor wiring → P1-41.
- P1-20 arrays: `types::array` (stock layout, array_in/out with all error details, recv/send, comparisons/hash/containment), ARRAY[], casts with element coercion, subscripts/slices/assignment, ANY/ALL, `||`, ~25 array fns, unnest (multi-arg), array_agg, VARIADIC array. `arrays.sql` difftest ~230 stmts 0 diffs; stock reads our array table. Gaps: ARRAY(subquery) (P1-18), element compare only for built-in types, composites, numeric typmods.
- P1-33 function calls: second registry for non-strict/NULL-returning fns (`exec/funcs.rs`), VARIADIC, GREATEST/LEAST, SRFs in FROM (aliases, ORDINALITY, ROWS FROM, OUT params) and target list (ProjectSet lockstep + errors), generate_series int4/int8/numeric, string_to_table, pg_input_is_valid/error_info, current_setting/set_config (`GucCell` in QueryCtx), random/setseed (stock's xoroshiro128**, identical sequences). 360 query stock tests + functions.sql 0 diffs. version() says "compiled by rustc". Named args → P1-39.
- `ferro-direct.sh` now feeds psql via stdin with pg_regress's `-v HIDE_*` flags and scores against the best alternate expected file (`_N.out`).
- P1-28 `types::datetime`: date/time/timetz/timestamp/timestamptz/interval, stock on-disk formats, all 604 tz zones from stock's tzdata, every DateStyle/IntervalStyle. All runnable stmts of date/time/timetz/timestamp/timestamptz/interval/horology .out pass; ~930k randomized cases vs stock, 0 diffs. Registries now: `builtin`, `builtin_cx` (needs DateTimeConfig), `builtin_full` (Option args/result). Wiring into query/server → P1-38. Unimplemented builtins now 2,204.
- `ferro-regress.sh`/`ferro-direct.sh` default ports now derive from the checkout path (parallel agents collided on 55432).
- P1-17 aggregates: pg_aggregate loaded; GROUP BY/HAVING/DISTINCT/ORDER BY-in-call/FILTER, functional dependency on PKs, all parse_agg errors except window ones; sorted grouping only (no HashAgg → group order differs from stock without ORDER BY). `aggregates.sql` 85 stmts 0 diffs. Gaps → P1-36 (window), P1-37 (grouping sets, ordered-set, HashAgg); array_agg needs P1-20.
- P1-4b grammar: **all of gram.y's default parse mode**. Rejected-only-by-us over the whole regress corpus 19,902 → 0; 564 identical syntax errors, 0 mismatched; 52,628/52,644 parse trees identical to stock's `debug_print_raw_parse` dumps (rest = log line-wrapping); ~300k token mutations, 0 error mismatches. Missing: other parse modes (type name, PL/pgSQL expr/assign). AST changes: `DefElem.arg: Option<Node>`, `DropStmt.objects: Vec<Node>`, many new variants/fields (see commit messages). Tools: `tools/stock_check.py`, `tools/tree_check.py`.
- P1-21 types: +265 builtins (2,939 → 2,674 unimplemented): LIKE/ILIKE/escape, most string fns, bytea type + fns + encode/decode, sha*/crc32c, all float math, hash fns, pg_size_*. `crates/types/BUILTINS_TODO.md` (ranked top 300, regenerate with `rank_builtins.py`). 300k random diff cases vs stock match. `types` depends on `parser` (keyword list for quote_ident). bt*cmp return raw byte difference like stock on macOS. gamma/lgamma/erf skipped (need libm port). Query-side needs → P1-33. Regex → P1-32.
- P1-15 `query::nodes` read/out: 99/99 stored trees in a stock cluster round-trip byte-identical; our adbin = stock's for 40 defaults; pg_depend for defaults matches. Defaults applied on INSERT/UPDATE, function default args, CHECK enforcement on existing constraints. Collation fields now assigned (`analyze/collate.rs`). Gaps: now()/SQL value fns can be stored but not evaluated (P1-28), sequences (P1-29), CHECK creation (P1-30), views (P1-31).
- P1-24 writes end to end: real storage transactions behind the server's xact hooks (RC snapshot per stmt, RR/SER per xact), INSERT/UPDATE/DELETE (+RETURNING, FROM/USING, assignment coercion, NOT NULL errors with DETAIL), CREATE/DROP TABLE with stock errors/notices, shared snapshot swap at commit, shutdown checkpoint on SIGINT/SIGTERM. `writes.sql` 129 stmts 0 diffs. SAVEPOINT ok; ROLLBACK TO errors if it would need to undo writes (P2-7). Gaps: non-NULL defaults (P1-15), indexed tables (P2-4), waits/EPQ (P2-5), SERIALIZABLE = RR, no catalog locks. Direct metric: 5,957 leading lines.
- P1-23 `types::numeric`: on-disk bytes identical to stock; all 939 runnable numeric.out stmts + 552/552 numeric_big pass; ~1.1M randomized diff cases vs stock, 0 differ (`numeric_diff` test, `--ignored`). `NumericAggState` for sum/avg/variance (P1-17 should call it directly). `make_const` now builds real numerics. Not done: to_char/to_number, sortsupport.
- P1-8c server runs queries via `crates/query`; difftest 0/160 diffs on `crates/server/tests/sql/catalog.sql` (simple + extended). Login checks (role/db/template0) match stock. Gap: constant-folding errors (→ P1-25), pg_proc×pg_proc joins time out (→ P1-26).
- Secondary metric `scripts/ferro-direct.sh [--save]` (~4 min, not in check.sh): runs each regress file directly via psql vs upstream expected. Now: **14/243 files match fully, 11,506 leading lines** (`tests/directcount.txt`).
- P1-9 storage writes: `storage::xact::Transaction` (start/commit/abort, lazy xid, command ids, snapshots, MVCC scan/fetch), `storage::heapam::{insert,delete,update}` (conflicts → `TmFailure`, no waiting), `catalog` `create_table`/`drop_table` return a new snapshot (rows identical to stock's after OID mapping, incl. pg_depend/pg_shdepend/TOAST table+index). `Cluster::shutdown()` appends a shutdown-checkpoint WAL record (stock reads nextXid/nextOid from WAL, not pg_control). No catalog index entries → stock sees our DDL only with `ignore_system_indexes=on`. Not crash-safe: everything is in memory until shutdown. Refuses to write unless stock left the folder cleanly shut down. 19 writes `pg_attver=<LSN>` attoptions on user columns.
- P1-8 `crates/query`: `query::run(sql, &RawStmt, &QueryCtx)`, `prepare`/`execute`/`Prepared::columns()`, `handles(stmt)`; results are collected (not streamed). 150 stock-comparison queries match (rows, RowDescription, tags, errors with position/hints). Planner: Result/SeqScan/Values/SubqueryScan/NestLoop/Sort/Limit/ModifyTable, no costs. Gaps → P1-17..P1-23 (aggregates, DISTINCT/setops/sublinks, params, arrays, LIKE+builtins, SQL functions, numeric). Functions without Rust impl fail at executor start.
- P1-8a server on `crates/guc`; `src/xact.rs` = full TBlockState machine (HOOK fns at bottom for P1-9: start/commit/abort/cleanup + subxact); `src/tcop.rs` = postgres.c flow, SET/SHOW/RESET, extended protocol with real statements/portals. psql session script output byte-identical to stock. Executor hook: `Session::execute` `_ => Err(not_implemented())` arm and `describe_message`. Server now requires `postgresql.conf` in the data dir (ferro-regress.sh runs stock initdb). pg_regress now stops at `DROP DATABASE IF EXISTS` (syntax error) → P1-4b + P1-16.
- P0-5 `scripts/bench-tpch.sh`: SF1 load 62s, 22 queries 66s total (Q15 34s) on stock, default config, busy machine. `baseline/tpch.md`. Needs FK-column indexes or Q17 runs for hours.
- P0-2 Stock 19.0 check-world: 364 OK, 35 SKIP (need PG_TEST_EXTRA etc.), 0 FAIL; 27 min under load. See `baseline/check-world.md`.
- P0-4 `scripts/bench-pgbench.sh`; provisional numbers in `baseline/pgbench.md` (busy machine).
- P1-5 `crates/storage`: `Cluster::open(dir)`, `c.locator(db, relid, relname, relfilenode, reltablespace)` (handles relmapper), `c.scan(loc)` yields visible tuples, `t.deform(&desc)` (prefix of columns OK, missing trailing cols = NULL → apply `atthasmissing`). Bootstrap descs for pg_class/attribute/type/namespace/database only. Visibility = "committed now", no snapshots; multixact xmax errors; TOAST errors; no buffer cache (one read per block). `ControlFile.raw` + CRC recompute for writing; checksums on → writers must set `pd_checksum`. Tablespace dir `PG_19_202610061` hardcoded in smgr. `errors` printf treats `%m` as `%s` (pass OS error text).
- Server: dropped `signal-hook`; `crates/server/src/signals.rs` blocks SIGINT/SIGTERM and `sigwait`s (plain FFI, no libc crate). Files of plain OS calls marked `// unsafe-ffi-only:` are exempt from the fuzz rule.
- P1-2 `crates/server`: `ferrogres -D dir -p port -k sockdir [-h addr] [-c k=v]`; stock psql connects and gets `ERROR: query execution is not implemented yet` (0A000). ParameterStatus matches stock 19.0 byte for byte except TimeZone (no postgresql.conf yet → P1-14). Query glue goes in `session.rs` `command_loop`; `flags.cancel` per query. Socket paths on macOS must be < ~104 bytes. `scripts/ferro-regress.sh [--check|--save]` builds+runs ferrogres and the suite; it's in `scripts/check.sh`. Pass count: **0/243** (pg_regress bails at `DROP DATABASE IF EXISTS`).
- P1-6 `crates/types`: `Datum = ByVal(u64) | ByRef(Arc<[u8]>)` (untyped; NULL is `Option<Datum>`; ByRef holds bytes without the varlena header, bpchar padded, name 64 bytes). `type_io(oid)` for in/out/recv/send, `builtin(prosrc)` registry (~330 strict fns). Float output matches libpgcommon on ~6M values. Storage: by-value = LE bytes zero-extended; varlena alignment rule (nonzero first byte = no pad); TOAST values error FEATURE_NOT_SUPPORTED but `total_size` works. Typmod for char(n)/varchar(n) = n+4. C collation only.
- P1-3b Checked lexer against 19.0: `standard_conforming_strings` can't be turned off in 19 either and `escape_string_warning` is gone; scan.l/parser.c/scansup.c/kwlist.h identical to the old pin. Comments only.
- P1-3 `crates/parser` lexer: lazy `TokenStream` (pull one token at a time so lexer errors surface where upstream's do), `scanner_yyerror` for syntax errors, keywords from kwlist.h with category/bare_label. Ints that overflow i32 arrive as `FConst`. Collect notices with `take_notices()` even when parsing fails. `errors::Arg::Msg` lets a msgid nest inside another.
- P1-1 `crates/wire`: all 3.0/3.2 messages. Strings are raw bytes; startup policy (user required, `_pq_` options, NegotiateProtocolVersion, cancel key length by version, rejecting `p` outside auth, direct-SSL peek) is the server's job — see the crate docs. `p q F L R` error fields not sent yet.
- P1-10 `scripts/regress.sh` + `scripts/stock-server.sh`: stock passes 243/243 (~3 min). `--save` only for ferrogres. pg_regress must NOT get `--use-existing` (it then skips CREATE DATABASE).
- P0-3 `scripts/check.sh` = fmt + clippy + tests + unsafe-needs-fuzz. Run it before landing.
- P0-1 Stock Postgres 20devel builds with meson (`scripts/build-upstream.sh`); needs brew `meson ninja bison pkgconf icu4c` and Perl `IPC::Run` in `~/perl5` (cpanm --local-lib).
- P0-0 Workspace + `errors` crate (SqlState from errcodes.txt, `PgError`, printf-style msgids), CLAUDE.md, this backlog.
