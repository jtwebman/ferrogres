-- P4-5: BRIN indexes. Builds (pages_per_range, empty tables), inserts
-- into summarized and unsummarized ranges, minmax opclasses of many types
-- and inclusion opclasses (box, inet, range), multi-column indexes, NULLs,
-- bitmap scans (lossy pages, BitmapAnd/Or with btree), brin_summarize_*
-- and brin_desummarize_range, VACUUM summarizing, REINDEX, TRUNCATE,
-- unlogged tables, plans and stock's errors. No ANALYZE: both servers
-- estimate without statistics. Heap rows are about the same size (stock's
-- free space map fills earlier pages with short rows), and TRUNCATE's
-- index relpages aren't shown (ferrogres leaves 0, index_update_stats
-- counts them).

create table br (id int4, i8 int8, t text, f float8, d date, ts timestamptz,
    n numeric, u uuid, c "char", nm name, b box, ip inet, r int4range, by bytea)
  with (autovacuum_enabled = off);
insert into br select i, i * 1000, 'w' || to_char(i, 'FM00000'), i / 7.0,
    date '2000-01-01' + i, timestamptz '2001-02-03 04:05:06+00' + i * interval '1 hour',
    i * 1.5, ('00000000-0000-0000-0000-' || to_char(i, 'FM000000000000'))::uuid,
    chr(65 + i % 26)::"char", ('n' || i)::name,
    box(point(i % 50, i % 40), point(i % 50 + 2, i % 40 + 3)),
    inet '10.0.0.0' + i, int4range(i, i + 10), int4send(i)
  from generate_series(1, 3000) i;
insert into br (id) values (null), (0);
create index br_id on br using brin (id);
create index br_multi on br using brin (i8, t, f, d, ts, n, u, c, nm, by) with (pages_per_range = 2);
create index br_incl on br using brin (b, ip, r) with (pages_per_range = 4);
select relname, relpages from pg_class where relname ~ '^br(_|$)' order by 1;
select relname, reloptions from pg_class where relname ~ '^br_' order by 1;
\d br

-- plans with costs
explain select * from br where id = 10;
explain select * from br where id between 100 and 200;
explain select * from br where b && box '(1,1),(2,2)';

set enable_seqscan = off;
explain (costs off) select count(*) from br where id = 10;
explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from br where id < 100;
select count(*) from br where id = 10;
select count(*) from br where id < 100;
select count(*) from br where id <= 100;
select count(*) from br where id > 2900;
select count(*) from br where id >= 2900;
select count(*) from br where id is null;
select count(*) from br where id is not null;
select count(*) from br where i8 = 5000;
select count(*) from br where t < 'w00050';
select count(*) from br where t = 'w01234';
select count(*) from br where f > 400;
select count(*) from br where d = date '2000-03-01';
select count(*) from br where ts < '2001-02-04';
select count(*) from br where n between 100 and 120;
select count(*) from br where u = '00000000-0000-0000-0000-000000000777';
select count(*) from br where c = 'C';
select count(*) from br where nm = 'n42';
select count(*) from br where by = int4send(17);
select count(*) from br where i8 = 5000 and t = 'w00005';
select count(*) from br where b && box '(1,1),(2,2)';
select count(*) from br where b @> box '(1,1),(2,2)';
select count(*) from br where b <@ box '(0,0),(10,10)';
select count(*) from br where b << box '(3,0),(4,1)';
select count(*) from br where b ~= box '(1,1),(3,4)';
select count(*) from br where ip << inet '10.0.0.0/24';
select count(*) from br where ip = inet '10.0.1.4';
select count(*) from br where ip >>= inet '10.0.1.4';
select count(*) from br where r @> 42;
select count(*) from br where r && int4range(100, 105);
select count(*) from br where r = int4range(7, 17);
select count(*) from br where r << int4range(5, 6);
select count(*) from br where r is null;
explain (costs off) select count(*) from br where r @> 42;
explain (costs off) select count(*) from br where id = 10 and b && box '(1,1),(2,2)';

-- inserts into summarized ranges and past them
insert into br select i, i * 1000, 'v' || i from generate_series(3001, 3600) i;
insert into br (id, t) values (-5, 'aaa'), (99999, 'zzz');
select count(*) from br where id = -5;
select count(*) from br where id > 3500;
select count(*) from br where t = 'zzz';
select brin_summarize_new_values('br_id');
select brin_summarize_new_values('br_id');
select count(*) from br where id > 3500;
select brin_summarize_range('br_multi', 0);
select brin_desummarize_range('br_id', 0);
select brin_desummarize_range('br_id', 0);
select brin_desummarize_range('br_id', 5);
select count(*) from br where id = 10;
select brin_summarize_range('br_id', 0);
select brin_summarize_range('br_id', 0);
select brin_desummarize_range('br_id', 100000);
select brin_summarize_range('br_id', 100000);
select brin_desummarize_range('br_incl', 3);
vacuum br;
select brin_summarize_new_values('br_incl');
select count(*) from br where b && box '(1,1),(2,2)';
select relname, relpages from pg_class where relname ~ '^br_' order by 1;

