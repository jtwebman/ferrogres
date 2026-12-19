# Ferrogres

PostgreSQL 19 written again from a blank page in idiomatic Rust: same wire protocol,
same on-disk format, same behaviour, checked against stock Postgres's own test suites.

> **Work in progress, not production-ready.** Ferrogres passes upstream's regression,
> isolation and contrib suites and opens data folders made by stock Postgres, but it is
> slower than stock today and hasn't had a long soak run yet. Don't put data you care
> about in it.

## Status (2026-12-19)

Correctness is caught up with stock; the current phase is **Phase 5, speed**: within about
15% of stock on Linux overall, faster than stock on some workloads.

| Upstream suite, run against Ferrogres | Passing |
|---|---|
| Regression (`pg_regress`) | **243 / 243** |
| Isolation (concurrency specs) | **139 / 139** |
| contrib regression | **197 / 197** (PL/Perl and PL/Python transforms not shipped) |
| ecpg | **66 / 66** |
| test modules | **8 / 8** |
| TAP (recovery, replication, auth, bin tools, contrib, modules) | **25,277 / 25,485** (99.2%) |

Plus our own ~580 stock-comparison tests (`crates/server/tests/stock.rs`), which run the
same SQL against stock and Ferrogres and compare the output byte for byte, a
differential query fuzzer, and crash-recovery tests. Current counts live in `tests/*passcount.txt`.

What works today, all with stock's on-disk format: WAL and crash recovery, MVCC and
row/table locking, serializable isolation, btree, hash, GIN, GiST, SP-GiST and BRIN
indexes, TOAST, VACUUM and autovacuum, PL/pgSQL, two-phase commit, physical streaming
replication and hot standby, logical replication, base backups and point-in-time
recovery, SCRAM authentication, post-quantum TLS (rustls, ML-KEM), XML, and contrib
ported to Rust on our public extension API.

### Speed

The target is 1.0x stock, judged on Linux (macOS is secondary). For time, lower is better;
for throughput, higher is better.

| Benchmark (Linux, quiet host) | P5-100 (2026-12-19, after P5-88c..P5-97) | P5-93 (before) |
|---|---|---|
| TPC-H SF1, 22 queries, serial (time) | 1.02x | 1.08x |
| TPC-H SF1, 22 queries, parallel (time) | 1.00x | 1.08x |
| pgbench select-only, 1 / 8 / 32 clients (throughput) | 0.82 / 0.74 / 0.92 | 0.74 / 0.72 / 0.84 |
| pgbench select-only, prepared (throughput) | 0.92 | 0.89 |
| pgbench tpcb (writes), CPU per transaction, c=1 / c=8 | 1.39x / 1.24x (stock got cheaper in the VM; ours c=1 -10%) | 1.09x / 1.13x |
| COPY 6M rows (time) | 0.96-1.02x | 1.02x |
| COPY 6M rows into a table with a btree (time) | 1.14-1.17x | 1.13x |
| create/drop table loop (time) | 1.16-1.34x (70-90 ms test) | 0.90x |

All 22 TPC-H results are identical to stock's. The remaining gaps are CPU per short statement
(select-only 1.4-1.5x stock's CPU at 1 and 8 clients), planning many-table joins (TPC-H Q8 plans
in 2.7 ms against 0.5), a few small TPC-H queries (Q10, Q11, Q16 at 1.1-1.3x), COPY into an indexed
table, and create/drop table. Details and profiles:
[baseline/parity.md](baseline/parity.md).

## What's left

- **Speed (Phase 5, now):**
  - a Linux-only gap in table scans: stock scans about 30% faster on Linux than on macOS,
    ours runs the same on both (P5-92);
  - CPU per statement on short queries: planning, executor startup, session code
    (P5-36, P5-88);
  - the btree insert during COPY (P5-89);
  - planning of many-table joins (Q8 plans in 2.7 ms against stock's 0.5) (P5-99), and a few
    small TPC-H queries (Q10, Q11, Q16) (P5-87);
  - create/drop table (P5-NEW-p5-100-1);
  - asynchronous reads and read-ahead (P5-37);
  - then a long soak run on an idle machine (P9-11).
- **Production readiness (Phase 9 leftovers):**
  - release builds for Linux;
  - extra auth methods (cert, LDAP, GSSAPI, OAuth);
  - non-English and glibc collations;
  - a few flaky tests;
  - the last ~200 TAP checks.
- **New powers (Phase 6):**
  - connections as light sessions on a few worker threads, so 10,000 connections need
    no pooler;
  - an embedded library with `open(path)`;
  - an optional SQLite-style single-file storage mode;
  - WASM;
  - local-first read sync to browser and app copies.
- **Clients and extensions (Phases 7-8):**
  - a Rust client, psql and pg_dump;
  - third-party extensions in their own repos, pgvector then PostGIS first.

The live task list is [BACKLOG.md](BACKLOG.md); the plan and its decisions are in [plan.md](plan.md).

## Docs

- [plan.md](plan.md): goals, decisions, phases, estimate.
- [BACKLOG.md](BACKLOG.md): what's in progress and next (finished tasks are archived in
  [docs/backlog-done.md](docs/backlog-done.md)).
- [DEVIATIONS.md](DEVIATIONS.md): intentional differences from stock.
- [CLAUDE.md](CLAUDE.md): how work is organised (the project is built by AI agents).

## Goals

- 100% compatible with Postgres 19: passes all of upstream's `check-world`.
- Same on-disk format: stock Postgres 19 opens our data folders and we open its.
- Same speed or faster on pgbench, TPC-H and the test suite.
- Things C Postgres can't do: connections as threads, an embedded library, WASM.

## Building and trying it

```sh
scripts/build-upstream.sh          # stock Postgres 19 into build/pg-install (reference + tools)
cargo build --release -p server    # target/release/ferrogres
build/pg-install/bin/initdb -D /tmp/fg -U postgres -A trust
target/release/ferrogres -D /tmp/fg -p 55432 -k /tmp
build/pg-install/bin/psql -h /tmp -p 55432 -U postgres
```

Checks (all local, there is no CI on purpose):

- `scripts/check.sh`: fmt, clippy, tests, the unsafe-needs-fuzz rule, query fuzzing (~4 min plus the stock tests).
- `scripts/check.sh --regress --isolation`: adds the upstream regression, contrib,
  modules, ecpg and isolation suites.
- `scripts/tap.sh`: upstream TAP suites.
- `scripts/linux-check.sh`: the same in a Linux container, plus `bench` (pgbench / TPC-H
  against stock) and `profile`.

## License

PostgreSQL License, see [LICENSE](LICENSE).
