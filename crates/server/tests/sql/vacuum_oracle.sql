-- P1-135 vacuum_files: deletes, VACUUM, inserts that reuse the space,
-- on a table with btree, hash and GIN indexes (and a TOAST table).
create table v (id int4, k int4, t text, arr int4[], pad text) with (autovacuum_enabled = off);
insert into v select g, g % 100, md5(g::text), array[g % 7, g % 11, g], null
  from generate_series(1, 5000) g;
create index v_id on v (id);
create index v_k on v using hash (k);
create index v_arr on v using gin (arr) with (fastupdate = off);
delete from v where id % 3 = 0;
-- (every leaf keeps a row: btree page deletion isn't done here)
delete from v where id > 4200 and id % 10 <> 0;
vacuum v;
insert into v select g, g % 100, md5(g::text), array[g % 5, g], null
  from generate_series(5001, 6500) g;
delete from v where id between 1000 and 1300;
vacuum (index_cleanup on) v;
insert into v select g, g % 100, md5(g::text), array[g % 3, g], repeat('x', 300)
  from generate_series(6501, 7300) g;
update v set k = k + 1 where id between 2000 and 2100;
vacuum v;
-- a table without indexes: dead tuples become unused at once
create table w (a int4, b text) with (autovacuum_enabled = off);
insert into w select g, repeat('y', g % 50) from generate_series(1, 3000) g;
delete from w where a % 2 = 0 or a > 2500;
vacuum w;
insert into w select g, 'z' from generate_series(3001, 4000) g;
-- P1-137: btree page deletion: emptied leaves are unlinked (half-dead,
-- then deleted); once more xids have gone by, the next VACUUM (a
-- cleanup-only scan: no dead rows) puts them in the index's FSM and
-- inserts reuse them. d2's deleted pages are not recyclable yet.
create table d (id int4, t text) with (autovacuum_enabled = off);
insert into d select g, md5(g::text) from generate_series(1, 20000) g;
create index d_id on d (id);
delete from d where id between 2000 and 9000 or id > 15000;
vacuum d;
create table burn (a int4);
insert into burn values (1);
insert into burn values (2);
vacuum d;
insert into d select g, md5(g::text) from generate_series(2000, 5000) g;
create table d2 (id int4) with (autovacuum_enabled = off);
insert into d2 select generate_series(1, 10000);
create index d2_id on d2 (id);
delete from d2 where id between 1000 and 6000;
vacuum d2;
-- P1-137: index keys over TOAST_INDEX_TARGET are compressed
create table lk (id int4, t text) with (autovacuum_enabled = off);
create index lk_t on lk (t);
insert into lk select g, repeat(md5(g::text), 100 + g % 50) from generate_series(1, 300) g;
create index lk_t2 on lk (t);
-- P1-137: heap fillfactor (saveFreeSpace) on insert, after VACUUM too
create table ff (id int4, t text) with (fillfactor = 30, autovacuum_enabled = off);
insert into ff select g, md5(g::text) from generate_series(1, 2000) g;
delete from ff where id % 5 = 0 or id between 300 and 500;
vacuum ff;
insert into ff select g, md5(g::text) from generate_series(2001, 2600) g;
-- P2-4g: VACUUM FULL's sorted build puts pivots with a heap TID (2712
-- bytes) on internal pages (BTMaxItemSizeNoHeapTid); EXTERNAL also stops
-- the index from compressing the keys (ALTER ... SET STORAGE reaches it)
create table nic (i int4 primary key, t text) with (autovacuum_enabled = off);
create index nic_idx on nic (t);
alter table nic alter column t set storage external;
insert into nic select g, repeat('1234567890', 269) from generate_series(1, 30) g;
vacuum full nic;
-- P2-17: CTAS extends the file by several pages at once (hio.c RelationAddBlocks)
create table bx as select g as a, g::text as b from generate_series(1, 10000) g;
-- P2-14: HOT and non-HOT updates; scans prune the pages (read-only ones
-- set them all-visible), and inserts then go where stock puts them
create table hp (id int4, k int4, pad text) with (fillfactor = 70, autovacuum_enabled = off);
create index hp_k on hp (k);
insert into hp select g, g, repeat('p', 60) from generate_series(1, 400) g;
update hp set pad = repeat('q', 60) where id % 3 = 0;
update hp set pad = repeat('r', 60) where id % 3 = 0;
\o /dev/null
select count(*) from hp;
update hp set k = k + 1000 where id % 5 = 0;
select count(*) from hp where k > 0;
update hp set k = k + 1000, pad = 'x' where id % 7 = 0;
select count(*) from hp;
\o
insert into hp select g, g, 'new' from generate_series(1001, 1100) g;
create table bl as select g as a, repeat('x', 100) as b from generate_series(1, 4000) g;
\o /dev/null
select count(*) from bl;
\o
insert into bl values (0, 'new');
-- P1-141: fillfactor in COPY, CTAS, matviews, CLUSTER / VACUUM FULL and
-- ALTER TABLE rewrites
create table fcp (id int4, t text default repeat('c', 40)) with (fillfactor = 40, autovacuum_enabled = off);
copy fcp (id) from program 'seq 1 3000';
create table fct with (fillfactor = 30, autovacuum_enabled = off) as
  select g as a, md5(g::text) as b from generate_series(1, 3000) g;