-- BitmapAnd / BitmapOr with a btree index
create index br_bt on br (i8);
explain (costs off) select count(*) from br where id < 50 and i8 = 7000;
select count(*) from br where id < 50 and i8 = 7000;
explain (costs off) select count(*) from br where id < 50 or i8 = 7000;
select count(*) from br where id < 50 or i8 = 7000;
drop index br_bt;

-- deletes and updates
delete from br where id % 3 = 0;
update br set t = 'u' || id where id < 100;
vacuum br;
select count(*) from br where t = 'u10';
select count(*) from br where id = 30;
reindex index br_id;
select count(*) from br where id < 100;
reset enable_seqscan;

-- empty tables, small ranges, TRUNCATE, unlogged
create table be (a int4, t text) with (autovacuum_enabled = off);
create index be_a on be using brin (a, t) with (pages_per_range = 1);
select relname, relpages from pg_class where relname = 'be_a';
set enable_seqscan = off;
select count(*) from be where a = 1;
insert into be values (1, 'x'), (2, null), (null, null);
select count(*) from be where a = 1;
select count(*) from be where t is null;
select count(*) from be where t is not null;
truncate be;
insert into be select i, repeat('y', 300 + i % 3) from generate_series(1, 2000) i;
select count(*) from be where a = 1500;
select brin_summarize_new_values('be_a');
select count(*) from be where a = 1500;
select count(*) from be where t = repeat('y', 302);
create unlogged table bu (a int4) with (autovacuum_enabled = off);
create index bu_a on bu using brin (a);
insert into bu select generate_series(1, 1000);
select count(*) from bu where a = 500;
create temp table bt (a int4);
create index bt_a on bt using brin (a);
insert into bt select generate_series(1, 1000);
select count(*) from bt where a = 500;
reset enable_seqscan;

-- errors
create index on br using brin (id) with (pages_per_range = 0);
create index on br using brin (id) with (pages_per_range = 200000);
create index on br using brin (id) with (fillfactor = 50);
create unique index on br using brin (id);
create index on br using brin (id desc);
create index on br using brin (id) include (t);
select brin_summarize_new_values('br');
select brin_summarize_new_values('br_bad');
create index br_bt2 on br (id);
select brin_summarize_new_values('br_bt2');
select brin_summarize_range('br_id', -1);
select brin_desummarize_range('br_id', -1);
select brin_desummarize_range('br_id', 4294967295);
select brin_summarize_range('br_id', 4294967296);
drop table br, be, bu, bt;

-- P4-5b: bloom and minmax-multi opclasses, opclass options
create table bq_t (a int, b text, c numeric, d inet, e float8);
insert into bq_t select i, 'x'||i, i*1.5, '10.0.0.0'::inet + i, i/3.0 from generate_series(1,5000) i;
create index bq_i1 on bq_t using brin (a int4_bloom_ops(n_distinct_per_range = 100, false_positive_rate = 0.05));
create index bq_i2 on bq_t using brin (a int4_minmax_multi_ops(values_per_range = 16), c numeric_minmax_multi_ops, d inet_minmax_multi_ops, e float8_minmax_multi_ops);
select pg_get_indexdef('bq_i1'::regclass), pg_get_indexdef('bq_i2'::regclass);
create index bq_i3 on bq_t using brin (a int4_bloom_ops(foo = 1));
create index bq_i3 on bq_t using brin (a int4_bloom_ops(n_distinct_per_range = 1, n_distinct_per_range = 2));
create index bq_i3 on bq_t using brin (a int4_minmax_ops(foo = 1));
create index bq_i3 on bq_t using brin (a int4_bloom_ops(false_positive_rate = 'abc'));
create index bq_i3 on bq_t using brin (a int4_minmax_multi_ops(values_per_range = 3.5));
create index bq_i3 on bq_t using brin (a int4_minmax_multi_ops(values_per_range = 8), a int4_bloom_ops) with (pages_per_range=2);
select pg_get_indexdef('bq_i3'::regclass);
select 'x'::pg_brin_bloom_summary;
select 'x'::pg_brin_minmax_multi_summary;
set enable_seqscan=off;
explain (costs off) select * from bq_t where a = 17;
select count(*) from bq_t where a = 17;
select count(*) from bq_t where c between 100 and 200;
select count(*) from bq_t where d = '10.0.1.1';
select count(*) from bq_t where e > 1000;
select count(*) from bq_t where a between 40 and 90 and d > '10.0.0.50';
insert into bq_t select i, 'y', i, '192.168.0.1', 1 from generate_series(1,200) i;
select brin_summarize_new_values('bq_i1'), brin_summarize_new_values('bq_i2');
vacuum bq_t;
select count(*) from bq_t where a = 17;
select count(*) from bq_t where d = '192.168.0.1';
reindex index bq_i2;
select count(*) from bq_t where c between 100 and 200;
drop table bq_t;
