-- P4-3: hash indexes. Builds (sorted and not), inserts with bucket splits
-- and overflow pages, index and bitmap scans (forward and backward),
-- cross-type keys, partial and expression indexes, VACUUM, REINDEX,
-- TRUNCATE, temp and unlogged tables, plans with and without costs, and
-- stock's errors. Tables are only VACUUMed (no ANALYZE): both servers
-- estimate without statistics.

create table hi (id int4, k int4, t text, f float8, n name) with (autovacuum_enabled = off);
insert into hi select i, (i * 7919) % 3000, 'v' || (i % 500), (i % 250) / 4.0, 'n' || (i % 100)
  from generate_series(1, 6000) i;
insert into hi values (6001, null, null, null, null);
create index hi_k on hi using hash (k);
create index hi_t on hi using hash (t);
create index hi_f on hi using hash (f) with (fillfactor = 60);
create index hi_n on hi using hash (n name_ops);
vacuum hi;
select relname, relpages, reltuples from pg_class where relname like 'hi%' order by 1;
\d hi

-- equality scans
explain (costs off) select * from hi where k = 42;
explain select * from hi where k = 42;
select * from hi where k = 42;
select id from hi where t = 'v17';
select count(*) from hi where t = 'v17';
select id from hi where f = 12.5;
select id from hi where n = 'n42';
select count(*) from hi where k = 3001;
select count(*) from hi where k is null;
explain (costs off) select * from hi where k is null;
explain (costs off) select * from hi where k > 10;
explain (costs off) select * from hi where k in (1, 2, 3);
select * from hi where k = null::int4;
explain select * from hi where k in (1, 2, 3);
select id from hi where k in (1, 2, 3, null) order by id;
select id from hi where k = any('{}'::int4[]);
explain (costs off) select id from hi where k = 1 or k = 2;
select id from hi where k = 1 or k = 2 order by id;
explain (analyze, costs off, timing off, summary off, buffers off) select id from hi where k in (1, 2, 3);
explain (analyze, costs off, timing off, summary off, buffers off) select id from hi where k = 42;

set enable_bitmapscan = off;
explain (costs off) select * from hi where k = 42;
explain select * from hi where k = 42;
select id, k from hi where k = 42;
select id from hi where t = 'v17';
-- cross-type: int4 column, int8 and int2 values
explain (costs off) select id from hi where k = 42::int8;
select id from hi where k = 42::int8;
select id from hi where k = 42::int2;
select id from hi where f = 12.5::float4;
-- more conditions: rechecked on the heap row
select id from hi where k = 42 and id > 3000;
select id from hi where k = 42 and k = 43;
explain (costs off) select id from hi where k = 42 and t = 'v17';
select id from hi where k = 42 and t = 'v42';
reset enable_bitmapscan;

-- backward scans
begin;
set local enable_seqscan = off;
set local enable_bitmapscan = off;
declare c scroll cursor for select id from hi where t = 'v3';
fetch 3 from c;
fetch backward 2 from c;
move forward all in c;
fetch backward 4 from c;
close c;
commit;

-- inserts split buckets and add overflow pages
create table hs (keycol int4, v int4) with (autovacuum_enabled = off);
create index hs_k on hs using hash (keycol);
insert into hs select 1, i from generate_series(1, 2000) i;
insert into hs select i % 700, i from generate_series(1, 20000) i;
vacuum hs;
select relname, relpages, reltuples from pg_class where relname like 'hs%' order by 1;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*) from hs where keycol = 1;
select count(*) from hs where keycol = 699;
select v from hs where keycol = 5 limit 10;
reset enable_bitmapscan;
select count(*) from hs where keycol = 1;
select count(*) from hs where keycol = 250;
reset enable_seqscan;

-- deletes, aborted inserts and VACUUM's bulk delete and squeeze
delete from hs where keycol = 1;
begin;
insert into hs select 2, i from generate_series(1, 3000) i;
rollback;
vacuum hs;
insert into hs select 2, i from generate_series(1, 100) i;
set enable_seqscan = off;
select count(*) from hs where keycol = 1;
select count(*) from hs where keycol = 2;
select count(*) from hs where keycol = 3;
reset enable_seqscan;

