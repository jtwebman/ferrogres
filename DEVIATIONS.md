# Deviations from stock Postgres 19

Each entry: what differs, why, and which expected files (if any) are
patched under `tests/overrides/expected/`.

## CREATE DATABASE always copies files (no WAL_LOG strategy)

Stock 19 defaults to `STRATEGY = WAL_LOG`: it copies the template block by
block through shared buffers and WAL-logs each block. We have no WAL yet,
so both `WAL_LOG` and `FILE_COPY` (the option is still validated) copy the
template's directory file by file, plus the template's pages that are
modified in memory but not yet on disk. `pg_internal.init` is not copied
(WAL_LOG doesn't copy it either; it is rebuilt on connect).

What must still hold: the resulting directory is what stock expects to
open — the same relation files (every fork), `PG_VERSION` and
`pg_filenode.map` — and the pg_database row matches what stock writes
(`datfrozenxid`/`datminmxid`/`dathasloginevt`/`datcollversion` from the
template, `datacl` NULL). Stock opens it after our clean shutdown
(with `ignore_system_indexes = on`, like all our catalog writes: no
catalog index entries yet).

Not crash-safe: the copy is on disk right away but the pg_database row
only reaches disk at shutdown, so a crash leaves an orphan
`base/<oid>` directory (stock's FILE_COPY has the same window, narrowed by
`ForceSyncCommit`). DROP DATABASE removes the directory at commit.

No expected-file overrides.

## INSERT/COPY through a partitioned table: a leaf changed during a lock wait fails

When a row routed through a partitioned parent reaches a partition it has
to wait for (RowExclusiveLock, held by e.g. TRUNCATE, CREATE INDEX or
ALTER TABLE on that partition), stock rebuilds the partition's relcache
entry after the wait and writes into it. We can't swap catalogs in the
middle of a statement, so if the commit we waited for changed that leaf
(its pg_class row, columns, indexes or triggers), the statement fails with
`could not serialize access due to concurrent update` (40001) instead of
writing with stale catalogs (rows into the old file, a missing index
entry, a skipped check). The default partition's narrowed constraint after
a concurrent ATTACH is still checked like stock. See
`crates/query/src/partition.rs` `Router::open`.

No expected-file overrides.
