-- P2-4b: index scans. Plans (EXPLAIN with and without costs) and results
-- of btree index scans, index-only scans and bitmap scans chosen by cost,
-- against a stock server. Tables are only VACUUMed (no ANALYZE, autovacuum
-- off), so both servers estimate without statistics.

create table ix (a int4, b int4, c text, d int8, e bool, f int4)
  with (autovacuum_enabled = off);
insert into ix select i, case when i % 17 = 0 then null else i % 100 end,
  'v' || (i % 300), i * 3, i % 3 = 0, i % 1000
  from generate_series(1, 5000) i;
create index ix_a on ix (a);
create index ix_ba on ix (b, a);
create index ix_c on ix (c);
create index ix_d on ix (d desc nulls last);
create index ix_eb on ix (e, b);
create index ix_part on ix (f) where b < 10;
create unique index ix_uf on ix (a, f);
vacuum ix;
select relname, relpages, reltuples, relallvisible from pg_class
  where relname like 'ix%' order by relname;
-- equality, ranges, IN
explain (costs off) select * from ix where a = 42;
select * from ix where a = 42;
explain select * from ix where a = 42;
explain (costs off) select * from ix where a < 10;
select * from ix where a < 10;
explain (costs off) select a from ix where a between 100 and 110;
select a from ix where a between 100 and 110;
explain select a from ix where a between 100 and 110;
explain (costs off) select * from ix where a in (5, 7, 3, 7);
select * from ix where a in (5, 7, 3, 7);
explain (costs off) select * from ix where a = any ('{9,8,null}'::int4[]);
select * from ix where a = any ('{9,8,null}'::int4[]);
explain (costs off) select a from ix where a = any ('{}'::int4[]);
select a from ix where a = any ('{}'::int4[]);
select a from ix where a = null;
explain (costs off) select * from ix where 4999 < a;
select * from ix where 4999 < a;
-- cross-type keys
explain (costs off) select a from ix where a < 3::int8;
select a from ix where a < 3::int8;
select a from ix where a = 4::int2;
select a, d from ix where d = 30 and a = 10::int8;
select a from ix where a in (1::int8, 2::int8);
-- multicolumn, NULLs
explain (costs off) select a, b from ix where b = 5 and a < 300;
select a, b from ix where b = 5 and a < 300;
explain (costs off) select a, b from ix where b is null and a < 100;
select a, b from ix where b is null and a < 100;
explain (costs off) select count(*) from ix where b is not null;
select count(*) from ix where b is not null;
select a, b from ix where b in (3, 4) and a in (103, 104, 203, 204, 5);
select a, b from ix where b = any ('{7,6}') and a > 4900 order by b, a;
-- ORDER BY and LIMIT through the index
explain (costs off) select * from ix order by a limit 3;
select * from ix order by a limit 3;
explain select * from ix order by a limit 3;
explain (costs off) select * from ix order by a desc limit 3;
select * from ix order by a desc limit 3;
explain (costs off) select a from ix where a > 10 order by a limit 5 offset 2;
select a from ix where a > 10 order by a limit 5 offset 2;
explain (costs off) select a, d from ix order by d limit 4;
select a, d from ix order by d limit 4;
explain (costs off) select a, d from ix order by d desc limit 4;
select a, d from ix order by d desc limit 4;
explain (costs off) select a, d from ix order by d desc nulls first limit 4;
explain (costs off) select b, a from ix where b = 3 order by a limit 4;
select b, a from ix where b = 3 order by a limit 4;
explain (costs off) select b, a from ix where b = 3 order by a desc limit 4;
select b, a from ix where b = 3 order by a desc limit 4;
explain (costs off) select b, a from ix where b < 3 order by b desc, a desc limit 4;
select b, a from ix where b < 3 order by b desc, a desc limit 4;
explain (costs off) select a from ix where a in (40, 20, 30) order by a desc;
select a from ix where a in (40, 20, 30) order by a desc;
explain (costs off) select a from ix order by a;
explain (costs off) select * from ix order by c limit 2;
select * from ix order by c limit 2;
-- boolean column
explain (costs off) select e, b from ix where e order by b limit 3;
select e, b from ix where e order by b limit 3;
explain (costs off) select e, b from ix where not e order by b desc limit 3;
select e, b from ix where not e order by b desc limit 3;
explain (costs off) select e, b from ix where e is true and b = 4 limit 3;
-- index-only scans
explain (costs off) select a from ix where a < 100;
explain (costs off) select count(*) from ix;
select count(*) from ix;
explain (costs off) select b, a from ix where b = 9;
select b, a from ix where b = 9;
-- partial index
explain (costs off) select f from ix where b < 10 and f = 7;
select f from ix where b < 10 and f = 7;
explain (costs off) select * from ix where b < 10 and f = 7;
explain (costs off) select * from ix where b = 9 and f = 7;
select * from ix where b = 9 and f = 7;
explain (costs off) select * from ix where b < 11 and f = 7;
-- bitmap AND / OR
explain (costs off) select * from ix where a = 5 or a = 9 or b = 3;
select * from ix where a = 5 or a = 9 or b = 3;
explain (costs off) select * from ix where (a < 3 or c = 'v7') and b < 50;
select * from ix where (a < 3 or c = 'v7') and b < 50;
explain (costs off) select * from ix where c = 'v8' and b = 8;
select * from ix where c = 'v8' and b = 8;
explain select * from ix where c = 'v8' and b = 8;
explain (costs off) select count(*) from ix where a < 1000 and d < 300;
select count(*) from ix where a < 1000 and d < 300;
-- enable_* settings
set enable_indexscan = off;
explain (costs off) select * from ix where a = 42;
explain (costs off) select * from ix order by a limit 3;
set enable_bitmapscan = off;
explain (costs off) select * from ix where a = 42;
select * from ix where a = 42;
reset enable_indexscan;
set enable_indexonlyscan = off;
explain (costs off) select a from ix where a < 5;
select a from ix where a < 5;
reset enable_indexonlyscan;
reset enable_bitmapscan;
set enable_seqscan = off;
explain (costs off) select * from ix where e;
reset enable_seqscan;
-- writes are seen by index scans
begin;
insert into ix values (-1, 5, 'new', -3, true, 1);
update ix set a = -2 where a = 7;
delete from ix where a = 8;
select a, b, c from ix where a < 10 order by a;
explain (costs off) update ix set c = 'x' where a = 11;
update ix set c = 'x' where a = 11 returning a, c;
explain (costs off) delete from ix where a = 12;
delete from ix where a = 12 returning a;
select a, c from ix where a between 10 and 13;
rollback;
select a, c from ix where a between 10 and 13;
-- joins and subqueries over index scans
select x.a, y.b from ix x, ix y where x.a = 3 and y.a = 4;
select a, (select count(*) from ix y where y.a = x.a + 1) from ix x where a < 4;
explain (costs off) select a from ix where a = (select 5);
select a from ix where a = (select 5);
-- expression index
create index ix_lower on ix (lower(c));
explain (costs off) select a, c from ix where lower(c) = 'v12' and a < 100;
select a, c from ix where lower(c) = 'v12' and a < 100;
drop index ix_lower;
-- small never-vacuumed table
create table ixs (i int, t text) with (autovacuum_enabled = off);
create unique index ixs_i on ixs (i);
insert into ixs values (1, 'one'), (2, 'two'), (3, 'three');
explain (costs off) select * from ixs where i = 2;
explain select * from ixs where i = 2;
select * from ixs where i = 2;
drop table ixs;
drop table ix;
