# Ferrogres plan

## Goal

Write PostgreSQL again from a blank page, in idiomatic Rust.

Done means:
- **100% compatible with Postgres 19.** Passes all of upstream's tests (`check-world`): 245 regression files, 141 isolation specs, 301 TAP test files.
- **Same on-disk format as Postgres 19.** A stock `postgres` 19 server can open our data folder, and we can open its folder.
- **Same speed or faster** on pgbench, TPC-H, and the time it takes to run the test suite.
- **Things C Postgres can't do:** many connections as threads in one process, an embedded library like SQLite, and WASM.
- **Scale connections without a pooler.** The headline reason to switch: apps connect directly, no PgBouncer/RDS Proxy. Targets (measured in Phase 5, designed for now): 10,000 open connections on one server, idle ones costing ~100 KB or less each; with 1,000 active clients, throughput at least stock + PgBouncer (transaction pooling) on pgbench; connect latency well under stock's fork-per-connection. Design rules: a session is a small state struct, not a thread — idle sessions are parked sockets and worker threads pick up sessions with work (built-in transaction pooling, still blocking I/O, no async runtime); deep recursion runs on a big-stack worker only when needed (today every connection thread reserves 64 MB); catalog/relation/plan caches are shared behind `Arc`, not per session; snapshots and lock checks stay cheap with 10k sessions. Scheduling is Erlang-VM-like (M:N): about one worker thread per CPU runs many light sessions; the executor's existing interrupt checks (between rows) are yield points with a reduction budget so long queries can't starve short ones; a worker about to block on disk I/O hands its CPU slot to a spare thread (Go-runtime style) and lock waits park the session, not a thread. A single-threaded WASM build is the same scheduler with one worker.

## Decisions

- **Blank page, not a line-by-line port.** We write the code the Rust way. Upstream C is only a reference to read, plus a running server to compare against.
- **Post-quantum only for TLS and passwords (owner 2026-12-10).** We ship only the post-quantum-safe methods Postgres 19 can use, not its classical defaults. Postgres 19 itself names no post-quantum method: it hands `ssl_groups` to OpenSSL (default `X25519:prime256v1`, classical), so ML-KEM works there only with OpenSSL 3.5+ and a changed `ssl_groups`. Ours: TLS 1.3 only; key exchange only hybrid ML-KEM groups (`X25519MLKEM768`, plus `SecP256r1MLKEM768` / `SecP384r1MLKEM1024` where the crypto provider has them), the default `ssl_groups` is those groups, and classical-only groups and TLS 1.2 are refused. Passwords: SCRAM-SHA-256 only (hash/HMAC based; quantum attacks only weaken it Grover-style); md5 (deprecated in Postgres 19) is not supported for storage or auth. Clients whose TLS library has no ML-KEM (e.g. libpq on OpenSSL before 3.5) cannot connect over TLS. Classical methods are refused by default, not removed: a server flag `ferrogres.allow_classical_crypto` (postmaster GUC, default off, settable with `-c`) turns them back on, and the test harnesses set it so stock's expected output still applies. With the flag on (given on the command line), the TLS boot defaults are stock's (`ssl_min_protocol_version = TLSv1.2`, `ssl_groups = X25519:prime256v1`), so SHOW shows what is offered; explicit settings win either way (lead 2026-12-11, owner may revisit). Startup check (owner 2026-12-10): when the server reads its files (postgresql.conf and includes, pg_hba.conf, and the catalogs after recovery, e.g. md5 hashes in pg_authid carried over from stock), any configured classical crypto (md5 in password_encryption, pg_hba or stored hashes; with ssl=on a classical ssl_groups entry or ssl_min_protocol_version below TLSv1.3) stops startup with a loud FATAL listing every item with its file and line, and a HINT naming the flag; with the flag it starts and logs the same list as a WARNING. Plain unencrypted connections do not count (local sockets and non-TLS host lines are common for local use), only classical crypto that is actually configured. Each difference goes in DEVIATIONS.md. Open details: Q11.
- **XML in Rust (decided 2026-12-09).** The xml type, XPath 1.0, XMLTABLE, the xmlmap functions and an XSLT subset (for contrib xml2) are our own code in a `xml` crate, matching the stock build with libxml (`xml.out`), not linked libxml2/libxslt. libxml's error texts are matched where feasible; the rest go in DEVIATIONS.md.
- **Target Postgres 19, the latest stable release.** `upstream/` is pinned to the `REL_19_0` tag, and we move to each 19.x minor release as it ships (bug fixes only, same on-disk format). Postgres 20 support comes later, once 19 is done.
- **Only Postgres 19.** We don't read older data folders, and there's no pg_upgrade from older versions. To move from an older version, upgrade with stock Postgres first, then open the folder with ours.
- **Keep the wire protocol, drop the libpq C API.** Every driver (JDBC, psycopg, node-postgres, sqlx) talks the wire protocol, and so do upstream's tests, so the protocol stays, both versions 3.0 and 3.2. The libpq C library and its API go away. We'll write our own Rust client.
- **`unsafe` is allowed anywhere.** Any module with `unsafe` must have its own fuzz target, and CI checks for it.
- **Byte-identical plans are a tool, not a goal (decided 2026-12-04).** Until speed work starts, matching upstream's plans and costs stays the default: it's our best check that the planner and cost model are right. Once performance testing starts (Phase 5), the planner may choose different plans, costs or plan nodes whenever that's measurably faster. Each such change goes in `DEVIATIONS.md` with a benchmark reason and patched expected files under `tests/overrides/`, so the regression files still run. Results, SQLSTATEs, the wire protocol and the `EXPLAIN (FORMAT JSON)` structure don't change. Meanwhile, EXPLAIN-only hunks rank below correctness, concurrency and durability work.
- **Repo is public.** https://github.com/jtwebman/ferrogres
- **Extras Postgres doesn't have** ship as a built-in extension (`CREATE EXTENSION ferrogres_extras`, own schema), never in `pg_catalog`: the default catalog stays identical to stock (catalog-inspecting tests like opr_sanity), and a future upstream function of the same name can't clash. Check upstream first — e.g. `uuidv7()` already exists in Postgres 18+.
- **Compatibility levels for extras and extensions.** Users must know when something ties their data folder to Ferrogres:
  1. *Fully compatible* (pure SQL extensions; our built-ins of things stock ships, e.g. citext/pg_trgm): no warning.
  2. *Stock opens the folder but needs the same extension installed* (pgvector, PostGIS — our versions must keep the original's on-disk formats; `ferrogres_extras` functions, which stock can't call): a NOTICE at `CREATE EXTENSION` saying what stock would need.
  3. *Stock can't read the data* (new storage formats: columnar, no-vacuum, encrypted tables): refused unless the server starts with `ferrogres.allow_incompatible_storage = on` (startup-only, not settable per session). Then every such `CREATE` gives a WARNING, a marker file in the data folder makes Ferrogres refuse to start on that folder without the flag, and a view lists the incompatible objects to convert before moving back to stock.
