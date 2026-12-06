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


## A write that waited for a lock on a changed partition can fail with 40001

A statement restarts on fresh catalogs when a relation lock it waited for
changed that relation (P2-42), but only while it has written nothing yet.
A multi-row INSERT that already wrote rows, COPY FROM (client data already
read) and an extended-protocol Execute with a row limit can't restart: if a
later leaf partition changed during the wait (TRUNCATE, new index, new
constraint), they fail with `could not serialize access due to concurrent
update` (40001) instead of writing with outdated catalogs. Stock picks up the
new catalogs mid-statement and succeeds.

No expected-file overrides.
