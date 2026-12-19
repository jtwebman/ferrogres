# Ferrogres

PostgreSQL 19 written again from a blank page in idiomatic Rust: same wire protocol,
same on-disk format, same behaviour, checked against stock Postgres's own test suites.

> **Work in progress, not production-ready.** Ferrogres passes upstream's regression,
> isolation and contrib suites and opens data folders made by stock Postgres, but it is
> slower than stock today and hasn't had a long soak run yet. Don't put data you care
> about in it.

## Status (2026-12-16)

Correctness is caught up with stock; the current phase is **Phase 5, speed**.

| Upstream suite, run against Ferrogres | Passing |
|---|---|
| Regression (`pg_regress`) | **243 / 243** |
| Isolation (concurrency specs) | **139 / 139** |
| contrib regression | **197 / 197** (PL/Perl and PL/Python transforms not shipped) |
| ecpg | **66 / 66** |
| test modules | **8 / 8** |
| TAP (recovery, replication, auth, bin tools, contrib, modules) | **25,277 / 25,485** (99.2%) |

Plus our own ~570 stock-comparison tests (`crates/server/tests/stock.rs`), which run the
same SQL against stock and Ferrogres and compare the output byte for byte, a
differential query fuzzer, and crash-recovery tests. Current counts live in `tests/*passcount.txt`.

What works today, all with stock's on-disk format: WAL and crash recovery, MVCC and
row/table locking, serializable isolation, btree, hash, GIN, GiST, SP-GiST and BRIN
indexes, TOAST, VACUUM and autovacuum, PL/pgSQL, two-phase commit, physical streaming
replication and hot standby, logical replication, base backups and point-in-time
recovery, SCRAM authentication, post-quantum TLS (rustls, ML-KEM), XML, and contrib
ported to Rust on our public extension API.

### Speed

The target is 1.0x stock, judged on Linux. Latest Linux baseline (2026-12-19, quiet host); for time,
lower is better, for throughput, higher is better:

| Benchmark | Ours vs stock | One day earlier |
|---|---|---|
| TPC-H SF1, 22 queries, serial (time) | 1.15x | 1.17x |
| TPC-H SF1, 22 queries, parallel (time) | 1.13x | 1.19x |
| pgbench select-only, 1 client (throughput) | 0.77 | 0.61-0.75 |
| pgbench select-only, prepared (throughput) | 0.87 | 0.86 |
| pgbench select-only, 8 / 32 clients (throughput) | 0.68 / 0.82 | 0.56 / 0.76 |
| pgbench tpcb (writes, throughput) | 0.6-1.0 (noisy host; CPU per transaction 1.1x stock) | 0.6-1.0 (CPU 1.4x) |
| COPY 6M rows (time) | 1.07x (1.35x with a btree) | 1.1x (1.6x) |
| create/drop table loop (time) | 1.09x | 1.55x |

All 22 TPC-H results are identical to stock's. The biggest remaining costs are CPU per
statement (parse/plan/executor startup), Q17, COPY into indexed tables, and a few TPC-H queries (Q10, Q15, Q7); each
has a task in BACKLOG.md and a profile in baseline/parity.md.

Measurements and write-ups: [baseline/parity.md](baseline/parity.md).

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
