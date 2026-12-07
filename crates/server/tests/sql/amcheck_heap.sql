-- The table of the verify_heapam corruption test (amcheck_corruption in
-- stock.rs, after src/bin/pg_amcheck/t/004_verify_heapam.pl and
-- contrib/amcheck/t/001_verify_heapam.pl): 40 rows on one page, frozen;
-- the test damages most tuples (and two TOAST values) each its own way.
create extension if not exists amcheck;
vacuum freeze;
create table ah_t (a bigint, b text, c text);
alter table ah_t set (autovacuum_enabled = false);
alter table ah_t alter column c set storage external;
insert into ah_t select x'DEADF9F9DEADF9F9'::bigint, 'abcdefg', repeat('w', 10000)
  from generate_series(1, 40);
vacuum freeze ah_t;
checkpoint;
