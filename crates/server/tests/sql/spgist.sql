-- P4-4: SP-GiST indexes. Builds and inserts (picksplit, moved leaf chains,
-- added nodes, split tuples, allTheSame tuples, long values), index,
-- index-only, bitmap and ordered distance scans, NULLs, quad_point_ops,
-- kd_point_ops, text_ops, box_ops and poly_ops, VACUUM, REINDEX, TRUNCATE,
-- temp and unlogged tables, plans with and without costs, and stock's
-- errors. Tables are only VACUUMed (no ANALYZE): both servers estimate
-- without statistics. Polygons have their own table (the heaps must be
-- stock's page for page). Page counts and costs are shown only for the
-- builds: stock picks a random node of an allTheSame inner tuple.

create table sp (id int4, p point, t text, b box) with (autovacuum_enabled = off);
insert into sp select i, point(i % 97, (i * 31) % 89),
    'w' || (i % 300) || repeat('x', i % 7), box(point(i % 50, i % 40), point(i % 50 + i % 5, i % 40 + 3))
  from generate_series(1, 3000) i
  union all select 3001, null, null, null;
create table spg (id int4, g polygon) with (autovacuum_enabled = off);
insert into spg select i, polygon(box(point(i % 60, i % 30), point(i % 60 + 2, i % 30 + i % 4)))
  from generate_series(1, 3000) i
  union all select 3001, null;
create index sp_quad on sp using spgist (p);
create index sp_kd on sp using spgist (p kd_point_ops);
create index sp_text on sp using spgist (t);
create index sp_box on sp using spgist (b);
create index sp_poly on spg using spgist (g);
vacuum sp, spg;
select relname, relpages, reltuples from pg_class where relname ~ '^sp(g?$|_)' order by 1;
\d sp

-- plans with costs
explain select * from sp where p <@ box '(10,10),(20,20)';
explain select * from sp where t = 'w17';
explain select * from sp where b && box '(10,10),(12,12)';
explain select * from sp order by p <-> '(1,1)' limit 3;
explain select * from spg where g && polygon '((10,10),(12,12),(14,10))';

-- inserts after the build: picksplits, moved leafs, new nodes and prefix splits
insert into sp select i, point(i % 13 + 0.5, i % 7 + 0.25), 'wx' || i, box(point(1, 1), point(2, 2))
  from generate_series(3002, 4500) i;
insert into spg select i, polygon(box(point(i % 3, 0), point(i % 3 + 1, 1)))
  from generate_series(3002, 4500) i;
insert into sp select 5000 + i, point(42, 42), 'same', box(point(5, 5), point(6, 6))
  from generate_series(1, 400) i;
insert into sp values (6001, '(nan, 1)', 'abcdefg', null);
insert into sp values (6000, '(1e6, -1e6)', 'a', null), (6002, null, '', null),
  (6003, null, repeat('long', 2000), null);
insert into sp select 7000 + i, null, repeat('q', i) || 'end' from generate_series(1, 300) i;
select relname, relpages from pg_class where relname ~ '^sp(g?$|_)' order by 1;

-- point scans, both opclasses
set enable_seqscan = off;
explain (costs off) select count(*) from sp where p <@ box '(10,10),(20,20)';
select count(*) from sp where p <@ box '(10,10),(20,20)';
select count(*) from sp where box '(10,10),(20,20)' @> p;
select count(*) from sp where p << '(5, 5)';
select count(*) from sp where p >> '(90, 5)';
select count(*) from sp where p <<| '(5, 3)';
select count(*) from sp where p |>> '(5, 80)';
select count(*) from sp where p ~= '(42, 42)';
select count(*) from sp where p is null;
select count(*) from sp where p is not null;
select id from sp where p ~= '(1e6, -1e6)';
set enable_bitmapscan = off;
explain (costs off) select p from sp where p <@ box '(0,0),(3,3)' order by p <-> '(1,1)';
select count(*), sum(p <-> '(1,1)') from sp where p <@ box '(0,0),(3,3)';
explain (costs off) select p, p <-> '(30,30)' from sp order by p <-> '(30,30)' limit 5;
select p, p <-> '(30,30)' from sp order by p <-> '(30,30)' limit 5;
select p <-> '(0,0)' d from sp where p is not null order by p <-> '(0,0)' limit 8;
select p <-> '(50,50)' from sp where p >> '(60,0)' order by p <-> '(50,50)' limit 3;
drop index sp_quad;
explain (costs off) select count(*) from sp where p <@ box '(10,10),(20,20)';
select count(*) from sp where p <@ box '(10,10),(20,20)';
select count(*) from sp where p << '(5, 5)';
select count(*) from sp where p ~= '(42, 42)';
select count(*) from sp where p is null;
select p, p <-> '(30,30)' from sp order by p <-> '(30,30)' limit 5;
select p <-> '(50,50)' from sp where p >> '(60,0)' order by p <-> '(50,50)' limit 3;
reset enable_bitmapscan;
explain (costs off) select count(*) from sp where p << '(5, 5)';

-- text_ops
explain (costs off) select count(*) from sp where t = 'w17';
select id from sp where t = 'w17' order by 1;
select count(*) from sp where t = 'same';
select count(*) from sp where t = '';
select count(*) from sp where t = repeat('long', 2000);
select count(*) from sp where t < 'w1';
select count(*) from sp where t <= 'w100';
select count(*) from sp where t > 'wx4';
select count(*) from sp where t >= 'w99xxxxx';
select count(*) from sp where t ~<~ 'w2';
select count(*) from sp where t ~>~ 'w2';
select count(*) from sp where t ^@ 'w29';
select count(*) from sp where t ^@ 'qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq';
select count(*) from sp where t ^@ '';
select count(*) from sp where t is null;
set enable_bitmapscan = off;
explain (costs off) select t from sp where t ^@ 'w29x';
select t from sp where t ^@ 'w29x' order by 1;
select t from sp where t = 'abcdefg';
select length(t) from sp where t ^@ 'qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq' order by 1 limit 3;
reset enable_bitmapscan;

-- box_ops and poly_ops
explain (costs off) select count(*) from sp where b && box '(10,10),(12,12)';
select count(*) from sp where b && box '(10,10),(12,12)';
select count(*) from sp where b @> box '(10,10),(10.5,10.5)';
select count(*) from sp where b <@ box '(0,0),(10,10)';
select count(*) from sp where b ~= box '(5,5),(6,6)';
select count(*) from sp where b << box '(3,0),(4,1)';
select count(*) from sp where b &< box '(3,0),(4,1)';
select count(*) from sp where b >> box '(40,0),(41,1)';
select count(*) from sp where b &> box '(40,0),(41,1)';
select count(*) from sp where b <<| box '(0,3),(1,4)';
select count(*) from sp where b &<| box '(0,3),(1,4)';
select count(*) from sp where b |>> box '(0,35),(1,36)';
select count(*) from sp where b |&> box '(0,35),(1,36)';
select count(*) from sp where b is null;
set enable_bitmapscan = off;
explain (costs off) select b, b <-> point '(25,25)' from sp order by b <-> point '(25,25)' limit 4;
select b, b <-> point '(25,25)' from sp order by b <-> point '(25,25)' limit 4;
reset enable_bitmapscan;
explain (costs off) select count(*) from spg where g && polygon '((10,10),(12,12),(14,10))';
select count(*) from spg where g && polygon '((10,10),(12,12),(14,10))';
select count(*) from spg where g @> polygon '((10,10),(10.5,10.5),(10.5,10))';
select count(*) from spg where g <@ polygon '((0,0),(0,20),(20,20),(20,0))';
select count(*) from spg where g ~= polygon '((0,0),(0,1),(1,1),(1,0))';
select count(*) from spg where g << polygon '((3,0),(4,1),(4,0))';
select count(*) from spg where g |>> polygon '((0,25),(1,26),(1,25))';
set enable_bitmapscan = off;
explain (costs off) select g <-> point '(25,25)' from spg order by g <-> point '(25,25)' limit 4;
select g <-> point '(25,25)' from spg order by g <-> point '(25,25)' limit 4;
reset enable_bitmapscan;
reset enable_seqscan;

-- REINDEX, fillfactor
alter index sp_text set (fillfactor = 50);
reindex index sp_text;
reindex table sp;
set enable_seqscan = off;
select count(*) from sp where t ^@ 'w2';
select count(*) from sp where p <@ box '(10,10),(20,20)';
reset enable_seqscan;

-- VACUUM: dead leaf tuples, chains, redirects and placeholders
delete from sp where id % 3 = 0;
delete from spg where id % 3 = 0;
delete from sp where id between 5000 and 5300;
vacuum sp, spg;
set enable_seqscan = off;
select count(*) from sp where p <@ box '(10,10),(20,20)';
select count(*) from sp where p ~= '(42, 42)';
select count(*) from sp where t ^@ 'w2';
select count(*) from sp where t = 'same';
select count(*) from sp where b && box '(10,10),(12,12)';
select count(*) from spg where g && polygon '((10,10),(12,12),(14,10))';
reset enable_seqscan;
insert into sp select i, point(i % 11, i % 17), 'after' || i from generate_series(8000, 9000) i;
delete from sp where id >= 8000;
vacuum sp;
set enable_seqscan = off;
select count(*) from sp where p <@ box '(5,5),(10,10)';
select count(*) from sp where t ^@ 'after';
reset enable_seqscan;

-- TRUNCATE
truncate sp;
insert into sp values (1, '(1,1)', 'one', '(1,1),(2,2)');
set enable_seqscan = off;
select id from sp where p ~= '(1,1)';
select id from sp where t = 'one';
select id from sp where b && box '(0,0),(1.5,1.5)';
reset enable_seqscan;

-- temp and unlogged tables
create temp table spt (p point);
insert into spt select point(i, i) from generate_series(1, 500) i;
create index on spt using spgist (p);
set enable_seqscan = off;
select count(*) from spt where p <@ box '(0,0),(100,100)';
reset enable_seqscan;
create unlogged table spu (t text);
create index spu_t on spu using spgist (t);
insert into spu select 'u' || i from generate_series(1, 200) i;
set enable_seqscan = off;
select count(*) from spu where t ^@ 'u1';
reset enable_seqscan;

-- errors
create index on sp using spgist (p) with (fillfactor = 9);
create index on sp using spgist (p) with (fillfactor = 101);
create index on sp using spgist (p) with (foo = 1);
create unique index on sp using spgist (p);
create index on sp using spgist (p, t);
create index on sp using spgist (p desc);
create index on sp using spgist (p nulls first);
create index on sp using spgist (id);
create index on sp using spgist (p) include (id);
\d sp
drop table sp, spg, spt, spu;
