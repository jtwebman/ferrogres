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

## Message catalog: `client_lc_messages` and error field `I`

Messages are translated with upstream's `.po` files (`src/backend/po`,
`src/pl/plpgsql/src/po`), read from the source tree at run time. Default is
English, so every regress test is unaffected.

- **`lc_messages`** behaves as in stock (superuser-settable) and picks the
  language for the client, and for the server log once there is a logger. An
  unknown or non-`.po` language falls back to English (stock would reject a
  locale the OS lacks; we do no `setlocale` check).
- **`client_lc_messages`** (new, any user, default `''`): the client's
  language only. Empty means follow `lc_messages`. Hidden from SHOW ALL and
  `pg_settings` (flags `GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE`) so those outputs
  stay identical to stock; `SHOW client_lc_messages` works.
- **Field `I`** in every ErrorResponse/NoticeResponse: the stable message ID,
  the 64-bit FNV-1a hash of the English msgid (the singular for plural
  messages) as 16 lower-case hex digits. Stock uses no `I`; libpq ignores
  unknown fields, so psql and pg_regress output do not change.
- Field `S` (localized severity) is translated too, `V` stays English.

No expected-file overrides.

## No GEQO: a beam search past `geqo_threshold`

Stock plans a join problem of `geqo_threshold` (12) items or more with GEQO
(src/backend/optimizer/geqo), a genetic search seeded by `geqo_seed`. Its
plan is whatever join order that search happens to reach: on ties and
near-ties (a star of hash joins) a different seeded order, and it often
isn't the exhaustive search's plan. We run the exhaustive search
(`join_search_one_level`) level by level but keep only the 16 cheapest join
relations of each level (falling back to the full search if they lead to no
complete join). Plans of problems that size may differ from stock's;
results don't. With `geqo = off` both run the exhaustive search and plan
alike. The regression suite's GEQO tests (`geqo_threshold = 2` on two or
three items) keep every join relation, so they plan as the exhaustive search.

Problems of more than 63 items (stock: no limit) keep the FROM order of
nested loops.

No expected-file overrides.

## PL/Perl and PL/Python are not shipped

Stock builds `plperl`/`plperlu` and `plpython3u` when Perl and Python are
found, and check-world then runs src/pl/plperl (17 files), src/pl/plpython
(23 files) and the transform contrib modules bool_plperl, hstore_plperl,
jsonb_plperl, hstore_plpython, jsonb_plpython, ltree_plpython (10 tests).
Those tests check Postgres's glue to each interpreter (type conversion, SPI,
triggers, errors from inside Perl/Python), which only exists if we embed the
interpreters. We don't (owner decision 2026-12-09, Q6): `CREATE LANGUAGE
plperl` / `CREATE EXTENSION plpython3u` fail as on a stock build configured
without them. The server side those languages rely on (language handler,
SPI, triggers, DO, subtransactions, transforms) is covered by our own Rust
tests on the extension API (BACKLOG P8-7). scripts/contrib-regress.sh lists
the transform modules as "not shipped" and leaves them out of the total.
A PL/Python extension can come later on the public extension API (P8-8).

No expected-file overrides: the tests are not run.