create materialized view fmv with (fillfactor = 50) as
  select g as a, md5(g::text) as b from generate_series(1, 3000) g;
refresh materialized view fmv;
create table fvf (a int4, b text) with (autovacuum_enabled = off);
insert into fvf select g, md5(g::text) from generate_series(1, 3000) g;
create index fvf_a on fvf (a);
alter table fvf set (fillfactor = 60);
vacuum full fvf;
create table fcl (a int4, b text) with (autovacuum_enabled = off);
insert into fcl select g, md5(g::text) from generate_series(3000, 1, -1) g;
create index fcl_a on fcl (a);
alter table fcl set (fillfactor = 70);
cluster fcl using fcl_a;
create table fat (a int4, b text) with (autovacuum_enabled = off);
insert into fat select g, md5(g::text) from generate_series(1, 3000) g;
alter table fat set (fillfactor = 45), alter column a type int8;
-- P1-141: insert target blocks are per backend: a new session has none
-- and asks the FSM (filled in by VACUUM), not the page the last
-- session's inserts went to
create table tbk (a int4, t text) with (autovacuum_enabled = off);
insert into tbk select g, repeat('a', 100) from generate_series(1, 100) g;
insert into tbk select g, repeat('b', 1500) from generate_series(1, 20) g;
vacuum tbk;
insert into tbk select g, repeat('c', 1500) from generate_series(1, 12) g;
\c
insert into tbk values (0, 'new');
-- P1-141: CREATE INDEX's heap scan sets hint bits (HeapTupleSatisfiesVacuum):
-- committed and aborted inserters (no other scan reads hb first)
create table hb (a int4, t text) with (autovacuum_enabled = off);
insert into hb select g, md5(g::text) from generate_series(1, 2000) g;
begin;
insert into hb select g, 'x' from generate_series(1, 300) g;
rollback;
create index hb_a on hb (a);
-- P1-359: btree pages after leaf and internal splits (random text keys,
-- three levels; suffix truncation with INCLUDE), deduplication (few
-- distinct keys) and non-HOT updates
-- leaving the keys unchanged (bottom-up deletion)
create table bp (id int4, k text, d int4) with (autovacuum_enabled = off);
create index bp_k on bp (k);
create index bp_d on bp (d);
create index bp_di on bp (d, id) include (k);
insert into bp select g, md5(g::text), g % 37 from generate_series(1, 40000) g;
update bp set id = -id where id % 5 = 0;
