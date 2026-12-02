# Ferrogres

PostgreSQL 19 written again from a blank page in idiomatic Rust: same wire protocol,
same on-disk format, same behaviour, checked against stock Postgres's own test suite.

> **Work in progress — not usable yet.** Ferrogres runs a growing subset of SQL, but
> large parts of the server are missing (WAL and crash recovery, real locking, most
> index types, replication, …). Don't put data you care about in it.

## Status

- Upstream regression suite (`pg_regress`): **43 / 243** files pass
  (`tests/passcount.txt` has the current number).
- Current phase: **Phase 1, thin slice** — reading and writing a data folder made by
  stock `initdb`, through the wire protocol, with stock psql as the client.

What's done, in progress, and next lives in [BACKLOG.md](BACKLOG.md). Goals, decisions,
phases and the estimate are in [plan.md](plan.md). Intentional differences from stock
are listed in [DEVIATIONS.md](DEVIATIONS.md).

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

`scripts/check.sh` runs fmt, clippy, the tests and the unsafe-needs-fuzz rule;
`scripts/ferro-regress.sh` runs the upstream regression suite against Ferrogres.

## License

PostgreSQL License, see [LICENSE](LICENSE).
