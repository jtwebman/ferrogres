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

| Benchmark (Linux) | Baseline 2026-12-19 | Since then (per-task checks) |
|---|---|---|
| TPC-H SF1, 22 queries, serial (time) | 1.15x | Q17 1.45x -> 0.66-0.81x, Q1 1.30x -> 1.04-1.13x |
| TPC-H SF1, 22 queries, parallel (time) | 1.13x | Q17 1.43x -> 0.66-0.81x, Q1 1.27x -> 1.07-1.13x |
| pgbench select-only, 1 / 8 / 32 clients (throughput) | 0.77 / 0.68 / 0.82 | |
| pgbench select-only, prepared (throughput) | 0.87 | |
| pgbench tpcb (writes), CPU per transaction | 1.10-1.14x | |
| COPY 6M rows (time) | 1.07x | 0.91-0.94x |
| COPY 6M rows into a table with a btree (time) | 1.35x | 1.27x, then ~1.0x on macOS (Linux re-check pending) |
| create/drop table loop (time) | 1.09x | |

The per-task numbers were taken on a busy host; a full quiet-host Linux re-baseline (P5-93)
is running and will replace this table. All 22 TPC-H results are identical to stock's. On
macOS, Q1 (0.89x), Q10 and Q15 (0.82x), Q13 (0.96x) and Q17 (0.66x) are faster than stock.

Measurements and write-ups: [baseline/parity.md](baseline/parity.md).

## What's left

- **Speed (Phase 5, now):**
  - a Linux-only gap in table scans: stock scans about 30% faster on Linux than on macOS,
    ours runs the same on both (P5-92);
  - CPU per statement on short queries: planning, executor startup, session code
    (P5-36, P5-88);
  - the btree insert during COPY (P5-89);
  - a few TPC-H queries (Q10, Q15, Q7, Q2) (P5-87);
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