-- REINDEX with another fillfactor, TRUNCATE
alter index hs_k set (fillfactor = 10);
reindex index hs_k;
select relname, relpages from pg_class where relname = 'hs_k';
set enable_seqscan = off;
select count(*) from hs where keycol = 3;
reset enable_seqscan;
truncate hs;
insert into hs values (1, 1), (2, 2), (1, 3);
set enable_seqscan = off;
select * from hs where keycol = 1;
reset enable_seqscan;

-- a large build (sorted: more buckets than maintenance_work_mem pages)
set maintenance_work_mem = '1MB';
create table hb (a int8, b text) with (autovacuum_enabled = off);
insert into hb select i, md5(i::text) from generate_series(1, 30000) i;
create index hb_a on hb using hash (a);
create index hb_b on hb using hash (b);
reset maintenance_work_mem;
vacuum hb;
select relname, relpages, reltuples from pg_class where relname like 'hb%' order by 1;
set enable_seqscan = off;
select * from hb where a = 12345;
select a from hb where b = md5('777');
select count(*) from hb where a = 99999;
reset enable_seqscan;

-- partial and expression indexes
create index hi_part on hi using hash (id) where id = 4321;
create index hi_expr on hi using hash ((k + 1));
explain (costs off) select * from hi where id = 4321;
select * from hi where id = 4321;
explain (costs off) select id from hi where k + 1 = 43;
select id from hi where k + 1 = 43;

-- other types
create table ht (u uuid, m macaddr, d date, b bool, x numeric, o oid, ts timestamptz, c char(3), v varchar);
insert into ht select md5(i::text)::uuid, ('08:00:2b:01:02:' || lpad(to_hex(i % 256), 2, '0'))::macaddr,
  date '2020-01-01' + i % 400, i % 3 = 0, i / 7.0, i, timestamptz '2021-06-01 00:00+00' + (i % 90) * interval '1 hour',
  (i % 40)::text, 'x' || (i % 60)
  from generate_series(1, 2000) i;
create index on ht using hash (u);
create index on ht using hash (m);
create index on ht using hash (d);
create index on ht using hash (b);
create index on ht using hash (x);
create index on ht using hash (o);
create index on ht using hash (ts);
create index on ht using hash (c);
create index on ht using hash (v);
\d ht
set enable_seqscan = off;
select count(*) from ht where u = md5('100')::uuid;
select count(*) from ht where m = '08:00:2b:01:02:0a';
select count(*) from ht where d = '2020-03-01';
select count(*) from ht where b;
select count(*) from ht where b = false;
select count(*) from ht where x = 10;
select count(*) from ht where o = 77;
select count(*) from ht where ts = '2021-06-01 05:00+00';
select count(*) from ht where c = '7';
select count(*) from ht where v = 'x7';
explain (costs off) select * from ht where v = 'x7';
reset enable_seqscan;

-- temp and unlogged tables
create temp table htemp (x int, y int);
insert into htemp select i, i from generate_series(1, 1000) i;
create index on htemp using hash (x);
set enable_seqscan = off;
select * from htemp where x = 500;
reset enable_seqscan;
create unlogged table hunl (x int);
create index hunl_x on hunl using hash (x);
insert into hunl select generate_series(1, 500);
set enable_seqscan = off;
select * from hunl where x = 250;
reset enable_seqscan;

-- errors
create unique index on hi using hash (k);
create index on hi using hash (k, t);
create index on hi using hash (k) include (t);
create index on hi using hash (k desc);
create index on hi using hash (k nulls first);
create index on hi using hash (k) with (fillfactor = 9);
create index on hi using hash (k) with (fillfactor = 101);
create index on hi using hash (k) with (pages_per_range = 2);
create index on hi using hash (k int4_ops, t);
create index on hi using hash (id point_ops);
alter table hi add constraint hi_uk unique using index hi_k;
cluster hi using hi_k;
select amname, amhandler, amtype from pg_am where amname = 'hash';

drop table hi, hs, hb, ht, htemp, hunl;
