# Backlog

The source of truth for what's done and what's next. How to claim and finish a
task: see `CLAUDE.md`. Status is one of `todo`, `doing (<who>)`, `done`, `blocked (<why>)`.
Later phases are coarse on purpose; split them into tasks when we get there.
Finished tasks are archived in `docs/backlog-done.md` (grep it by task ID); a dep
that isn't in this file is done.

## Current state (lead, 2026-12-16)

- **History rewrite 2026-12-17 (owner OK):** main rewritten to drop fuzz/target (old tip c98bd946); p5-58 and p5-60 transplanted onto it; nothing old left.

- **Phase:** 5, speed (owner: functionality first, then perf to 1.0x stock judged on Linux, then the soak run P9-11).
- **Last batch check** (P5-50 merge, 2026-12-16): stock 569/569, check ok, regress 243/243, isolation 139/139,
  contrib 197/197, modules 8/8, ecpg 66/66, qfuzz clean. TAP 25,277/25,485 (`tests/tap-passcount.txt`).
- **Perf next, by impact:** P5-59 btree insert in place (COPY with index, tpcb; doing), P5-36 rest (index path costing ~19%), P5-58 TPC-H per-query (Q17/Q6/Q13), P5-36 rest (planner CPU per statement),
  P5-53 Q9 LIKE estimate, P5-50 rest (join output columns), P5-52 bgwriter (measure first), P5-32 re-baseline
  every benchmark (baseline/parity.md's top tables predate the 2026-12-16 work).
- **Machine rules:** at most 2 agents; only one while a batch check or whole-stock run is going (memory);
  Linux perf tasks one at a time (shared `ferro-linux-work` volume and CPU); macOS allows 32 SysV shm
  segments machine-wide, so whole-stock runs use `--test-threads=4` and parallel shm failures are rerun alone;
  clear orphaned shm segments (ipcs, nattch 0) after crashes.
- **Merge hygiene:** after each merge remove the worktree (incl. its `target/`, the disk filled once), branch,
  TAP dirs and the task's processes; rerun a single stock failure alone before believing it.
- **Benchmarks:** `scripts/linux-check.sh` rsyncs by checksum (2026-12-16), so switching trees rebuilds
  correctly; earlier Linux before/after pairs measured branch-then-main may have used a stale binary.

## Questions

Decisions that need a human. Agents: add here, then work on something else.

Open:
- Q11. Post-quantum details (plan.md 'Post-quantum only', owner 2026-12-10). Lead's defaults, change any: (a) server certificates: accept classical (RSA/ECDSA) and ML-DSA certificates; key exchange is what must be post-quantum (it protects recorded traffic), a certificate signature only matters against a live attacker during the handshake, and ML-DSA client support is still rare. Strict alternative: ML-DSA certificates only. (b) cleartext `password` auth method (also used by LDAP/RADIUS): allowed only on `hostssl` lines (so only inside ML-KEM TLS), refused on `host`/`local`. (c) non-TLS connections stay allowed (local sockets, `host` lines) like stock, since nothing crosses them encrypted; strict alternative: TCP only via TLS.
- Q9. Client tools: which do we rewrite and which keep using stock binaries? P7 covers psql/pg_dump, P9-7 initdb/pg_ctl/pg_controldata/pg_resetwal/pg_upgrade/pg_checksums. Undecided: pg_restore, pg_dumpall, pgbench, vacuumdb & other scripts, pg_isready, pg_basebackup, pg_receivewal, pg_recvlogical, pg_rewind, pg_waldump, pg_amcheck, pg_verifybackup, pg_combinebackup, ecpg. Lead's suggestion: rewrite only what reads our on-disk format or must ship in the embedded/WASM build (pg_waldump, pg_amcheck, pg_basebackup/pg_verifybackup/pg_combinebackup, pg_rewind); keep stock's pure protocol clients (pgbench, vacuumdb, pg_isready, pg_receivewal, pg_recvlogical, pg_restore, pg_dumpall, ecpg) as supported clients.
- Q10. JIT: no task or deviation today (pg_jit_available() errors, jit* GUCs do nothing). Lead's suggestion: deviation 'same as stock built without LLVM' (pg_jit_available() = false, jit settings accepted and ignored, as stock without --with-llvm); revisit in Phase 5 if ever.

Answered:
- Q12. Global allocator: owner 2026-12-16: no mimalloc (C); write our own allocator in Rust (unsafe allowed, with its fuzz target) -> P5-51. Measured target: mimalloc via LD_PRELOAD (P5-47).
- Q8. XML support: (a) in Rust (owner 2026-12-09): new `xml` crate (parser on an existing crate from Cargo.lock such as roxmltree/quick-xml, or hand-written if libxml's error texts need it), hand-written XPath 1.0 and an XSLT 1.0 subset; libxml's error texts matched where feasible, the rest in DEVIATIONS.md; behind a Cargo feature `xml`, default off until `xml.out` matches (until then `xml` keeps passing on xml_1.out). Tasks P1-355a..e.
- Q7. TLS library (P9-3): `rustls` (owner 2026-12-09). Crypto provider: aws-lc-rs or ring natively; ring (or rustls-rustcrypto) for WASM, to verify when P9-3 starts. TLS behind a default-on Cargo feature so a WASM build can leave it out (host supplies the transport). Map ssl_* GUCs where rustls has an equivalent; DEVIATIONS.md entries where not (e.g. OpenSSL cipher strings in ssl_ciphers).
- Q6. PL/Perl and PL/Python: (a) not shipped (owner 2026-12-09). Their upstream tests check Postgres's glue to the interpreters, which only exists if we embed them. DEVIATIONS.md lists src/pl/plperl, src/pl/plpython and the 6 transform contrib modules (contrib-regress.sh: "not shipped", total 165 -> 155). The language API gets our own Rust tests (P8-7). P8-8/P8-9 deferred.
- Q5. pgcrypto: (a) RustCrypto crates (md-5, sha1, sha2, hmac, aes, blowfish, des, cast5, rsa, miniz_oxide etc.), small pure-Rust deps. Task P1-318.
- Q4. zstd FPIs in WAL: (b) `ruzstd` (pure-Rust decoder). Task P2-3b.
- Q3. ICU collations: (b) implement the Unicode Collation Algorithm in Rust with generated CLDR root tables (no ICU dependency, WASM-friendly), root first, then attributes/tailorings. Tasks P1-244, P1-245.
- Q1. Push finished tasks straight to `main`. No GitHub Actions CI until a beta (CPU credits); all checks run locally via `scripts/check.sh`.
- Q2. Use official TPC-H `dbgen` locally; never commit it.

## Phase 0 — Baseline

(9 done tasks archived in docs/backlog-done.md.)

### P0-6 Clean speed baselines on an idle machine
- status: todo (needs a time with no agents running; ask the human or run between batches)
- deps: P0-2, P0-4
- owns: baseline/
- do: rerun `scripts/check-world.sh` (wall time), `scripts/bench-pgbench.sh 54320 "" 60` and `scripts/bench-tpch.sh` with nothing else running; update the files in `baseline/`.

## Phase 1 — Thin slice

Target is **Postgres 19.0** (`upstream/` at `REL_19_0`). Phase 1 opens a data folder made by **stock `initdb`** and reads its catalogs from disk,
so we get pg_type/pg_proc/pg_operator for free. Our own initdb comes later (P2).
Writes in phase 1 have no WAL yet (P2 adds it).

(502 done tasks archived in docs/backlog-done.md.)

### P1-58 query — stored Query trees with sublinks (readfuncs)
- status: todo (reader now handles sublinks/joins/CTEs/setops via P1-31; re-survey built-in prosqlbody calls)
- deps: P1-15, P1-18
- owns: crates/query (nodes read, sqlfunc inlining)
- do: (audit 2026-12-13: Reader accepts hasSubLinks and reads SubLink nodes, nodes/read.rs) left: survey every built-in pg_proc row with prosqlbody and call it through the server (obj_description, information_schema._pg_char_octet_length, ...), fix any other `not supported yet` node field, list what is refused.
- done when: every built-in pg_proc row with prosqlbody whose features we support can be called through the server (list the rest).

### P1-66 PL/pgSQL leftovers
- status: todo (p1-66b merged: Guc::changes() counter; Spi::refresh_settings (doc comment = design) rebuilds dt/io config before each SPI statement/expr when a GUC changed, per-call cache per zone, try_guc skip when borrowed; LANGUAGE sql transaction statements -> stock msg; SQL function returning a value whose last stmt is utility rejected at CREATE; stock test plpgsql_set_datetime. Gaps: within one top-level statement, values after a GUC-changing function call use the old settings (select set_config('TimeZone','X',false), ts::text); locale/custom/xml config fields not refreshed mid-call) (p1-66a merged: FROM coldef lists checked like stock in PL/pgSQL RETURN/RETURN NEXT/RETURN QUERY (was unchecked / XX000), host refuses wrong-width rows from any language; CALL atomic when proconfig set (COMMIT -> invalid transaction termination), ALTER ... SET keeps earlier items, pg_get_functiondef reads PgProc.proconfig; DateTimeConfig.xact_start is an atomic XactStart set by SPI at the next transaction (now() after COMMIT in procs); tcop: statements of a simple query keep the message's statement_timestamp. Stock tests plpgsql_coldef, plpgsql_proconfig, plpgsql_xact_timestamp) (core done; left: SET ROLE/SESSION AUTHORIZATION via SPI, nested record subfield assignment, record system columns, ALTER TYPE in PL, refcursors shared with SQL FETCH, CURRENT OF $n, dedupe varcmds.rs vs tcop.rs)
- deps: P1-55
- owns: crates/plpgsql, crates/query (SPI), crates/server
- do: COMMIT/ROLLBACK in procedures and DO (non-atomic SPI), SET/SET LOCAL and other server-side utility (COMMENT…) via SPI, SQL-level FETCH/MOVE on PL/pgSQL cursors, WHERE CURRENT OF, composite values once P1-42 lands, exception blocks with real subtransactions once P2-7 lands.
- done when: `plpgsql.sql`/`plpgsql_transaction.sql` remaining non-trigger hunks match.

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
- status: todo (p1-75b merged: verified list: ON PARAMETER grants, planner IMMUTABLE folding, index/CHECK denial timing, pg_ls_logdir/pg_get_keywords/slot fns all already matched. Fixed: EXECUTE unchecked in PL/pgSQL simple expressions (Spi::eval_simple) and ALTER TABLE ADD COLUMN DEFAULT / ADD CHECK / stored generated (security); SET ROLE / SESSION AUTHORIZATION in PL/DO/EXECUTE; is_superuser ParameterStatus only when role/session_authorization moved (with_query_ctx records them); login WARNING to client (startup_notices); replication origin void fns return void, pg_stat_reset_replication_slot 22023. Stock tests acl_followups, repl_slot_origin_fns, acl_login extended. Left: postgres_fdw RowDescription before connection error (tcop sends description before executor start: split stream_plan or ext hook); SQL function body statements after in-body SET ROLE run as the old role; same-statement current_user after a role-changing fn; EXECUTE checked before folding (false AND f() errors, stock folds first; needs check after folding in plan/); denied fn inside inlined SQL fn lacks 'during inlining' context; INSERT DEFAULT VALUES denied default errors at Execute not Bind) (p1-75a merged: security fixes: role/session_authorization via set_config()/startup -c/ALTER ROLE|DATABASE SET now check membership (any login could become superuser), refused inside SECURITY DEFINER / restricted ops, function SET role clause honoured; EXECUTE checked for functions in CHECK/domain constraints, index exprs/preds, partition keys/constraints, trigger WHEN, COPY defaults/WHERE, RLS policies (no inlining without EXECUTE); CONNECT privilege + role/db CONNECTION LIMIT at login; other sessions' temp schemas refused (isTempNamespace via backend id), own temp schema needs TEMP; superuser-only GUCs need pg_read_all_settings; LOAD limited to $libdir/plugins; DO checks language USAGE; pg_stat_activity backend_type visibility. Also: function SET search_path applies to SQL body, ALTER ROLE SET with CREATEROLE+ADMIN, misc messages. Stock tests acl_audit (1102 stmts), acl_login. Follow-ups (p1-75b): GRANT SET/ALTER SYSTEM ON PARAMETER + pg_parameter_acl missing (we refuse what stock allows); SET ROLE / SET SESSION AUTHORIZATION statements in procedural code; planner folds IMMUTABLE calls without EXECUTE check (stock errors at Bind; plan/); no WARNING to client when ALTER ROLE SET value fails at login; denied fn in index/CHECK fails at first eval not at compile; postgres_fdw result header before connection error; missing pg_ls_logdir, replication slot fns, pg_get_keywords)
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

### P1-79 operator classes for other index AMs, regoper
- status: todo
- deps: P1-63
- owns: crates/catalog, crates/query (opclass DDL, typeio)
- do: CREATE OPERATOR CLASS/FAMILY for gist/gin/spgist/brin (their IndexAmRoutine properties and `amadjustmembers`), regoper/regoperator input+output, then the schema-permission cases from create_operator.sql in `tests/sql/opcmds.sql` (after P1-78).
- done when: `create_operator.sql` fully matches stock.

### P1-81 constraint leftovers
- status: todo
- deps: P1-30
- owns: crates/catalog, crates/query (tablecmds, ON CONFLICT)
- do: (audit 2026-12-13: deferred unique checks (unique_key_recheck), EXCLUDE (indexcmds.rs), ALTER CONSTRAINT, RETURNING old/new, excluded.* already done) left: PK on tables with inheritance children, predicate_implied_by arbiter inference, ON CONFLICT on views/partitions edge cases, rebuilding constraints/indexes on ALTER COLUMN TYPE if any case is missing.
- done when: `constraints.sql`/`insert_conflict.sql` hunks left are other features.

### P1-83 constant folding leftovers
- status: todo
- deps: P1-25
- owns: crates/query (plan/clauses.rs, explain)
- do: planning errors of grouping-set queries come at Parse not Bind in the extended protocol (fold via prepare_for_bind there too); `textregexeq_support`/`regexp_fixed_prefix` + LIKE prefix → index range conds; evaluate SQL functions before inlining where stock does (CONTEXT `SQL function "substring" statement 1`); fold constants in plans built outside `prepare` (SQL function bodies, SPI/PL/pgSQL, CREATE TABLE AS); `expr_is_nonnullable` simplifications (IS NULL / IS DISTINCT FROM / COALESCE on NOT NULL cols); prosupport simplification + `simplify_aggref`; empty-plan propagation through joins; HAVING false shows `Aggregate` + `Filter: false` like stock; fold FieldSelect of a constant record; EXPLAIN's Describe in the extended protocol (RowDescription "QUERY PLAN").
- done when: constfold-related explain blocks in the suite match.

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

### P1-94 domain leftovers
- status: todo
- deps: P1-91
- owns: crates/query (analyze coercion, typecmds), crates/catalog
- do: literals coerced at parse time to containers of constrained domains (`'{0}'::posint[]`) need session/Env in the analyzer (today "input of type X is not supported yet"); subscript/field assignment into domain arrays/composites; record_ops btree for UNIQUE on composite domains; SQL fn returning a domain over composite; ALTER TYPE ALTER/DROP ATTRIBUTE vs domain constraints; ALTER DOMAIN OWNER/SET SCHEMA; the 12-OID drift vs stock early in domain.sql (find which objects stock allocates OIDs for that we don't).
- done when: domain.sql runs unmodified (no `::text::` workarounds) with 0 diffs.

### P1-264 planner: inline / constant-fold non-set functions called in FROM (join, rangefuncs EXPLAIN)
- status: todo
- deps: P1-259
- owns: crates/query/src/planner/inline.rs
- done when: join regress hunks with `mki8`/`mki4`/`f_immutable_int4` in FROM match (stock folds the call to a Result/Function Call and drops the RTE: prepjointree.c preprocess_function_rtes / inline_function); set-op hashed vs sorted choice accounts for a final ORDER BY (prepunion.c). Low priority: EXPLAIN-only.

### P1-339 planner plan-shape leftovers from P1-335
- status: todo (lateral pull-up item folded into P1-348)
- deps: P1-335, P1-333
- owns: crates/query/src/plan (pullup of LATERAL subqueries, attr_needed, clause operand order), crates/query/src/explain
- do: from P1-335: simple LATERAL subqueries with outer joins or PHVs are not pulled up where stock flattens them (join.out `v.k > s.x`, `s.a < s.c`, b2/i8b2 cases); join clause pushed onto a LATERAL subquery prints operands as written (`(q.a = x.a)` vs stock `(x.a = q.a)`); join Output lists unneeded columns (missing attr_needed entry treated as needed); Subquery Scan with Filter shows unread columns in Output (reltarget misses EC-derived columns; ponytail in explain).

### P1-365 outer-join-aware Vars (varnullingrels) and EC members from the nullable side (join.out 5685, last regress hunk)
- status: todo (p1-365c attempt 2026-12-10 landed nothing; last join hunk is P1-380, not nullingrels. p1-365b merged: EC members compare varnullingrels (equivclass::same, joinpath same_member, nullingrels::equal/nulled); WHERE/inner-ON equalities on a nullable side above its outer joins become nulled EC members (relids = nulling joins' min sides, Sj/OuterJoin.ojrelid, sj_null_scopes); nulled Vars aren't index columns; partkey equi-join strips nulling. join.out 5685 hunk matches; remaining join hunk ~10998 (whole-row COALESCE plan, predates 365b, maybe P1-370). NEXT = slice c: per-join-domain classes (domain, ec_ok) still kept; oj_clause / semi-join ec_ok operands not nulled members; reconsider_left skips nulled + top_consts workaround; reconsider_full should strip nulling; Build members use null_scopes; SjeInfo uses below; NullingRels::eq still always true (pathkeys, group/sort, partprune::same); qual placement (Flat::delay, nullable(), nullable_rels, without_inner_phvs/alias_joins, nullable_items/null_whole_rows) and join removal (removable_left_join, uses_outside, change_varno) untouched; setrefs NRM matching untouched. Earlier: p1-365a merged: nodes/nullingrels.rs (design note): NullingRels(BTreeSet<usize>) field varnullingrels on Var (PHV = Var attno>=10000 so same field), PartialEq always true for now (no plan change); ojrelid = JoinTree.rtindex; out/read :varnullingrels (b ...) like stock (old position guess removed). Set in analyzer (markRelsAsNulledBy/markNullableIfNeeded incl. USING/merged cols, whole-row, *, grouping sets), read.rs alias flattening, pullup.rs (pullup_replace_vars_callback), sublinks.rs renumber, reduce_outer_joins / join removal / RESULT removal drop marks, rewrite map_rtindexes, generated.rs; mark_positional for whole-row PHVs, alias_placeholders, MERGE (ponytail: MERGE marks differ from stock). Debug checker nullingrels::check in plan_level (setrefs message). Slice b must switch: EC membership (equivclass.rs same(), joinpath same_member(); drop per-join-domain classes), qual placement (Flat::delay -> marks, nullable(), nullable_rels, without_inner_phvs/alias_joins, nullable_items/null_whole_rows), join removal (analyzejoins removable_left_join, uses_outside, self-join change_varno), setrefs tlist matching (NRM_EQUAL/SUPERSET/SUBSET; scan_phvs, expand_phvs), then make NullingRels::eq real (pathkeys, group/sort matching, partprune::same))
- deps: none
- owns: crates/query/src/plan, crates/query/src/analyze (Var nullingrels), crates/query/src/nodes
- do: PG16+ marks each Var with the outer joins that can null it (varnullingrels; parser marks in transformJoinOnClause/markNullableIfNeeded, prepjointree/initsplan maintain it) so equivalence classes can hold `t2.x` (nullable) apart from `t2.x` below the join; stock then puts WHERE equalities reading the nullable side into ECs (join.out ~5685). Our Vars lack nullingrels. Design first: a minimal representation (bitset of outer-join RT indexes on Var/PHV), where it must be set and kept, and which planner decisions read it (EC membership, qual placement, join removal, reduce_outer_joins). Slice it: (a) representation + parser/prepjointree marking with no behaviour change, (b) EC members with nullingrels, (c) remove the ad-hoc substitutes it makes redundant.
- done when: join.sql matches join.out (regress 243/243) with no other file regressing.

### P1-383 PL/SQL btree comparison procs in index build/scan and partition routing
- status: todo
- deps: P1-382
- owns: crates/storage/src/nbtree (BtIndex/KeyCol lifetime), crates/catalog (btree_with), crates/query (partsupport.rs, indexcmds, vacuum, cluster, exec/indexscan.rs, partition.rs, hashutil, plan/indxpath)
- do: from P1-382 slice a: CREATE INDEX on an opclass with a PL/SQL cmp proc still errors 'btree operator class "x" is not supported yet' (stock succeeds). Give storage::nbtree::BtIndex/KeyCol a lifetime with cx: Option<&'a dyn SupportCx> (call_cmp/sort_cmp -> compare_cx); ~70 BtIndex mentions (Cow in BtScan, toast.rs 'static no cx, catalog::btree_with, indexcmds, vacuum, cluster, indxpath, exec/indexscan.rs); BtScan::shared crosses threads (keep cx out of parallel or make SupportCx Sync). partsupport::btree returns Support::proc and callers pass the statement's ExecCx / a QueryCtx SupportCx (Spi::from_ctx) for build, scan, vacuum, cluster, DML index maintenance; partition routing/bounds (partition.rs, hashutil) likewise (explain_ctas_partopclass shows the failure mode when switched without a cx).
- done when: opclass_plsql_cmp.sql adds index build + index scan + a partitioned table by such an opclass, matching stock.

### P1-367 postgres_fdw: DELETE RETURNING old.* NULL, direct modify of joins, EPQ recheck
- status: todo (p1-367a merged: diff 3227 -> 3030 (123 -> 117 hunks): DELETE/UPDATE RETURNING old/new read the wrapper's row (row-by-row, direct, batch); scan no longer fetches the target's RETURNING columns; UPDATE ... FROM / DELETE ... USING sent as one remote statement (inner-join quals to WHERE, target on non-nullable side of outer joins, RETURNING other rels' columns/whole rows); public API: ext::fdw DirectRel.rti + join: Option<DirectJoin>. Gaps: remote RETURNING list puts target columns first (stock interleaves); joins needing $n params fall back to row-by-row; non-direct join modifies differ in row-mark whole rows and local EPQ join order. Left: item (3) EPQ recheck)
- deps: none
- owns: crates/contrib/src/postgres_fdw, crates/ext/src/fdw.rs, crates/query/src/fdw/api.rs, crates/query/src/exec (EPQ)
- do: from P1-340g: (1) wrong result: `DELETE ... RETURNING old.c1` on a foreign table returns NULL (stock returns the deleted value). (2) direct modify of joins: UPDATE ... FROM / DELETE ... USING sent as one remote statement (Foreign Update/Delete over a join; needs a join form of DirectRel in ext::fdw and UPDATE ... FROM deparse: postgres_fdw.c postgresPlanDirectModify, deparse.c deparseDirectUpdateSql with from list) (~70 diff lines). (3) executor runs the EPQ outer plan (RecheckForeignScan / fdw_recheck_quals in the API) for concurrent-update rechecks on foreign joins; local EPQ join orders vs stock.
- done when: (1) matches stock in a stock test; postgres_fdw diff shrinks; an isolation-style test shows EPQ recheck on a foreign join behaves like stock.

### P1-352 plan advice leftovers from P1-344
- status: todo (item 1 done in p1-353: Enable.gathermerge, disabled Gather Merge at scan/join/eager-agg/upper levels, Disabled: true; stock test parallel_plans. New: SELECT DISTINCT b ... ORDER BY b over a parallel scan doesn't use parallel partial DISTINCT; final path choice lacks stock's fuzzy cost + pathkeys comparison (Unique over Sort over Gather); window function over partitioned table shows extra Result above Append with reordered columns)
- deps: P1-344
- owns: crates/query/src/plan, crates/query/src/plan_advice.rs, crates/query/src/explain
- do: (1) with enable_gathermerge = off we still pick Gather Merge where stock puts Sort over Gather (wrong plan, check first); (2) SubPlan disabled count covers advice only, not enable_* (stock counts both); (3) pulled-up UNION ALL leaf: stock keeps the dead RTE so later leaves are numbered unnamed_subquery#2 (we print unnamed_subquery; PLAN_ADVICE removed from that query in the stock test); FROM-less inner subquery under a UNION ALL leaf keeps the leaf as member (stock uses its RESULT RTE); (4) from p1-344b: nestloop param ids renumbered for display only, extParam via leave-one-out parallel safety, overexplain RTE in-from-clause guessed / lateral always false, Append width over partitioned table 68 vs 22.
- done when: (1) matches stock in a stock test; the rest as cheap.

### P1-350 non-UTF-8 encoding leftovers from P1-346
- status: todo (p1-350f merged: types::mb::byte_chars() (thread-local, SQL_ASCII db: every byte is a char; -> P1-373 moves it to the session) used by the char helpers: substr/substring (regex/SIMILAR), left/right/reverse, lpad/rpad/overlay/translate, split_part, btrim/ltrim, LIKE/ILIKE _, regex, char(n)/varchar(n), format/to_char; chr(128..255) = raw byte; text_name/namein/bpchar_name clip at 63 bytes; namerecv counts stored bytes; ruleutils suffixed uses clip_stored. Left: results ending mid-character print without the partial bytes (output fns return String; stored bytes right); non-UTF8 input bytes refused (E'\xff', WIN1252 0x81); SQL_ASCII identifiers clip on a char boundary (62 vs 63 bytes); SQL_ASCII non-C locale case mapping unchecked. Earlier c/d gaps.) (p1-350e merged: jsonb object keys sorted by stored (length, bytes) in LATIN1/WIN1252/EUC_JP (types::mb::set_db_encoding thread-local set in session.rs, passed to parallel workers/on_big_stack: deviation from 'state in session struct', like bufmgr/xlog thread-locals); identifiers/names clipped at 63 bytes of the db encoding with stock's NOTICE (lexer, namein, makeObjectName, guc::truncate_identifier) and btnamecmp no longer collides long names; SQL_ASCII length/char_length/bpcharlen/position/strpos/ascii count bytes, lexer escape errors name the db encoding. Left: SQL_ASCII substr/left/right/reverse/LIKE/regex/lpad/chr/repeat/translate still by chars; raw non-UTF8 bytes can't be held in memory text (E'\xff' in SQL_ASCII, 0x81 in WIN1252 error where stock stores the byte; stock doesn't reject undefined WIN125x bytes); SQL_ASCII ident clip mid-char; namerecv/ruleutils/typecmds clips. Plus c/d gaps) (p1-350d merged: GinIndex.enc, entry keys converted, entry order on stored bytes (types::encoded_gin, collated_builtin), jsonb_ops length limit/hashed keys and jsonb_path_ops hashes on stored bytes; GiST tsvector signatures over stored lexemes, INCLUDE text converted; SP-GiST StoredTextOps (radix tree on stored bytes); BRIN form/deform convert text summaries; pageinspect brin/gist items decode text; pages = stock in LATIN1/EUC_JP. d gaps: GiST INCLUDE of nested types, SP-GiST INCLUDE text, btree_gist/pg_trgm keys, amcheck verify_gin reads keys raw. Remaining items: (3) jsonb output order by encoding, (5) SQL_ASCII/WIN125x/name truncation, plus c/d gaps) (p1-350c merged: wparser ParseCtx (ctype + multibyte) from the tsearch cache: C ctype + multibyte -> non-ASCII alpha, else db ctype decides (LATIN1 C: 'éa' -> 'a'); Kind::TsQuery transcode (operands converted, crc recomputed, operand area order kept); dbenc read_shape treats base varlena typcategory 'S' as text (citext declares CATEGORY 'S'; covers citext arrays and btree keys); stock tests incl. builtin C.UTF-8 db. c gaps: only alpha/alnum follow ctype (digit/space/xdigit, tsquery t_isalnum, str_tolower, dictionaries stay C), PG_UNICODE_FAST not tested, any category-S ext type treated as text, tsquery operand > 4095 bytes after conversion errors internally, citext hashing UTF-8. p1-350a+b merged. Next, in order: (1) to_tsvector in a C-locale non-UTF-8 db treats non-ASCII as letters (wrong result: stock 'éa' -> 'a'); (2) GIN/GiST/SP-GiST/BRIN keys still UTF-8 on disk (text[], jsonb_ops, tsvector, jsonb_path_ops/GiST signature hashes, SP-GiST/BRIN text; needs encoding on GinIndex, literal in plan/indxpath.rs); (3) jsonb output order when key order differs by encoding (jsonb in memory must know the db encoding); (4) citext/tsquery stored UTF-8; (5) SQL_ASCII char semantics, undefined WIN125x bytes, name truncation at 63 db-encoded bytes; btree on a composite column whose type is altered later keeps index-build shapes; run conversion.sql/collate.* directly. Original list below)
- deps: P1-346
- owns: crates/types (text storage encoding, mb), crates/storage/src/dbenc.rs, crates/server/src/clientenc.rs, crates/parser/src/lexer.rs
- do: text inside arrays/composites/jsonb/tsvector/domains/extension types and shared catalogs stays UTF-8; hashtext/hash indexes/partitions and GIN/GiST/SP-GiST/BRIN keys hash UTF-8; SQL_ASCII has char not byte semantics; undefined WIN125x bytes rejected; name truncation at 63 UTF-8 bytes; single-byte libc collations compare code points; SJIS user-defined chars (\xf0\x40) rejected (no UTF-8 mapping for in-memory text); multibyte byte escapes split across quote-continued literals validated per literal; binary output inside arrays/composites/tsvector/xml unconverted; binary Bind params unsupported; EUC_KR/EUC_CN untested, no MULE_INTERNAL/EUC_TW/BIG5 direct converters. Slice by what a stock test can show.
- done when: stock tests cover arrays/jsonb/hash partitions in a LATIN1 and an EUC_JP database matching stock.

### P1-349 join leftovers from P1-348
- status: todo (p1-349e merged: join 1 query left (5685). e: 10393 RESULT RTEs removed under grouping sets (lone one kept), PHV at a scan inlines moved columns; 4802 param Append allows RESULT members (gated by translated join clauses, cost_resultscan), param joins with LATERAL inner (required outer, param_source_rels, no Materialize), PHV projection over Append as its own Result, nestloop params registered before descending (prints (1)); 4491 moved-down clauses exclude the join's own clauses; eqsel looks through domain coercions (next --regress run checks other files). Left: 5685 EC members from the nullable side of an outer join (needs varnullingrels / outer-join-aware EC members: own task); display-only: PHV eval cost charged in nestloop outer (195.34 vs 195.33), join widths count PHV widths. Earlier: p1-349d/c notes in git history)
- deps: P1-348
- owns: crates/query/src/plan, crates/query/src/explain
- do: join 34 hunks. PHV group: 4491 (volatile lateral ss0 stays Subquery Scan with PHV at its scan; we flatten to Result showing $0), 4802 (COALESCE(t.i,(1)) evaluated too high), 4836/4860 (constant PHV at the nestloop's left rel, paramassign.c identify_current_nestloop_params; our join search waits for the full eval set), 4892/4935 (PHVs with SubLinks: second InitPlan expr_2, keep Subquery Scan ss1), 10393 (grouping sets + nulled whole-row PHV; wrap skipped under outer joins). Join order/cost 4258, 5655, 6175, 6241, 6877, 7799; SubPlan numbering 7588, 7611, 7703, 7730; Memoize 7527, 7543, 10452; join removal 7879, 7911; self-join elimination 9867, 9881; parallel 3094; backward index scan 2840/2851; outer-join WHERE as EC members 5685; column_udt_usage.* 5029; function-scan PHV order 9541; lateral UNION ALL quals 10845, 10855, 10879; partition_join 1710. Scratch: build/scratch/mini.sh, q.sh in the old p1-348 worktree pattern.
- done when: join hunks < 20.

### P1-250 collate.icu.utf8 leftovers: hash partitioning of arrays under nondeterministic collation (wrong result), constant group keys, partitionwise agg
- status: todo (array hash slice done)
- note (array hash slice): types::icu_builtin hash_array/_extended arm hashes text/varchar/bpchar elements with collation-aware hashtext/hashbpchar (routing goes through collated_builtin, so partition.rs unchanged). Stock test icu_arrayhash. Gaps: other element types under a nondeterministic collation error (ponytail; proper fix: hash_support takes a collation); our ICU sort-key bytes differ from ICU so raw hashtext values differ from stock (equality-consistent only). Left: constant group keys, partitionwise agg, etc. below.
- deps: P1-249
- owns: crates/query (partition routing / hash support, plan grouping), crates/types if the array hash lives there
- do: from P1-249's remaining 32 hunks. Correctness first: hash partitioning of arrays over a nondeterministic collation routes rows differently from stock (array hash must use the element collation's hash, hash_array → collation-aware hashtext). Then: GROUP BY keys fixed to a constant by WHERE are dropped (stock shows GroupAggregate with no key; executor must tell a zero-key grouped Agg from a plain Agg so empty input gives no row) (3); enable_partitionwise_aggregate is missing + extra Result over Append (~6); `test_memoize_bytehash`; view dependency wording; semijoin `Group Key: (x)::text` display; eager-agg cost choice (2).
- done when: the array hash-partition case matches stock; hunk count drops; stock 0 diffs.

### P1-189 P1-183 leftovers: PHV quals as index conds, hashable arrays/records, appendrel gaps
- status: todo (slice done in P1-189; left: ROW(const)::t_rec folding (clauses.c T_RowExpr); zero-column set ops (hash Disabled, no empty Sort Key); xid HashAggregate Disabled: true; Merge Append on expression keys / over DISTINCT subqueries; nested append flattening; UNION ALL in FROM as appendrel; min/max over appendrel; ordered Append multi-level partitions; merge joins over Merge Append; parent own vs inherited stats; int4range ANALYZE width 32 vs 14; ROW(..) NOT IN (subquery) "subquery has too few columns"; cross-type array/record hash join ops)
- deps: —
- owns: crates/query (plan: indxpath, prepunion/allpaths appendrels, minmax; exec hash for arrays/records)
- do: (audit 2026-12-13: boolean quals as index conds (indxpath.rs match_boolean_index_clause), Merge Append on expressions, UNION ALL pull-up (pullup.rs pull_up_simple_union_all) already done) left: PHV-qual index matching correctness check, ROW(const)::t_rec folding, hashable arrays/records for HashAgg/HashSetOp across types, ordered Append over multi-level partitions, merge joins over Merge Append, parent own vs inherited stats; see the status line.
- done when: the join PHV hunk gone; listed hunks in union/inherit/partition_*/equivclass gone run individually; stock test 0 diffs; regress count not lower.

### P1-156 trigger leftovers from P1-155
- status: todo
- deps: —
- owns: crates/query (triggers, ri cascades, ruleutils trigger deparse)
- do: FK cascade deletes fire BEFORE STATEMENT triggers stock doesn't (RI actions run as row-level internal queries; match ri_triggers.c / AfterTriggerSaveEvent statement-trigger rules); pg_get_triggerdef prints `(old.*) IS DISTINCT FROM (new.*)` where stock prints without the parens (ruleutils.c get_rule_expr whole-row Var in WHEN).
- done when: those hunks gone from triggers run individually; stock test 0 diffs; regress count not lower.

### P1-141 VACUUM/heap leftovers from P1-137
- status: todo (slice 1: freezing/horizons; p1-141b merged: on-access pruning was already in (P2-14 prune_opt, VM only in read-only statements, PRUNE_ON_ACCESS) and is now tested vs stock (vacuum_wal_records_match_stock replay, vacuum_files page bytes); index-build heap scan sets hint bits (FPI_FOR_HINT with checksums); fillfactor in COPY (incl. partitions), CTAS, matviews, ALTER TABLE rewrites, CLUSTER/VACUUM FULL (heapam::put_rewrite: no FSM, no prune hint); per-session storage::TargetBlocks with per-relation invalidation counter (BRIN still shared, ponytail). Left: btree items (-> P1-359), index tuple compression honouring COMPRESSION/default_toast_compression, GIN/GiST VACUUM record types, hint bits on ordinary reads, CIC heap scan hints/prune, rewrite keeps new xid instead of original versions)
- deps: P1-137
- owns: crates/storage (heapam, pruneheap/vacuumlazy, nbtree vacuum), crates/query (COPY/rewrite fillfactor wiring)
- do: heap_page_prune_opt + visibility map setting during ordinary reads (pruneheap.c; read-only pages after VACUUM differ from stock until then); hint bits set by index build like stock; relfrozenxid/relminmxid/datfrozenxid advancement, multixact xmax freezing, vacuum_freeze_min_age/table_age GUCs; fillfactor in COPY, CLUSTER/VACUUM FULL/ALTER TABLE rewrites, matviews, CTAS; per-session insert target block; btree: finish incomplete splits, isCatalogRel in recycle check, parent page item layout byte-identical; index tuple compression honouring column COMPRESSION/default_toast_compression; GIN/GiST VACUUM with stock's record types.
- done when: vacuum_files/vacuum_wal_records_match_stock extended (read-then-prune, VM after reads, freeze horizons) still match stock; regress count not lower.

### P1-123 planner — equivalence classes, outer-join reduction, parameterized index scans
- status: todo (slices 2-5 done; left: PHVs evaluated at joins / with lateral refs (memoize Cache Key (t1.two + 1) + Filter: param scan + PHV out of index-cond matching), PHV for whole-row refs, preserved-side WHERE (move qual up), join case1 join-removal Nested Loop + CASE Join Filter, cast outside PHV (('1'::bigint)), PHVs in scan output lists where stock omits them, groupingsets Sort-over-presorted + GROUPING/subplan cases, EXPLAIN VERBOSE output lists (repeated group cols, full scan tlists under hash joins), Memoize under anti joins, EC members spanning two rels (generate_join_implied_equalities), outer-join reordering + merge/hash cost choices, parameterized join rels, index quals from clauses to two outer rels, semi/anti joins with param inner; merge join choices need P2-9b mergejoinscansel)
- deps: P1-120
- owns: crates/query (plan)
- do: (audit 2026-12-13: EC generation (plan/equivclass.rs), reduce_outer_joins (plan/outerjoin.rs), parameterized inner index scans already done) left: the items listed in the status line (PHVs at joins, outer-join reordering, memoize under anti joins, parameterized join rels, ...).
- done when: the 3-way join / correlated-IN explain cases noted in P1-67 and P1-120 match stock in `sublink_join.sql`, plus join.sql examples for outer-join reduction and parameterized index scans.

### P1-132 P1-131 leftovers: exponential nested-subquery planning, per-sort catalog-wide comparison setup, whole-row refs in views
- status: todo
- deps: P1-131
- owns: crates/query (plan, rewrite/view expansion), crates/catalog (typecmp)
- do: (1) nested scalar subqueries plan in exponential time (24 levels 0.7 s, 50 levels minutes; stock instant) — find the re-planning/re-walking per level; (2) `typecmp` `record_dir`/`array_any_support` build comparisons for every catalog type each time a record/array sort starts — resolve lazily per column type and cache per snapshot; (3) whole-row references are expanded to `ROW(...)` at view creation, so a view on a view keeps the old column list after CREATE OR REPLACE VIEW adds columns (`alter_table` at_view_2: we show `"more":null`, stock `"more":4`) — keep whole-row Vars in stored view queries like stock; (4) parser nesting depth gives `stack depth limit exceeded` where stock says `memory exhausted at or near …` (bison stack) — match if cheap.
- done when: 100 nested scalar subqueries plan in < 100 ms; at_view_2 matches stock; record sort setup cost independent of catalog size.

### P1-125 regress-impact queue (2026-12-02, 46/243)
- status: note
- Groups of failing files by new error, for picking next tasks (root causes only; "does not exist"/"transaction is aborted" are cascades):
  hash index AM 15 files (several 1–3-line diffs: macaddr, macaddr8, uuid, cluster, oid8, xid) → P4-3; brin 8, spgist 9 (P4-4/P4-5 later);
  "query execution is not implemented yet" ~30 files → P1-124; "rewriting a table with indexes is not supported yet" 11; "partitioning with operator class X" 11;
  "btree operator class record_ops/range_ops/enum_ops" 12; "utility statements in SQL functions" 8; `pg_relation_size` not implemented 8;
  ALTER COLUMN SET DATA TYPE on relation X 8 + "used by a constraint" 6; "variable not found in subplan target list" 7 (planner bug);
  **"index out of bounds" panics 5 (correctness: do first next batch)**; composite/record gaps (~5 each).

### P1-374 executor results carry Datums; binary output via typsend; FunctionCall without SQL
- status: todo
- deps: none
- owns: crates/query (QueryResult, exec sinks), crates/server/src/tcop.rs
- do: (2026-12-10 audit) QueryResult.rows is Vec<Vec<Option<String>>> (query/lib.rs:889); binary-format results re-parse the text through input+send (tcop.rs:305-330, :560; its comment says client encoding is skipped for arrays/composites/tsvector/xml). Likely wrong: binary float8 with extra_float_digits < 1 loses digits. FunctionCall answered by running SELECT f(args) (tcop.rs:893). Make sinks carry Datums and call typout/typsend directly (printtup.c); FunctionCall via fastpath.c semantics.
- done when: binary results for every type = stock byte for byte (stock test over the extended protocol incl. float8 with extra_float_digits=0, arrays/composites in a non-UTF8 client encoding); FunctionCall matches stock.

### P1-379 DEVIATIONS.md and comment clean-up from the audit
- status: todo
- deps: none
- owns: DEVIATIONS.md, crates/server/src/tcop.rs, crates/guc/src/hooks.rs
- do: (2026-12-10 audit) 'A write ... can fail with 40001' is a limitation (stock succeeds), not a deliberate deviation: move to a backlog task. Re-check the CREATE DATABASE entry ('no WAL yet', 'no catalog index entries') and whether CREATE DATABASE is crash-safe now; fix or task it. Stale comments: tcop.rs:1851 (SET ROLE does update superuser now), guc/hooks.rs:4 header.
- done when: every DEVIATIONS entry is a deliberate choice that still holds; limitations have tasks.

## Phase 2 — Storage core (split further when reached)
Test for the phase: data folders swap both ways with stock.

- P2-1 Buffer manager: shared buffers with clock-sweep eviction, pins, content locks, background writer; replaces the P1-9 page cache in `storage::bufmgr` (one global lock today).
(19 done tasks archived in docs/backlog-done.md.)

### P2-4e btree leftovers
- status: todo
- deps: P2-4a
- owns: crates/storage (nbtree, heapam), crates/query (tablecmds), fuzz/
- do: (audit 2026-12-13: HOT (heap.rs HEAP_ONLY_TUPLE, heapam pruning), LP_DEAD marking + bottom-up deletion (nbtree/scan.rs kill_prior, delete.rs simpledel_pass), index value compression (nbtree/mod.rs TOAST_INDEX_HACK), ALTER TABLE rewrites rebuilding indexes, in-place pg_class updates (heapam inplace_update) already done) left: fuzz target `fuzz/fuzz_targets/storage_nbtree*.rs` + harden page parsing against corrupt pages (no fuzz/ dir is tracked at all; storage has unsafe in fsync.rs/predicate.rs, which check-unsafe-fuzz.sh requires a storage_* target for); the "cannot insert oversized tuple of size 2712 on internal page" case from vacuum (nbtsplitloc / _bt_check_third_page limits); index compression is always lz4 (ignores default_toast_compression); lock waits for unique conflicts / concurrent CREATE INDEX.
- done when: update-heavy oracle test keeps index files byte-identical to stock; fuzz target runs clean.
- P2-5 (slices 1+2 done: xid waits, row locks, multixacts. Next: P1-122 table locks; then EvalPlanQual, `heap_lock_updated_tuple`, rowmarks through views/subqueries/inheritance children, ON CONFLICT/exclusion waits, deadlock detection + pg_locks, missing FOR UPDATE error checks, multixact truncation/freezing/wraparound, `pg_get_multixact_stats`, per-session multixact member cache) Lock manager + row locks: heavyweight locks, waits on running xids, SELECT FOR UPDATE, deadlock detection; EvalPlanQual for READ COMMITTED updates. **Today FOR SHARE/FOR UPDATE take no row lock at all** (no LockRows node, no heap_lock_tuple, no XLOG_HEAP_LOCK, no waits). Includes multixacts from P2-2b: `compute_new_xmax_infomask`, `MultiXactIdCreate/Expand` writing pg_multixact pages + `XLOG_MULTIXACT_CREATE_ID` (reuse `storage::multixact` page code), checkpoint counters, `MultiXactIdGetUpdateXid` in visibility/UPDATE/DELETE. Also `pg_get_sequence_data` page_lsn is still 0.
### P2-81b DDL WAL like stock's (catalog multi-inserts, TOAST creation order, invalidation messages)
- status: todo
- deps: P2-81
- owns: crates/catalog, crates/storage (inval/xact WAL), crates/query (commit)
- do: from P2-81's pg_walinspect comparison of CREATE TABLE/ALTER/DROP: (1) CatalogTuplesMultiInsertWithInfo: pg_attribute (InsertPgAttributeTuples: user columns, then the 6 system columns), pg_depend (recordMultipleDependencies), pg_shdepend ... as Heap2 MULTI_INSERT (heapam::insert_multi logs stock's records since P2-81); (2) create_toast_table's order: stock INPLACE-updates relhasindex/stats on the toast table and index, then HOT-updates the table's reltoastrelid (ours writes final rows directly, so pg_class offsets differ); (3) Storage CREATE before the pg_class insert (RelationCreateStorage), DROP's deletion order; (4) invalidation messages in WAL: commit XACT_XINFO_HAS_INVALS, xl_heap_inplace msgs (catcache RELOID/RELNAMENSP + relcache, relcache init file flag; ours nmsgs=0), Standby INVALIDATIONS at an xid-less commit (VACUUM); (5) catalog hint bits: stock's syscache scans set them earlier, so its first catalog change after a checkpoint carries the image where ours logs an FPI_FOR_HINT first (safe, only different); (6) from P2-81c: DROP's Standby LOCK records for dependents (index, TOAST table and index) come in another order: findDependentObjects locks one level's dependents in pg_depend index-scan order (refobjsubid, then insertion) before recursing, ours in the drop plan's order.
- done when: wal_records_like_stock's workload (crates/server/tests/sql/wal_records.sql) adds CREATE TABLE with a TOAST table, CREATE INDEX, ALTER TABLE ADD COLUMN, DROP TABLE, drops its inval-msg/Standby INVALIDATIONS masks and still matches record for record.

## Phase 3 — SQL breadth (split when reached)
All types/functions/operators, full grammar, full planner with upstream's cost model, executor nodes, catalogs and system views, DDL. Most regression files pass.

## Phase 4 — Rest of the server (split when reached)
GIN, GiST, BRIN, hash, SP-GiST; replication; PL/pgSQL; contrib; isolation and TAP suites.

### P4-6 real parallel workers: Gather/Gather Merge start worker threads
- status: todo (slices 1-3 done. Slice 3: one shared Parallel Hash table (exec/phj.rs: shared batches/temp files via buffile SharedFile, batch growth with skew cut-off), parallel hash right/full/right-semi/right-anti (shared match flags), leader reads queues at barriers, Parallel TID Range Scan workers. Left: single lock over shared hash state (ponytail), planner picks Hash Semi/Anti + Gather where stock picks Parallel Hash Semi/Anti, no workers under SERIALIZABLE, worker pid in pg_locks, per-worker lines for incsort/hashagg/memoize, non-btree parallel index scans. Slice 2: Parallel Index/Index Only Scan (shared btree position, _bt_parallel_seize), Parallel Bitmap Heap Scan (shared bitmap, per-worker Heap Blocks), Parallel Append (choose_next_subplan_for_worker), Parallel Hash (shared build barrier, private tables: ponytail), workers in the leader's lock group (deadlock-parallel), deadlock detector moves a group's waiters together; select_parallel passes. Next slice: one shared Parallel Hash table, parallel hash right/full/semi/anti, TID range and non-btree parallel scans, no workers under SERIALIZABLE, pg_locks worker pid, per-worker lines for incsort/hashagg/memoize, leader doesn't read queues at the hash barrier. Slice 1: worker threads for Gather/Gather Merge over Parallel Seq Scan, shared block allocator, row queues, CONTEXT: parallel worker, Workers Launched real, per-worker EXPLAIN lines, worker pids for temp files)
- deps: none
- owns: crates/query/src/exec (Gather, parallel scans, parallel hash), session/worker plumbing
- done when: Gather launches max_parallel_workers_per_gather worker threads sharing the scan (parallel seq/index/bitmap scan state, Parallel Hash shared table, parallel append), "Workers Launched" real, `CONTEXT: parallel worker` on worker errors, per-worker EXPLAIN ANALYZE stats; select_parallel's 6 worker hunks. Threads, not processes (CLAUDE.md).

### P4-3b hash index leftovers
- status: todo
- deps: P4-3
- owns: crates/storage (hash, heap vacuum WAL), crates/catalog (tablecmds TRUNCATE sizing)
- do: mark dead index entries during scans (`_hash_kill_items`); finish interrupted splits (`_hash_finish_split`, needed after a crash mid-split); VACUUM removing entries beyond dead line pointers/aborted inserts; TRUNCATE sizes the new hash index from an estimate like stock (ponytail in tablecmds.rs); heap VACUUM truncation's FSM/VM page images (excluded in `hash_wal_records_match_stock`); **flaky**: `hash_index_files` raw-page-bytes assert (stock.rs ~2587) failed once under `--test-threads=2`, passed on 3 reruns — find the timing-dependent byte (LSN/hint bits/checkpoint) and make the comparison deterministic.
- done when: crash mid-split recovered by us and by stock; the flaky assert passes 20/20 under parallel runs.

## Phase 5 — Speed
### P5-20 catalog index scans for delete_where; cheaper relation file create/unlink in DDL
- status: todo, slice d done (p5-20d: tombstones like md.c mdunlink: main fork's first segment truncated at DROP and removed after the next checkpoint (cycle counter advanced before the redo point, removal after the checkpoint record, online and shutdown), other forks/segments at once, redo/temp/binary upgrade unlink at once; new relfilenodes skip files and tombstones; DROP DATABASE forgets its tombstones, DROP TABLESPACE checkpoints and retries, CREATE DATABASE copy skips tombstones, VACUUM treats them as dropped. Catalog updates by OID via the oid index (pg_class stats, in-place pg_class/pg_database, vac_update_datfrozenxid, shared snapshot reread); pg_attribute split into system/user rows; hashed pg_class/pg_type name lookups; bootstrap ignores catalog indexes until built (server/bootstrap.rs). macOS 100x loop 2.24-2.49x -> 1.38-1.78x (CPU 1.6 -> 0.8-1.0 s vs stock 0.54-0.68 per 500); catalog rows and data-dir files = stock after CHECKPOINT; stock test drop_table_crash_tombstones; check.sh --regress --isolation + crashtest 20/20 green. Left: file create open() ~26% (stock pays too), commit WAL write on APFS, catalog btree inserts ~10% (P5-59 area); no Linux number), slices a-c done (p5-20c: type_ios_of no longer rebuilds the whole type I/O map per pg_type change (built-in share cached with the pg_proc index), 6-7% gone; loop ~0.30 s vs stock ~0.13 s (load 11-15), catalog row counts unchanged. Profile now: open(O_CREAT) ~19% (stock pays too), unlink at commit ~18% (stock truncates + unlinks at next checkpoint: the one big remaining lever, needs a barrier for DROP DATABASE/tablespace), pg_attribute copy-on-write ~8% (String per row), btree inserts pg_class/system-col pg_attribute ~12% (stock CatalogTuplesMultiInsert), snapshot rebuilds ~2%. all_deps/delete_where full scans don't show in this loop) (p5-20b: Smgr::create keeps the fd it creates (reopen was 6%); find_dependent_objects follows depender/referenced indexes (tid-sorted); extension_of_object and per-DROP deletes (cast, enum, range, constraint, type, depend, shdepend, description, seclabel, init_privs) by index; drop_type_objects skips its 11-step chain (snapshot rebuild each) for common plans. Loop ~0.5 s -> 0.34 s vs stock 0.10-0.18 s (load 18-28; different script than slice a's figures). Left: catalog snapshot rebuilds + pg_attribute Arc clones in drop_table_with/CatalogSnapshot::new; btree inserts for system-column pg_attribute rows; create/unlink syscalls ~20% (stock pays too); all_deps full scans in tablecmds.rs/typealter.rs/query extension.rs; trigger/policy/statext/publication_rel/foreign_table/ALTER delete_where callers) (p5-20a: ddl.rs delete_where_via/select_via (BtScan + IndexFetch, predicate rechecked, full-scan fallback without a usable index); DROP's catalog deletes and pg_depend graph walk (pg_depend_reference_index) by index. 100x create/drop 1.05 s -> 0.87 s, stock ~0.25 s (load 17-20). Left: smgr create/unlink (~35%, after P5-17); other delete_where callers (ALTER TABLE, constraints, types) still full scans; find_dependent_tables scans all pg_depend; profile the rest of the loop)
- deps: P5-1
- owns: crates/catalog (delete_where lookups), crates/storage (smgr create/unlink)
- do: from P5-1's profile after the incremental snapshot (create/drop loop 2.9x of stock): ~20% full sequential scans of pg_depend (3x per DROP), pg_attribute, pg_class, pg_type, pg_description, pg_shdepend in delete_where (no catalog index scans yet); ~35% file create/unlink/open in smgr (check for avoidable reopen/fsync of the directory per file).
- done when: 100x create/drop table loop at 1.0x stock (owner target; 2026-12-15: ~0.30 s vs ~0.13 s).

### P5-32 parity sweep: re-baseline every benchmark against stock, one task per gap
- status: todo, slice b done (p5-32b 2026-12-17, Linux, load 17-24: TPC-H SF1 serial 2.37x -> 1.37x, default 2.65x -> 1.31x, all 22 md5 = stock; pgbench tpcb c=1/8/32 0.85/0.65/0.61 (CPU/xact 238/406/297 vs stock 144/234/184 us), select-only c=1 0.69, prepared 0.79, c=8 0.50, c=32 0.67; create/drop 2.93x, COPY lineitem 2.63x (new; macOS was 1.2x). linux-bench.sh: CPU/xact columns, `ddl` mode. Tasks: P5-57 COPY, P5-58 TPC-H per-query. Left: x86_64 via WSL2; a quiet-host run (P0-6)), slice a done (p5-32a: `FERRO_PROFILE=select-only:32 scripts/linux-check.sh profile` (perf, profiling cargo profile, frame pointers; VM has no HW counters, on-CPU only); `FERRO_BENCH=tpch scripts/linux-check.sh bench`; baseline/parity.md. Linux arm64 container, load 17-21: pgbench tpcb c=1 0.86, c=8 0.65, c=32 0.65; select-only c=1 0.54, prepared 0.70, c=8 0.52, c=32 0.54 (flat 125k tps c=8..32: CPU per statement). TPC-H SF1 22 queries identical results; serial total 2.37x (Q2 0.86x .. Q22 7.6x), default total 2.65x (Q22 13.2x, Q21 6.0, Q7 5.7, Q4 3.6, Q9 3.3, Q17 3.2). Tasks made: P5-33..P5-37. Left: create/drop + COPY on Linux; x86_64 via WSL2 when the owner's machine is free)
- deps: none (best on an idle machine, see P0-6)
- owns: baseline/, BACKLOG.md
- do: owner target is 1.0x stock, judged on Linux. In the Linux container (scripts/linux-check.sh, linux-bench.sh; extend linux-bench.sh for TPC-H and the DDL loop) re-run TPC-H all 22 queries at SF1 (serial and default), pgbench select-only and tpcb at c=1/8/32, the create/drop loop and COPY load, alternating with stock in the same container; write baseline/parity.md (Linux ratio per benchmark, macOS ratio alongside where known). Set up Linux profiling in the container (perf with the needed caps, or samply) and for each benchmark above 1.05x profile on Linux and add a P5 task with its top costs (or attach to an open one). Check Linux-specific gaps vs stock: stock's io_method (worker / io_uring if built with liburing) and read-ahead (posix_fadvise), huge pages, futex-based locks vs our mutexes, fdatasync/O_DSYNC WAL sync.
- done when: baseline/parity.md exists and every gap > 1.05x has an open task.

### P5-35 TPC-H Q22 executor/planner gaps (13.2x on Linux)
- status: done (p5-35: 13x/7.6x already gone (P5-32a/39/40); plan matched. Real gap: each parallel worker re-ran the InitPlan (Finalize Aggregate loops=3); Gather now evaluates the InitPlans its level reads once in the leader and passes values to workers (execParallel.c initParam); SubPlanState caches a found initplan value. macOS Q22 default 29.4/43.6 -> 33.3 ms (1.48x -> 1.17x), serial 1.28x unchanged; plans + EXPLAIN ANALYZE identical; Q2/Q4/Q16 unchanged; parallel_workers.sql extended. Left: btree probe per rescan 2x stock -> P5-54; heap deform/walk ~5 ms; InitPlans under node types the walker misses still run per worker; rescanned Gather re-runs all its InitPlans on any changed param)
- deps: P5-33
- owns: crates/query (plan: anti join placement under Gather; exec: InitPlan, ScalarArrayOp)
- do: from P5-32a's Q22 profile after the index-only fix: anti join runs in the leader above Gather Merge (stock: inside each worker under the partial agg); InitPlan value re-evaluated through SubPlanState::eval (28% inclusive; stock evaluates once per rescan); `= ANY` constant array decoded per row (stock: ScalarArrayOpExpr caches the deconstructed array / hashed SAOP for > 8 elements, EEOP_HASHED_SCALARARRAYOP); a builtin (#253, probably substring) 10% self; format! on a hot path 0.9%.
- done when: Q22 plan shape matches stock and its Linux ratio is recorded; results identical.

### P5-36 planner / analyze CPU per statement (38% of select-only on Linux)
- status: todo, slice 4 done (p5-36d: plan_timing now runs with the server allocator; boxed Query through prepare_full/rewriter (960 B copied ~10x, 3%); Query::for_each_expr(_mut) for walk_query + ~20 walkers (exprs() list 5%); eref.colnames Arc<Vec<String>> (~1.3%); const folding/inline_expr without arg copies, SQL-function check first; planning timer only when hooks need a query id (1.2%); FxHash pg_statistic map (catalog), FastMap tree_height (storage); foreign_final/aclchk/reads_result/whole_row_junk/collect_needed trims. macOS µs/instr per statement: SELECT 6.34 -> 6.04 / 250k -> 230k, UPDATEs 7.4 -> 6.9 / 141k -> 129k, INSERT 4.43 -> 3.93 / 110k -> 99k; check.sh --regress --isolation green. Profile now flat (<= 3% each): index path costing best_scan_and_partial ~19%, prepare_scans ~7% (six maps per level), ECs 3.4% (spread), UPDATE full tlist (needs stock rewriter + executor), lock_query twice, plan_one repeats inline_query, Query copy per level 1.7%, big struct moves ~1%, planner drop 1.5%; no Linux numbers), slice 3 done (p5-36c: Query::exprs/Expr::vars inline small lists (ExprList/VarList), indrestrictinfo shared unless partial index drops quals, create_plan stripped index quals lazy, check_index_only without BTreeSets, bail-outs (make_sort_input_target, degenerate_sets, self-join removal for one rel, collect_needed copy, row-mark FROM walk, prepare_scans grouping copy), check_stack_depth inline fast path (errors), keyword lookup by first-letter range; macOS select-only prepare 8.66 -> 7.71 us (instr 358k -> 316k), UPDATE 9.7 -> 8.7, INSERT 5.75 -> 5.53; stock ~3.5. Left: malloc/free 25-30% of macOS prepare (allocator decision); eref.colnames as Rc<[String]> (~300 uses, query copy per level 2.5% + add_relation copies + drop ~3% of analysis); UPDATE whole_row_junk full tlist 1.7% (rewriter+executor); collect_needed 2.3%, planner state drop 2.5%, EC BTreeSet per member 3.5%, prepare_scans ~6%; storage tree_height SipHash ~0.5%; no Linux numbers), slice 2 done (p5-36b: shared index clauses, direct pg_statistic reads, Arc btree descriptors (catalog btree_shared), shared FROM-list columns, pg_attribute in place for DML analysis/rewrite, sublink/sort-order/ec_order/lock_query fast paths, RLS GUCs cached; macOS in-process select-only prepare 9.6 -> 8.4 us (instr 401k -> 360k), tpcb UPDATE 10.9 -> 10.0, INSERT 6.6 -> 5.8; stock ~3.5. Left: malloc/free 30-35% of prepare on macOS (~10% on Linux): global allocator = new dependency, measure via LD_PRELOAD first; index path search ~21% (costing, selectivity, plan build); prepare_scans ~7%; parse analysis 11-16% (UPDATE builds a full-column tlist the planner strips); rewrite/inlining 4-6%, EC quals 3%, const folding 4%, collect_needed 2.4%, query copy per level 2%, stack-depth checks 1.5% (errors crate); parser keyword binary search 1.2% of tpcb samples (P5-41); no Linux numbers yet), slice 1 done (p5-36: plan::{HashMap,HashSet} = FxHash; Expr::children() without Vec (Kids iterator, helps all walkers); Level::rtes() lazy; skip empty security-qual/PHV walks; has_vars()/nrels(); cheapest_index single-candidate fast path; tid_paths only with TID quals; ignored test plan_timing (crates/query/tests/stock.rs, bench_a). In-process: query::run 15.2 -> 13.9 us, plan_with 7.3 -> 6.5 (stock plan ~3.5); Linux shares plan_with 24.7% -> 22.3%. tps ratios too noisy under load. Prepared path already reuses generic plan after 5. Left (spread): index paths ~18% of planning (IClause Vec clones, bt_correlation via generic array decode), prepare_scans ~14% (maps, vars() per use), relation_info ~5% (clones BtIndex from btree_cached for height, quals per index), EC base_quals ~4%, query clone per level ~3% (Prepared keeps it), by-name GUC lookups in crates/server simple_query/sync_role/report_active/stream_rows/sync_local_buffers ~1.4%, lock_query error positions, add_relation column names copied twice)
- deps: none
- owns: crates/query (parse analysis, rewrite, plan), crates/parser
- do: from P5-31 + P5-32a: parse+analyze+plan 38% of select-only c=32 on Linux; P5-31 measured plan ~10 us vs stock 3.5 per simple statement. Known: allocation and Expr clones, range-table names built for every plan without EXPLAIN, query copied per planning level, default-hashed maps, per-statement BTreeMap iteration 0.6%, GUC by-name lookup 3.8%. malloc/free ~10% overall. Profile with scripts/linux-check.sh profile (select-only:1 and :32).
- done when: select-only c=1 simple on Linux measurably closer to stock (ratio recorded), plans unchanged (stock binary + regress).

### P5-37 asynchronous reads (stock io_method=worker) and read-ahead beyond seq scans
- status: todo, slice a done (p5-37a: storage aio.rs worker pool + seq-scan read stream, io_method=worker|sync, io_max_workers; design note at top of aio.rs. No gain in the Linux container: every read is served from the page cache (macOS caches the VM disk image even after drop_caches), so measure on real disk latency (x86_64 Linux / WSL2). Left: bitmap heap scan / vacuum / ANALYZE read streams, posix_fadvise(WILLNEED) index prefetch, io_uring behind a cfg, AioIoCompletion wait event, io_worker_idle_timeout / io_min_workers ignored; a block failing its check counts twice in buffer-read stats)
- deps: none
- owns: crates/storage (bufmgr, smgr, read stream)
- do: from P5-32a: stock 19 uses io_method=worker (I/O worker processes) with read streams for seq scans, bitmap heap scans, vacuum, ANALYZE, index prefetch; ours accepts the GUC but reads synchronously, read-ahead only for seq scans (P5-17); no posix_fadvise anywhere. Buffer misses (pread) ~9% of select-only c=32 on Linux. Design: I/O worker threads (Linux first; io_uring later behind a cfg), read streams for bitmap heap scan / vacuum / analyze, posix_fadvise(WILLNEED) where stock uses PrefetchBuffer. Opus.
- done when: TPC-H serial/default Linux totals improve and pgbench tpcb unchanged or better; design note in storage.

### P5-49 Parallel Hash spill: SharedFile lock per record, file reopened per flush
- status: done (p5-49: buffile SharedStore (sharedtuplestore.c): one BufFile per participant per batch written without a lock (session buffering, fd limit, temp_file_limit apply), ~32kB chunks at record boundaries read under one lock per chunk, deleted when the last participant drops it; SharedFile kept for logical replication spool. phj.rs: shared lock only per 32kB chunk / batch preallocation, per-participant counters merged later, stock's grow phases (all participants repartition, last arriver reallocates/decides), late joiners help, records copied undecoded (size stored). Linux ours/stock serial (default): Q9 1.16 -> 1.11 (0.95 -> 0.77), Q21 1.69 -> 1.63 (1.66 -> 1.58), Q18 1.31 -> 1.28 (1.72 -> 1.45), Q13 1.71 -> 1.56 (1.93 -> 1.96); synthetic 16-batch PHJ 2 workers 3.1x -> 1.6x, 4 workers 3.5x -> 1.5x; Buckets/Batches/Memory match stock; md5 identical. Note: Q9 default was already 0.95x on Linux (the 3-4x was macOS). Left: Q9 plan has an extra 8-batch Parallel Hash over orders from the LIKE estimate (P5-53); a batch's hash table built by one participant while others wait (~0.8%); length(text) builtin slow (24% of the synthetic) -> P5-56)
- deps: none
- owns: crates/storage (buffile SharedFile), crates/query/src/exec/phj.rs (batch growth)
- do: from P5-48: TPC-H Q9 default 3-4x stock: `SharedFile::append` takes one lock per record across all participants and reopens the OS file on every 8kB flush; batch growth repartitioned by one participant while others wait. ~45% of the join in that lock or open(2). Stock: per-participant SharedTuplestore write files (sharedtuplestore.c sts_puttuple, one file per participant per batch), parallel repartitioning (ExecParallelHashRepartitionFirst/Rest by all participants).
- done when: Q9 default ratio before/after closer to its serial ratio; md5 identical; stock binary + isolation green.

### P5-51 our own global allocator in Rust (owner 2026-12-16, instead of mimalloc)
- status: done (p5-51: crates/alloc ~740 lines + os.rs (unsafe-ffi-only): 4 MiB size-aligned segments of 64 KiB slices, pages per size class (8 B-256 KiB, 4 per doubling, align <= 64 KiB), thread-local heaps (no atomics on own-page alloc/free), per-page atomic remote-free lists + per-segment counter, pthread-key destructor abandons segments for adoption, post-exit allocations on a locked shared heap, > 256 KiB own mappings (mremap on Linux), free slices purged past 2 MiB per heap, one spare segment. Server #[global_allocator] behind default-on feature `alloc`; alloc-bench builds ferrogres-sysalloc for glibc/mimalloc. Miri clean (permissive provenance, System-backed OS layer), stress (16 threads, cross-thread + post-exit frees, reclaim 8 vs 242 segments), fuzz alloc_ops ~580k runs (no cargo-fuzz installed), stock 570 + check.sh --regress --isolation green on the merge. Linux: allocator 1.7% vs glibc 3.1% of select-only CPU; plan_timing prepare 4-7% faster than glibc, 1-4% than mimalloc; macOS plan_timing 14-17% faster than system malloc; peak RSS below mimalloc everywhere (tpcb c=8 296-316 vs 360-406 MB; glibc ~240). pgbench/TPC-H end to end not separable under load (rerun on a quiet host: P0-6). Left: purge by count not time (idle session keeps <= 2 MiB free); macOS TLS-teardown order vs the destructor untested (could leak one heap))
- deps: P5-47
- owns: crates/alloc (new), fuzz/fuzz_targets/alloc_*.rs, crates/server/src/main.rs (#[global_allocator] line), scripts (bench hook)
- do: P5-47 measured mimalloc (LD_PRELOAD) at -16-20% select-only CPU/xact, tpcb/TPC-H flat, +25% RSS; glibc malloc ~10% of Linux tpcb CPU, 25-35% of macOS planning. Build a `GlobalAlloc` in Rust: per-thread heaps with size classes (small objects from thread-local free lists, no atomics on the fast path), pages/segments from the OS (mmap/VirtualAlloc-free: plain OS calls), cross-thread frees through an atomic remote-free list per page (parallel workers and shared caches free other threads' memory), large allocations straight to the OS, memory returned when pages empty (RSS). Server binary only, behind a default-on Cargo feature (`alloc`), so the embedded library/WASM keep their allocator. Fuzz target (random alloc/free/realloc sequences across threads vs a shadow model) + a multi-thread stress test.
- done when: Linux select-only c=1/c=8, tpcb c=1/c=8 CPU/xact and TPC-H serial total measured against glibc and mimalloc (scripts/alloc-bench.sh) with ours at least close to mimalloc; RSS not worse than mimalloc; check.sh --regress --isolation green with it on.

### P5-52 bgwriter: measure eviction-write share at tpcb c=8/32 on Linux first
- status: todo
- deps: none
- owns: crates/storage (bgwriter, if built)
- do: from P5-15: ours has no bgwriter; at macOS tpcb c=1 backends spend 0.7-3.2% writing dirty victims vs stock's 3.7-4.0% even with its bgwriter (which takes 14-70% of dirty writes), so at c=1 a bgwriter saves at most ~3%. Measure backend eviction-write time at tpcb c=8/32 on Linux (pg_stat_io writes per context + profile); build a bgwriter (bgwriter.c BgBufferSync, bgwriter_delay/lru_maxpages/lru_multiplier, pg_stat_bgwriter) only if over ~5%.
- done when: numbers in baseline/parity.md; bgwriter built and measured, or the task closed with the reason.

### P5-53 Q9 LIKE '%green%' row estimate 2.7x stock's
- status: todo
- deps: none
- owns: crates/query/src/plan/ (LIKE selectivity), crates/types (pattern selectivity)
- do: from P5-50: `p_name like '%green%'` estimated 16162 rows on Linux (12121 macOS) vs stock 6061 (8081): Q9's part Hash sized for 8 batches from the start and the default-mode plan differs; Buckets line `16384` vs stock `16384 (originally 8192)`. Compare with selfuncs.c patternsel/like_selectivity (fixed-prefix-less pattern: histogram scan via histogram_selectivity when the histogram has >= 100 entries, else the heuristic) and the ANALYZE sample of p_name.
- done when: Q9 estimates and EXPLAIN (COSTS OFF) match stock at SF1 on Linux and macOS.

### P5-54 btree rescans: reuse one BtScan instead of building one per rescan
- status: done (p5-54: BtScan::rescan reuses the scan (no BtIndex/Arc<Cluster> clones, no key Vecs per probe; killed items marked before restart); matches are (tid, place, len, offset) items copied into one reused page buffer (no 8 KB copy per page, no Arc per TID); forward scans stop on the high key; heap block pin kept across rescans/end (as heapam_index_fetch_reset); nested loops rescan the inner index scan under EXPLAIN ANALYZE too (VM page re-read per probe was the 3.7 vs 3.0 pins); BtScan::near off under EXPLAIN ANALYZE so Buffers match stock. Buffers: Q22 orders IOS 69696 -> 57001 (= stock), Q21 l3 -> 556027 (= stock), l2 -> 54705 (= stock). macOS ours/stock serial (default): Q22 1.43 -> 1.26 (1.20 -> 0.98), Q21 1.44 -> 1.36 (1.31 -> 1.18), Q2 1.30 -> 1.15 (1.04 -> 1.03), Q18 unchanged (one full scan); stock 570 + isolation 139/139. Left: compare builds a Datum per column + looks up the comparator per call (~22 ns vs stock 10, half of each probe) -> P5-55; correlated SubPlan rebuilds its nodes per run instead of rescanning (Q2 nation_pkey 6035 vs 4829 hits) -> P5-55; IndexKeys::key_sets Vecs + Arc comparator clone per key per probe ~8%)
- deps: none
- owns: crates/storage (nbtree scan), crates/query/src/exec/ (index scan rescan)
- do: from P5-35: Q22's inner index-only probes take 11.5 ms vs stock 5.5: every rescan builds a new BtScan (clones BtIndex with its Strings/Vecs and an Arc<Cluster>, copies matching items into a VecDeque); 3.7 buffer pins per probe vs stock 3.0 (EXPLAIN BUFFERS differs); under parallel the probes are half of each worker's time (pin contention). Stock: btrescan reuses the scan opaque, items in a fixed so->currPos array.
- done when: Q22 serial and Q21/Q18 ratios before/after closer to 1.0x; EXPLAIN (ANALYZE, BUFFERS) shared hit counts match stock on Q22; stock binary + isolation green.

### P5-55 btree probe compare + correlated SubPlan rescan
- status: done (p5-55: comparators resolved once per scan, int/date/timestamp keys compared from index tuple bytes with precomputed offsets, per-item key check reads fixed-width columns in place (~22 -> ~10 ns/compare, stock ~10); per-probe key setup re-evaluates args into the existing scan (no Vecs/Arc clones) without array/row keys; correlated SubPlans keep one shared plan tree in ExecCx and rescan it (SeqScan, BitmapHeapScan, Result, SubqueryScan, plain/sorted Agg, NestLoop; others rebuild as before; rebuild when an inner InitPlan cached a value). Q2 SubPlan buffers/loops = stock (nation_pkey 6035 -> 4829). macOS ours/stock serial (default): Q20 1.32 -> 1.07 (1.24 -> 0.99), Q21 1.24 -> 1.17 (1.08 -> 1.03), Q2 0.98 -> 0.96 (1.06 -> 0.96), Q22 1.03 -> 0.99 (0.87 -> 0.82), Q17 1.44 -> 1.48 (outside the SubPlan); check.sh --regress --isolation green. Left: index-only scans read the VM through the buffer pool per tuple (~8%, stock keeps it pinned) and an encoding check per output column; no rescan for Hash Join/Sort/Limit/CTE scan in SubPlans; Q17 Bitmap Index Scan has no Buffers line (pre-existing))
- deps: none
- owns: crates/storage (nbtree compare, IndexKeys), crates/query/src/exec/ (SubPlan rescan)
- do: from P5-54: (1) btree key comparison builds a Datum per column and looks up the comparison function per call: ~22 ns vs stock ~10, about half of each probe (probes ~1.4x stock); precompute per-key comparator + compare in place from the index tuple bytes (like _bt_compare with cached ScanKey sk_func, and the inlined comparators P5-43/P5-46 added). IndexKeys::key_sets builds Vecs per probe and clones an Arc comparator per key shared by all workers (~8%). (2) a correlated SubPlan rebuilds its plan nodes on every run instead of ExecReScan (Q2 nation_pkey probes re-read the heap page: 6035 vs stock 4829 hits).
- done when: Q22/Q21/Q2 serial ratios before/after closer to 1.0x; Q2 SubPlan buffer counts match stock; stock binary + isolation green.

### P5-56 length(text) and other hot text builtins 2-3x stock
- status: done (p5-56: mbstrlen_with_len called mb::encoding_mblen("UTF8") per character (name compare + copy); now lead-byte decode with 8-byte ASCII skip (truncation error/NUL stop kept); substring single pass; find/strpos skip to the needle's first byte; dotrim allocation-free; concat uses args in place, text/varchar bytes appended directly; LIKE % jumps to the next possible first byte (deterministic collation, non-continuation byte). macOS ours/stock 2M rows: length 2.98 -> 1.07, multibyte length 3.11 -> 1.02, substring 2.49 -> 1.13, upper 2.48 -> 1.12, || 3.50 -> 1.03, concat 3.71 -> 1.15, btrim 2.34 -> 0.73, Q13 NOT LIKE 1.34 -> 1.10; upstream strings/text/varchar/char SQL identical; check.sh --regress --isolation green. Left: plain count(x) scan 1.4x (scan cost); Q13 join/agg 1.6x (P5-58); concat fast path doesn't mimic textout on invalid UTF-8 (corrupt data only))
- deps: none
- owns: crates/types (text functions), crates/query/src/exec/funcs.rs (their wrappers)
- do: from P5-48/P5-49: `length(text)` is ~0.3 s vs stock ~0.1 on 2M md5 strings (24% of a synthetic join); check the call path (Datum clone/detoast per call, char counting via chars() instead of pg_mbstrlen fast path for ASCII/UTF-8, encoding lookup per call). Also profile substring/position/upper/lower/concat on TPC-H-style data and fix the same patterns.
- done when: length/substring/position/upper/lower within ~1.2x stock on a 2M-row microbenchmark (macOS or Linux), results identical.

### P5-57 COPY FROM 2.6x stock on Linux
- status: done (p5-57: heap side already stock-like (1000-row/64kB batches, bulk-insert state, one MULTI_INSERT per page, same WAL); cost was session CPU: per-row error-context line copy, per-field value/name/value copies, hashed input-function + type lookups per field, general date parser (12%), byte-wise line/CSV splitting, one 8 kB zero write per new page. Now: one reused field buffer, run-copy splitting, UTF-8 checked per row, error context built on failure only, typeio::plain_input per column (domains/reg*/bytea/char keep the old path), fast YYYY-MM-DD date input (unit test vs slow path), text/short numeric without extra alloc; heap extends once per batch, posix_fallocate past 8 blocks (fsync.rs); btree rightmost-leaf insert fast path per session (_bt_search_insert, BTREE_FASTPATH_MIN_LEVEL). Linux ours/stock: plain 2.55 -> 1.23-1.28, btree l_orderkey 4.19 -> 2.26, FREEZE 2.56 -> 1.06-1.20; WAL MB identical (639 / 1023); COPY regress files identical; check.sh --regress --isolation green. Left: btree insert ~60% with an index (leaf page copied out of the pool 13%, WAL record build 11%, lock/unlock 7.5% each) -> P5-59; plain flat profile: field/line split 13.5%, tuple form 4%, buffer-map lookup per tuple in heap insert 5.7%, numeric parse allocs)
- deps: none
- owns: crates/query (COPY FROM path), crates/storage (heap multi-insert, bulk-write strategy, multi-insert WAL), crates/types (input functions if hot)
- do: from P5-32b: COPY SF1 lineitem (6M rows, CSV, no indexes) stock 5.46 s, ours 14.37 s (`scripts/linux-bench.sh ddl`). Profile; likely per-row allocation/Datum building, generic input-function path, CSV parse, per-row heap insert + WAL (stock: CopyMultiInsertBuffer + heap_multi_insert + XLOG_HEAP2_MULTI_INSERT, BAS_BULKWRITE ring), FSM/extension per row.
- done when: COPY lineitem (with and without an index) ratio before/after recorded and closer to 1.0x; WAL record types like stock's; stock binary green.

### P5-58 TPC-H per-query gaps after the 2026-12-17 baseline (Q17, Q6, Q13, Q8, Q10)
- status: done (p5-58: re-measured start serial Q6 1.29-1.43, Q17 1.67, Q13 1.87, Q21 1.52, Q10 1.68, Q8 1.16. Landed: hash join recycles rows (outer rows back to the outer scan, joined rows reused, last match takes the outer row, put back on failed quals for LEFT/ANTI), column keys hashed without clone; int4 keys hashed/compared inline (hash join + hashed grouping; test int4_keys_inline); deform need flags stop at the last wanted column; simplehash division only when needed. Linux best of 5 ours/stock serial: Q17 1.82 -> 1.67, Q13 1.87 -> 1.65, Q21 1.51 -> 1.31 (mostly stock noise), Q6 1.42 -> 1.41, Q10 1.77 -> 1.53 (stock noise), Q8 ~1.0; default Q17 1.87 -> 1.61, Q13 2.16 -> 1.88. md5 = stock; check.sh --regress --isolation green. Seen once under load: ferro_standby_pin_conflicts counter 2 vs 1 (passes alone and in the batch run). Left -> P5-61 (seq scan per-row cost on Linux), P5-62 (filter-only columns dropped at the scan, lazy deform for probes))
- deps: none
- owns: crates/query/src/exec/, crates/storage (scan paths)
- do: from P5-32b (Linux): serial Q17 1.91, Q6 1.88, Q13 1.68, Q21 1.53, Q10 1.52; default Q13 1.98, Q17 1.90, Q8 1.57, Q10 1.49. Q6 is a pure scan + filter on lineitem (per-tuple scan/expression cost; P5-46 measured Q6 0.82x on macOS, so check Linux-specific costs: seq scan page copy `copy_pinned` ~4%, read path, atomics without LSE). Q17: lineitem seq scan + hash join outside its SubPlan. Q13: left join + count with NOT LIKE. Profile each on Linux (`FERRO_PROFILE=tpch:Q6:serial scripts/linux-check.sh profile`) and fix the top items; split into one task per query if they differ.
- done when: those queries' Linux ratios before/after closer to 1.0x; md5 identical; stock binary green.

### P5-59 btree insert works on the held buffer in place (COPY with index 2.3x)
- status: done (p5-59: design note in bufmgr.rs: a held page is the frame's own page moved out, so in place = change it directly; Pool::held_mut for callers logging their own record (no saved copy; a whole-page image is logged at release if no record covered the change); btree no-split insert on the held leaf with a tuple-only record (splits/dedup/cleanup still copy), metapage read in place or skipped on the fast path, unique check reuses the descent copy; heap put in place and multi-insert fills each page under one lock; Buffers::log drops the saved copy (no 8 kB compare at unlock); one-lookup hold; WAL data copied once; dedup without per-item allocs. Linux ours/stock: COPY with btree 2.16 -> 1.46, plain 1.19 -> 1.13; tpcb CPU/xact c=1 230 -> 213 us (1.53x both, noise), c=8 340 -> 325. WAL: record list identical to main; Heap/Heap2/Btree records match stock in count/size/FPI size. check.sh --regress --isolation green, crashtest 30/30. Left: splits/upper inserts/getstackbuf and descent copy pages (random-key inserts); heap update/delete/lock still copy-based (Pool::page) -> tpcb; btree insert ~42% of indexed COPY: WAL 7%, dedup 5%, leaf binary search 4-5%, index tuple build 5%, session evictions 4%)
- deps: none
- owns: crates/storage (nbtree insert, bufmgr page access, WAL record build)
- do: from P5-57: COPY into a table with a btree is 2.26x stock; the btree insert is ~60% of the run: each insert copies the leaf page out of the buffer pool (13%), builds its WAL record (11%), lock/unlock through the pool (7.5% each). Stock modifies the page in the shared buffer under the exclusive content lock (_bt_insertonpg, PageAddItem in place, XLogRegisterBufData of just the tuple). Design note first (how page access in place interacts with our bufmgr frames and checksums/FPI), then implement. Also heap insert's buffer-map lookup per tuple (5.7%): keep the target buffer pinned across the batch like stock's BulkInsertState.
- done when: COPY lineitem with an index and pgbench tpcb CPU/xact before/after on Linux, closer to 1.0x; WAL identical to stock; stock binary + isolation + crash tests green.

### P5-60 heap update/delete/lock change the held page in place (tpcb CPU 1.5x)
- status: done (p5-60: update (HOT + old/new pair, block-order locking unchanged via put_anywhere), delete, lock (log_lock), speculative insert/confirm/abort, inplace update and prune page changes via held_mut; read-only checks under the lock (all-visible/VM tests, only_tuple (an 8 kB copy per insert since P5-59), log_update/log_prune LSN checks, prune plan) via lock_page; prune offset lists sized once. WAL: mixed workload main vs branch identical (2792 records); heap/prune records = stock in type/count/size (two pre-existing diffs: PREFIX_FROM_OLD flag on an FPI'd HOT_UPDATE, one btree bottom-up deletion choosing a different item set). tpcb macOS scale 100: c=1 CPU/xact median 363 -> 348 us (stock 243), min 329 -> 224 (single run); c=8 within noise (30-50% swings at load 7-25); profile: session 69% in pread on a cold clone, heap update 3% CPU, prune 4%, btree insert 2%, rest front end. check.sh --regress --isolation green, crashtest 20/20. Left: Linux CPU/xact measurement; prune re-check still takes one 8 kB copy (Pool::get, ~0.1%))
- deps: P5-59
- owns: crates/storage (heapam update/delete/lock, HOT, prune on the write path)
- do: from P5-59: inserts now change the held page in place (Pool::held_mut), but heap update, delete, lock tuple and the opportunistic prune still use Pool::page (copy out, compare/log, copy back). tpcb is three UPDATEs + an INSERT + a SELECT per transaction; ours uses 1.5x stock's CPU per transaction. Move update/delete/lock (incl. HOT updates and the old/new page pair of a non-HOT update) and prune to held_mut with records like stock's (XLOG_HEAP_UPDATE / HOT_UPDATE / DELETE / LOCK, PRUNE_ON_ACCESS), then profile tpcb again.
- done when: tpcb c=1 and c=8 CPU/xact before/after recorded (macOS, and Linux when the container is free) and closer to stock; WAL record list unchanged (pg_waldump diff vs main and stock); check.sh --regress --isolation + crashtest green.

### P5-61 seq scan per-row cost on Linux (Q6 1.4x, Q10, Q17's scan)
- status: todo
- deps: none
- owns: crates/storage heap scan page access, crates/query/src/exec seq scan
- do: from P5-58: with every page in shared_buffers Q6 is still 1.25-1.28x on Linux (1.03x macOS); per row our deform and scan bookkeeping take 2-3x stock's, no single hot spot. (1) The scan copies each page out of the buffer (memcpy ~3%); stock reads tuples in place under a pin (heapgettup_pagemode + page-at-a-time visibility). Needs the bufmgr guarantee that a pinned page is not rewritten under a reader (see the bufmgr.rs design note from P5-59: held pages are moved out of the frame). (2) Fuse advance/current/seq_next per-row checks into one loop per page. (3) Compare aarch64 codegen (LSE atomics, bounds checks in deform) on Linux.
- done when: Q6/Q10 serial and default before/after on Linux, Q6 <= 1.15x; md5 = stock; stock binary + isolation green.

### P5-62 columns read only by a scan filter don't travel up; lazy deform for join probes (Q13 1.65x, Q17)
- status: doing (p5-62 agent)
- deps: none
- owns: crates/query planner scan_cols / tlist, crates/query/src/exec hash join probe
- do: from P5-58: Q13 carries o_comment (a heap allocation per row) through the join although only the scan's NOT LIKE reads it: scan_cols appends filter columns to the scan's output, so the executor can't drop them; stock's scan tlist holds only columns needed above (use_physical_tlist aside). Q17 deforms l_quantity/l_extendedprice for all 6M rows while stock deforms only l_partkey until a probe matches (slot_getattr lazily). Also Q13's hash agg: whole first row plus Vec<Group> per group, three pointer hops vs stock's two.
- done when: Q13/Q17 serial and default before/after on Linux; EXPLAIN VERBOSE output still = stock; md5 = stock; stock binary + regress green.

## Phase 6 — Threads, embedded library, WASM
## Phase 7 — Rust client, psql, pg_dump

- P7-x Branding: list every user-visible "PostgreSQL" string (messages, `version()`, banners); change only what clients don't parse (keep `server_version`/ParameterStatus as stock for driver compatibility), each with a `DEVIATIONS.md` entry + `tests/overrides/` file. Do it once the suite mostly passes.

## Phase 8 — Extensions (split when reached)
Rust extension API; compatibility layer for simple function-only C extensions (fmgr V1); then popular third-party extensions, each in its own GitHub repo (`ferrogres-ext-<name>`) on the extension API, pulled in behind default-on Cargo features, same SQL surface as the original (pgvector first, then PostGIS — the owner uses both daily — then TimescaleDB, Citus, others by demand; citext and pg_trgm are contrib → P1-85/P1-86). Permissive originals ported directly; copyleft/source-available ones via the two-context clean-room in plan.md. If an original team ships a Rust-API version, switch to theirs. `CREATE EXTENSION` for SQL extensions belongs in Phase 3, contrib in Phase 4.

(27 done tasks archived in docs/backlog-done.md.)

### P8-10 index-AM API leftovers from P8-4d
- status: todo
- deps: P8-4
- owns: crates/ext (indexam), crates/query/src/extam.rs, planner use of AM flags
- do: extension AMs only get bitmap scans: add amgettuple (plain index scans), ordered scans (amcanorderbyop, needed for pgvector's ORDER BY <->), index-only scans, array/NULL keys, parallel build/scan; planner should read the AM's flags instead of bloom-shaped special cases; generic_cost_estimate(0) (tuple count from selectivity); bloom free-page search should skip locked pages (ConditionalLockBuffer, ponytail); bloom validate via catalog lookups, not SQL; GIN TRUNCATE of a table created in the same xact still writes a btree metapage.
- done when: a test AM in ext's tests exercises gettuple + ordered scan through the planner; bloom unchanged.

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

### P8-18 ext API: background workers, custom scan, table AM, ProcessUtility + shared-memory hooks
- status: todo
- deps: none
- owns: crates/ext, crates/query, crates/server
- do: (audit 2026-12-13: ProcessUtility_hook and shmem_startup hook exist in ext/hooks.rs) left: background workers (threads), custom scan providers, table AMs (CREATE TABLE USING ignored); port autoprewarm (contrib/pg_prewarm.rs: "no autoprewarm worker") on bgworkers as the proof.
- done when: autoprewarm works on bgworkers; a test extension with a custom scan, a table AM and a ProcessUtility hook passes its tests.

## Phase 9 — Production readiness (owner 2026-12-09: after the planned work)

Not scheduled ahead of phases 1–8 unless the owner says so. Check what already exists before starting each one (some GUCs/views are already there without the behaviour).

(74 done tasks archived in docs/backlog-done.md.)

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

### P9-55 flaky stock test logical_replication_conflict_disable_skip under load
- status: todo
- deps: none
- owns: crates/server/tests/stock.rs (that test), maybe logical apply worker
- do: failed once in a full stock run 2026-12-16 (poll_until 60 s deadline at stock.rs ~17137) while check.sh and an agent ran; passes 3/3 alone. Find what it waits on (apply worker restart after disable/skip?) and whether ours is slow there vs stock or the deadline is just short under load.
- done when: cause known; 10 runs under a parallel full stock run pass.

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

### P9-34 logical replication leftovers from P9-6c
- status: todo (p9-34c: parallel apply (worker thread per streamed xact, savepoints, spool fallback, APPLY_STREAM/APPLY_XACT locks in the deadlock detector, pg_stat_subscription leader_pid); TAP 015 10/10, 016 3/3, 018 9/9, 023 34/34. Left from 34c: no worker pool, stream abort doesn't record origin abort LSN/time, pg_locks shows apply locks as advisory not applytransaction, leader deadlock error lacks DETAIL, parallel workers don't reread subscription/config. p9-34a: streaming of in-progress xacts; p9-34b: two-phase decoding (prepare/finish prepared, two_phase_at, filter_prepare), test_decoding 21/21, pgoutput two-phase messages + apply (pg_gid_<subid>_<xid>, subtwophasestate), origin advance on PREPARE/COMMIT PREPARED incl. recovery; TAP 021 34/34, 022 41/41, 023 first 14 then needs parallel apply. Left: parallel apply (023 parallel half), a failed COMMIT in the apply worker still advances the origin, 029_on_error, origin filtering of streamed changes, speculative-insert confirm release, plus the list below)
- deps: none
- owns: crates/server/src/logrep.rs, crates/storage/src/logical.rs, crates/ext decoding/pgoutput, crates/contrib test_decoding
- do: streaming of in-progress xacts (stream, twophase_stream, decoding_in_xact), two-phase decoding + apply, parallel apply, binary apply, conflict types beyond update/delete_missing (insert_exists, update_origin_differs, ...), disable_on_error, pg_stat_subscription_stats counters, ALTER SUBSCRIPTION REFRESH SEQUENCES, apply error CONTEXT lines, separate tablesync workers, apply via local replica identity index instead of SQL text, failover slots + slotsync worker, decoding on a standby (recovery/035), pg_stat_io WAL reads by walsender (subscription/001), the rest of subscription/* TAP (~28 files).
- done when: subscription/* TAP mostly passes; test_decoding 21/21.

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

## Done log
Newest first; the last 20 here, the full log in docs/backlog-done.md.

- 2026-12-17 P5-60: heap update/delete/lock/prune change held pages in place, WAL = main; check.sh --regress --isolation green (stock 571, regress 243/243, isolation 139/139, contrib 197/197), crashtest 20/20.
- 2026-12-17 P5-58: hash join row recycling, inline int4 keys; Linux serial Q17 1.82x -> 1.67x, Q13 1.87x -> 1.65x stock; check.sh --regress --isolation green (stock 571, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-20d: deferred unlink (tombstones), catalog OID-index updates, pg_attribute system/user split; macOS create/drop ~2.3x -> 1.4-1.8x stock; check.sh --regress --isolation green (stock 571, regress 243/243, isolation 139/139, contrib 197/197), crashtest 20/20.
- 2026-12-17 P5-59: btree/heap inserts change held pages in place (Linux COPY with index 2.16x -> 1.46x); check.sh --regress --isolation green (stock 570, regress 243/243, isolation 139/139, contrib 197/197), crashtest 30/30.
- 2026-12-17 P5-36d: planner CPU slice 4, ~8-10% fewer instructions per statement (boxed Query, expr visitor, shared colnames); check.sh --regress --isolation green (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-57: COPY FROM Linux 2.55x -> ~1.25x stock (index 4.19x -> 2.26x), WAL = stock, btree insert fast path; check.sh --regress --isolation green (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-56: text builtins within ~1.15x stock (length 2.98x -> 1.07x macOS); check.sh --regress --isolation green (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-32b: Linux re-baseline: TPC-H serial 1.37x, default 1.31x (were 2.37/2.65), select-only c=1 0.69, tpcb 0.61-0.85, COPY 2.63x, create/drop 2.93x.
- 2026-12-17 P5-55: btree compare ~stock speed, correlated SubPlans rescan (Q2 buffers = stock, Q20 1.32 -> 1.07 macOS); check.sh --regress --isolation green (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-49: Parallel Hash per-participant batch files + parallel repartition (spilling PHJ 3.3x -> 1.5x stock; Linux Q9 default 0.77x); check.sh --regress --isolation green on the merge (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-54: btree scans reused across rescans, buffer counts = stock on Q22/Q21, macOS Q22 default 0.98x, serial 1.26x; stock 570, isolation 139/139.
- 2026-12-17 P5-51: own Rust global allocator on by default (macOS planning 14-17% faster, Linux allocator CPU halved, RSS below mimalloc); check.sh --regress --isolation green with it (stock 570, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-17 P5-35: Gather evaluates InitPlans once in the leader (Q22 default 1.48x -> 1.17x macOS); check.sh --regress --isolation green on the merge (stock 570, regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66).
- 2026-12-16 P5-15: wal_fpi counted, EXPLAIN (ANALYZE, WAL) lines like stock; tpcb c=1 reads no longer slow; stock 570/570 on the merge.
- 2026-12-16 P5-50: Hash keeps only needed columns (Memory/Batches match stock on Q2/Q21), attr_needed outer-join fix, no speed change; check.sh --regress --isolation green on the merge (stock 569, regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66).
- 2026-12-16 P9-56: two stock flakes fixed at the cause (AIO completion pin order skipped prunes; statement timeout raised late between statements); stock 568/568, isolation 139/139.
- 2026-12-16 P5-46: inline qual comparisons + compact deform walk, macOS serial Q6 0.82x, Q12 0.93x, Q21 1.27x, Q1 1.01x stock; stock 567 + buffer_eviction flake (P9-56).
- 2026-12-16 P5-44: Q18 parallel slowdown was a shared static Arc refcount in btree TID scans (not bufmgr), Linux Q18 default 2.34 -> 1.63 s; batch check on the merge: regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66, qfuzz clean, stock 567 + timeouts_extended_functions_locks flake (P9-56).
- 2026-12-16 P5-48: hash join bucket array over packed records, macOS Q13 serial 2.39x -> 1.70x, others small; stock 568 (buffer_eviction flaked under load: autovacuum now off on its table).
- 2026-12-16 P5-43: index fetch in place + btree leaf-hint rescans + path cache, Linux serial Q18 2.12->1.76, Q21 2.51->2.18, Q3 2.00->1.74; stock 568, isolation 139/139.
- 2026-12-16 P5-47: allocator measurement: mimalloc -16-20% select-only CPU, tpcb/TPC-H flat, +25% RSS; owner question Q12.
- 2026-12-16 P5-45: hash join spill format + per-batch arena + 64kB BufFile I/O (macOS Q2 1.81x -> ~1.25x), EXPLAIN SubPlan loops fix; check.sh --regress --isolation green on the merge (stock 568, regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66).
- 2026-12-16 P5-42: staged deform one-pass reads, Linux serial Q12 2.27->2.09, Q21 2.89->2.52 (ours -15%), Q3 unchanged; stock 567/567 on the merge.
- 2026-12-16 P5-36c: planner/analyze CPU slice 3, ~12% fewer instructions per statement (select-only prepare 8.66 -> 7.71 us macOS); stock 567/567 on the merge with P5-40.
- 2026-12-16 P5-40: TPC-H executor, Linux serial ratios Q12 3.40->2.32, Q21 4.08->2.78, Q3 2.90->1.94, Q18 2.21->1.83, Q2 2.19->1.91; stock 567/567 on the branch.
- 2026-12-16 P5-41: server CPU per write xact ~5% less at tpcb c=1, 5-9% at c=8 (still ~1.5x stock; remaining split in baseline/parity.md); check.sh --regress --isolation green (stock 567, regress 243/243, isolation 139/139, contrib 197/197).
- 2026-12-16 P5-36b: planner/analyze CPU slice 2, ~8-12% less per statement (select-only prepare 9.6 -> 8.4 us macOS); check.sh --regress green (stock 567, regress 243/243, contrib 197/197).
- 2026-12-16 P5-39: all 22 TPC-H plans match stock (Q9, Q10, Q13, Q16 fixed); check.sh --regress green (stock 567, regress 243/243).
- 2026-12-16 P5-38: tpcb waits = fsync + fewer commits per flush from 1.8x CPU/xact (-> P5-41); group-commit and XactLockTableWait wait fixes; offcpu/waits profile modes; stock 563, isolation 139/139.
- 2026-12-16 P5-12b: TPC-H plan shapes, 18/22 match stock (Q7 1.46->0.50 s, Q21 1.09->0.65 s macOS); stock 562 + 1 flaky (P9-55, passes alone), regress 243/243.
- 2026-12-16 P5-37a: io_method=worker async seq-scan reads via I/O worker threads (storage aio.rs); flat in the container (cached reads), needs real disk; stock 557, isolation 139/139.
- 2026-12-15 batch check green on 43b00715: regress 243/243, isolation 139/139, contrib 197/197, modules 8/8, ecpg 66/66.
- 2026-12-15 P5-23: disabled nodes counted through Gather and upper paths; crashtest plan check fixed.