- **Extensions.**
  - SQL and PL/pgSQL extensions (a `.control` file plus SQL scripts) work through `CREATE EXTENSION`.
  - contrib is ported to Rust as built-ins, like the `regress.so` functions, because check-world tests it. **Decided 2026-12-08: every extension, our contrib included, is built on the same public Rust extension API** that third parties use (dogfooding: contrib's tests become the API's tests, and gaps show up before outside authors hit them). An extension crate depends on the API crate only, never on `query`/`storage`/`catalog` internals; whatever contrib needs (fmgr-style functions, SRFs, types, operators, opclass support functions, GUCs, notices, hooks, FDW routines, read access to pages/buffers for inspection modules) the API must offer, inspection-only internals behind an explicitly unstable part of it. The API has its own set of types (datum, OID, arrays, records, errors, ...) owned by the `ext` crate: no re-exports of internal crates' types, so internals can change without breaking extensions. The types may still change until the first release; after that, only with a version bump.

  - Third-party C extensions (`.so` files linked against the backend's internal C API) do not load unmodified. Emulating the C backend's structs and hooks would be a second project and works against threads, WASM, and the embedded library. Instead there is a native **Rust extension API**, plus an optional compatibility layer for simple function-only C extensions (plain fmgr V1 functions, no hooks, access methods, or storage internals).
  - **Popular third-party extensions ship with Ferrogres, each in its own GitHub repo** (e.g. `ferrogres-ext-vector`) built on the Rust extension API. The server pulls them in as dependencies behind Cargo features that are on by default, so `CREATE EXTENSION vector` just works with nothing to install, and builds like the embedded library or WASM can leave them out. Each keeps the same SQL surface as the original (types, operators, functions, index access method names, catalog-visible objects), so apps work unchanged; the implementation is ours and can be faster (e.g. SIMD distances, better HNSW, quantization, DiskANN-style indexes for vectors).
  - **Which ones:** by real-world demand, starting with the top 10–20 (cloud providers' supported-extension lists are a guide). The project owner uses **pgvector, citext, pg_trgm, and PostGIS** all the time, so those come first. citext and pg_trgm are contrib (PostgreSQL license, tested by check-world), so they are built-ins in this repo, not separate repos, and come early with `CREATE EXTENSION`; pgvector then PostGIS lead the separate-repo list, followed by TimescaleDB, Citus, … . Everything else goes through the Rust extension API.
  - **If an extension's own team ships a Rust-API version, we switch to theirs** and retire or hand over our repo. Each of our extension repos says so in its README.
  - **Licenses:** permissive originals (MIT, BSD, Apache-2.0, PostgreSQL) are ported directly, keeping their copyright notice (and Apache's NOTICE). Copyleft or source-available originals (GPL, AGPL, Timescale license, BSL) are built **clean-room**, so Ferrogres stays under the PostgreSQL license:
    - **Two contexts.** A *spec* agent reads their docs and source and writes a detailed behavioural spec under `specs/<extension>/`: SQL surface, inputs/outputs, edge cases, error texts, on-disk/wire formats, and algorithms described in prose or math. No code, comments, internal names, or file structure copied from their source. A separate review pass checks the spec for copied material before it is used.
    - An *implementing* agent, in a fresh context that never reads or fetches their source, builds from the spec, their public docs, and the standards they implement (OGC Simple Features / ISO 19125, SQL/MM Spatial for PostGIS). Each module notes which spec sections it implements.
    - **Our own tests** come from the spec and are written by us.
    - **Their test suite runs last, as a black box,** fetched into `build/` at test time and never committed. For each failure we write our own test that reproduces the behaviour (not a copy of theirs), then fix the code.
    - Before a release, a similarity scan of our code against their source, done as a separate step by someone not writing the code.

## Scope (C lines in upstream, for size only)

| Area | Lines |
|---|---|
| src/backend (the server) | 1,186K |
| src/include | 168K |
| src/pl (PL/pgSQL etc.) | 55K |
| src/common, src/port | 39K |
| contrib (check-world tests these too) | 121K |
| clients: psql, pg_dump, libpq | 231K |

## What "pass all their tests" really means

Most of their tests compare output byte for byte against an expected file. So we must match:
- **Error and notice text, word for word**, including hints and the cursor position.
- **EXPLAIN output.** 78 of the 245 regression files run EXPLAIN. That means the planner must make the same choices and print the same costs. So the cost model is something we copy, not something we redesign.
- **Row order** in places where upstream's order comes from how rows sit on disk or how they hash.

This is the default, not a hard rule. If matching upstream would cost us speed or make things worse for users, we can choose to be different. Each difference must:
- Have a reason, and be listed in `DEVIATIONS.md`.
- Come with a patched expected file in our test overrides. That way the test still runs and checks our new output.

So "100% of tests pass" stays honest: every test passes, either matching upstream or matching a documented change.

Some things never change, because apps and tools depend on them:
- SQLSTATE error codes (apps check these, not the message text).
- The wire protocol.
- The structure of `EXPLAIN (FORMAT JSON)` (tools parse it).
- Query results, except where SQL leaves the row order undefined.

## i18n

Every message a person reads goes through one message catalog: errors, notices, hints, and log lines. The only things that stay untranslated are the SQL language and the names apps rely on: keywords, function names, config names, and SQLSTATE codes.

- **English text matches upstream,** so the tests still pass.
- **Start with upstream's translations.** Postgres already has 15 languages for about 6,900 server messages, as gettext `.po` files under the same license. We import them, so we keep the `.po` format.
- **Better than upstream:** the client's language and the server log's language are set separately. Upstream uses one setting (`lc_messages`) for both, so only a superuser can change it. With ours, any user can choose their language while the log stays in one language for admins.
- **A stable message ID on each error,** sent as an extra error field. The protocol tells clients to ignore fields they don't know, so old drivers won't break. Apps get to match on the ID instead of the translated text.

## How we get test signal early

A blank page gives no test signal until the server can run. So we build one thin slice that works end to end first, then widen it:

1. A server that speaks the wire protocol, so upstream's `pg_regress` and C `psql` can run against it on day one.
2. **The pass count is our main metric.** CI runs all of check-world on every commit and tracks how many tests pass. It should never go down.
3. Differential testing: send the same SQL to our server and to stock Postgres 19, then compare the results.

## Phases

0. **Baseline.** Build stock Postgres 19 with meson. Run check-world. Record pgbench and TPC-H numbers on the M4 Max. Set up local checks (no GitHub CI until a beta).
1. **Thin slice.** Wire protocol, parser, a heap table stored in the real Postgres page format, sequential scan, simple INSERT and SELECT. Get the first regression files passing.
2. **Storage core.** Buffer manager, WAL, MVCC, transactions, and btree. Test: data folders swap both ways with stock Postgres 19.
3. **SQL breadth.** All the data types, functions, and catalogs, the full planner, and the executor. Most regression files should pass by the end of this phase.
4. **The rest of the server.** Other index types (GIN, GiST, BRIN, hash, SP-GiST), replication, PL/pgSQL, and contrib.
5. **Speed.** Profile it and beat the baseline.
6. **New powers.** Threads, the embedded library, and WASM. These are designed in from phase 1, so here we mostly turn them on.
   - **Option: single-file storage, SQLite style** (owner 2026-12-19). An embedded/server mode that keeps a cluster in two files, `app.db` (header with the pg_control contents, a page map from (relfilenode, fork, block) to file page, all relation pages, the SLRUs, a free-page list) and `app.db-wal` (the same WAL records, reset at checkpoint). Page format, WAL records, MVCC and SQL stay unchanged: only the on-disk packaging differs. Prerequisite: one storage I/O interface (SQLite-VFS-like) under every file access: smgr, WAL, SLRUs, control file, relmap, twophase, slots, temp files. WASM needs the same interface. The point is SQLite's convenience (copy one file, no initdb, `open(path)`), not speed. Expected gains: cheap CREATE/DROP (no file create/unlink/dir fsync), one fsync per checkpoint, one fd; costs: a page-map lookup per block read, less contiguous large tables, file shrinks only on compaction. One process owns the file (exclusive lock; others connect by socket), one database per file at first; directory <-> single-file by dump/restore, a converter later. Unlike SQLite, many concurrent writers (MVCC). Backlog: P6-1..P6-3.
   - **Option: multi-node sync, local-first** (owner 2026-12-19). A WASM copy in the browser, single-file `app.db` copies and full servers stay in near-real-time sync, any of them writable. Transport: logical decoding/replication (pgoutput, what we already ship), every node publishing and subscribing with `origin = none`; WebSocket transport for browsers. Ordering: a hybrid logical clock (HLC: wall time + counter, max(local, received) + 1 on receive, node id breaks ties, warn/refuse writes past a max drift) stored as the commit timestamp; conflicts resolve last-writer-wins per row by HLC. The mode deliberately limits what a schema may do, so it converges:
     - No sequences, serial or identity columns on replicated tables (error at DDL). Unique ids instead: UUIDv7, UUIDv4, and a few more formats (e.g. ULID, a Snowflake-style bigint from HLC time + node id + counter).
     - CRDT counter type (`ferrogres_extras`): `SET c = c + n` replicates as a delta, merged by sum. Read-modify-write on a plain column (`SET col = f(col)` or using other columns of the row) raises a WARNING (an error under a strict setting); app-side read-then-write can't be detected.
     - Foreign keys must be `ON DELETE CASCADE`; deleted keys keep a tombstone with their HLC, and an incoming child whose parent is tombstoned is deleted on apply, so a delete on one node and a child insert on another converge on every node.
     - No unique constraints or unique indexes (nor exclusion constraints) other than the primary key, which must be one of the unique id formats above.
     - Stock Postgres can join only as a read-only copy or a source of rows only it writes (no HLC/LWW there).
     - Clients get filtered sync: publication row filters/column lists tied to the user's RLS, writes coming up permission-checked; offline copies catch up through their slot within a retention limit, else re-snapshot.
     Not stock behaviour: lives behind an explicit mode, with DEVIATIONS.md entries. Backlog: P6-4..P6-9.
7. **Clients.** A Rust client library, then psql and pg_dump.
8. **Extensions.** PL/Perl and PL/Python are not shipped (owner 2026-12-09, DEVIATIONS.md); the language API they would use (handler, SPI, triggers, transforms) is, with our own Rust tests. The Rust extension API and the C compatibility layer, then popular third-party extensions in their own repos, shipped on by default with the same SQL surface (pgvector first). `CREATE EXTENSION` for SQL extensions and the contrib ports come earlier, in phases 3 and 4.
9. **Production readiness** (added 2026-12-09). What a real deployment needs that phases 0–8 don't cover or only touch: authentication (pg_hba.conf, SCRAM-SHA-256), TLS, physical streaming replication and hot standby, base backups and PITR (archiving, restore_command, timelines), logical replication workers, our own initdb and the server tools (pg_ctl compatibility, pg_controldata, pg_resetwal, pg_upgrade from stock), the logging collector, ops hardening (limits, timeouts, disk-full and out-of-memory behaviour without corruption, fuzzing the wire boundary), the TAP suite as a measured signal, Linux as the production target with release builds, and a long crash/soak run on an idle machine. Comes after the planned phases unless the owner reprioritizes; the TAP runner can start earlier because it is test signal. Backlog: Phase 9.

## Wishlist (after compatibility)

Things engineers and DBAs have long wanted from Postgres. None of it competes with phases 1–4: compatibility comes first. Check upstream before starting any item, since Postgres keeps adding things (e.g. `uuidv7()` in 18). Features that are new SQL live in `ferrogres_extras`, never `pg_catalog`.

**Fits as an extra or a server feature (no on-disk change):**
- Many cheap connections / built-in pooling (threads already aim here) and the embedded mode.
- Query hints and plan pinning / plan baselines.
- Incremental materialized views (refresh only what changed).
- Built-in job scheduler (pg_cron-style).
- Audit logging (pgaudit-style).
- DDL in logical replication, toward zero-downtime major-version upgrades.
- Plan history and regressed-query views (auto_explain-style data built in).
- System-versioned temporal tables (`FOR SYSTEM_TIME AS OF`).
- Global unique indexes across partitions.
- `ALTER TYPE … DROP VALUE` for enums, autonomous transactions, online table repack without long locks.
- An HTTP/REST or GraphQL endpoint.

**Opt-in only, because stock Postgres can't read it** (new table access methods, each listed in `DEVIATIONS.md`):
- No-vacuum / undo-based storage.
- Columnar tables for analytics.
- Transparent data encryption.
- Column reordering.

**Out of scope for now:** built-in sharding (the Citus-style extension route covers it). Multi-master writes moved to the phase 6 "multi-node sync" option (owner 2026-12-19).

## Hard parts

- **Matching behavior with no shared code.** Planner costs, error text, and edge cases in data types (numeric, dates and times, collation) all have to match exactly. Differential fuzzing against stock Postgres is how we catch the gaps.
- **On-disk format.** Pages, WAL records, commit logs, TOAST, and catalogs have to match byte for byte. A small bug here corrupts data without any warning.
- **Moving to Postgres 20 later.** Each major release changes catalogs and some output. We take that on after 19 is done.
- **Speed.** Postgres's hot paths have been tuned for 30 years. We check pgbench every phase, not just at the end.

## Our own tests (finding bugs in theirs)

- Fuzz targets for every module that uses `unsafe` (required).
- Differential fuzzing against stock Postgres 19.
- SQLancer and sqlsmith to find wrong-answer bugs in queries.
- Crash tests: kill -9 while writing, then recover and check the data.
- Bugs that exist in upstream too get reported to pgsql-bugs.

## Estimate

About 2,000 to 4,000 AI hours. A blank page means we read and understand the C code instead of translating it line by line. Dropping libpq and old versions saves a little.

## Progress (2026-12-16)

- **Phases 0-4 done** (smaller leftovers stay in BACKLOG.md): upstream regression 243/243, isolation 139/139, contrib 197/197,
  ecpg 66/66, modules 8/8, TAP 25,277/25,485. Stock opens our data folders and we open its.
- **Phase 8 mostly done:** the public Rust extension API, with all of contrib on it.
  Third-party extensions in their own repos (pgvector first) not started.
- **Phase 9 mostly done:** auth, post-quantum TLS, streaming replication, hot standby,
  base backups/PITR, logical replication (leftovers open), our own initdb. Left: soak run
  (P9-11), release builds, some tool rewrites (Q9).
- **Phase 5 (speed) in progress:** TPC-H plans match stock; executor, planner CPU and
  allocation work is closing the gap (see README and baseline/parity.md).
- **Phases 6-7 not started** (threads already are the connection model; M:N scheduling,
  embedded library, WASM, Rust client/psql/pg_dump to come).
- About 765k lines of Rust across 19 crates.

## Name

Ferrogres. Ferro means iron, and rust is iron oxide. It avoids both the "Rust" and "Postgres" trademarks.
