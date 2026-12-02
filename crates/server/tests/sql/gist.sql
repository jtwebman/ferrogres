-- P4-2: GiST indexes. Builds, plans (with and without costs) and results
-- of index, bitmap and distance-ordered (KNN) scans for point, box,
-- polygon, circle and range opclasses, against a stock server. Tables
-- are only VACUUMed (no ANALYZE): both servers estimate without
-- statistics.

create table gp (id int4, p point, b box, r int4range) with (autovacuum_enabled = off);
insert into gp select i,
  case when i % 101 = 0 then null else point((i * 37) % 1000, (i * 91) % 1000) end,
  box(point((i * 13) % 1000, (i * 7) % 1000), point((i * 13) % 1000 + i % 20, (i * 7) % 1000 + i % 30)),
  case when i % 211 = 0 then 'empty'::int4range
       when i % 203 = 0 then null
       when i % 401 = 0 then int4range(null, i)
       else int4range((i * 17) % 5000, (i * 17) % 5000 + i % 50 + 1) end
  from generate_series(1, 5000) i;
create index gp_p on gp using gist (p);
create index gp_r on gp using gist (r);
create index gp_b on gp using gist (b);
vacuum gp;
select relname, relpages, reltuples from pg_class where relname in ('gp', 'gp_p', 'gp_r') order by 1;
select relname, relpages from pg_class where relname in ('gp_p', 'gp_r') order by 1;
\d gp

-- points
explain (costs off) select id from gp where p <@ box '((100,100),(300,300))';
explain select id from gp where p <@ box '((100,100),(300,300))';
select count(*) from gp where p <@ box '((100,100),(300,300))';
select count(*) from gp where p << point(100, 0);
select count(*) from gp where p >> point(900, 0);
select count(*) from gp where p <^ point(0, 50);
select count(*) from gp where p >^ point(0, 950);
select count(*) from gp where p ~= point(37, 91);
select count(*) from gp where p <@ polygon '((0,0),(500,0),(0,500))';
select count(*) from gp where p <@ circle '<(500,500),100>';
select count(*) from gp where p is null;
select count(*) from gp where p is not null;
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select id from gp where p <@ box '((100,100),(300,300))';
select id from gp where p <@ box '((100,100),(150,150))';
select id from gp where p <@ circle '<(500,500),30>';
explain (costs off) select p from gp where p <@ box '((100,100),(150,150))';
select p from gp where p <@ box '((100,100),(150,150))';
explain (costs off) select id from gp where p is null;
select id from gp where p is null;
-- KNN
explain (costs off) select id, p <-> point(500, 500) from gp order by p <-> point(500, 500) limit 10;
explain select id, p <-> point(500, 500) from gp order by p <-> point(500, 500) limit 10;
select id, p <-> point(500, 500) from gp order by p <-> point(500, 500) limit 10;
select id, p from gp order by p <-> point(0, 0) limit 15;
explain (costs off) select id from gp where p <@ box '((0,0),(500,500))' order by p <-> point(250, 250) limit 5;
select id from gp where p <@ box '((0,0),(500,500))' order by p <-> point(250, 250) limit 5;
select id, p <-> point(1000, 1000) as d from gp order by point(1000, 1000) <-> p limit 5;
reset enable_bitmapscan;

-- ranges
explain (costs off) select id from gp where r && int4range(100, 200);
explain select id from gp where r && int4range(100, 200);
select count(*) from gp where r && int4range(100, 200);
select count(*) from gp where r @> 2500;
select count(*) from gp where r @> int4range(10, 12);
select count(*) from gp where r <@ int4range(0, 1000);
select count(*) from gp where r = 'empty';
select count(*) from gp where r << int4range(100, 200);
select count(*) from gp where r >> int4range(4900, 5000);
select count(*) from gp where r &< int4range(100, 200);
select count(*) from gp where r &> int4range(4900, 5000);
select count(*) from gp where r -|- int4range(100, 200);
select count(*) from gp where r = int4range(17, 35);
select count(*) from gp where r is null;
set enable_bitmapscan = off;
explain (costs off) select id from gp where r && int4range(100, 140);
select id from gp where r && int4range(100, 140);
select id, r from gp where r <@ int4range(1000, 1030);
reset enable_bitmapscan;

-- boxes
explain (costs off) select id from gp where b && box '((10,10),(50,50))';
select count(*) from gp where b && box '((10,10),(50,50))';
select count(*) from gp where b @> box '((101,101),(102,102))';
select count(*) from gp where b <@ box '((0,0),(100,100))';
select count(*) from gp where b << box '((50,0),(60,1))';
select count(*) from gp where b &<| box '((0,30),(1,31))';
select count(*) from gp where b ~= box '((13,7),(14,8))';
set enable_bitmapscan = off;
explain (costs off) select id from gp order by b <-> point(300, 300) limit 3;
select id, b <-> point(300, 300) from gp order by b <-> point(300, 300) limit 3;
reset enable_bitmapscan;

-- rows added after the build go through inserts and splits
insert into gp select i,
  point((i * 53) % 1200, (i * 29) % 900),
  box(point(i % 700, i % 300), point(i % 700 + 5, i % 300 + 5)),
  int4range(i % 3000, i % 3000 + 10)
  from generate_series(5001, 9000) i;
select count(*) from gp where p <@ box '((100,100),(300,300))';
select count(*) from gp where r && int4range(100, 200);
select count(*) from gp where b && box '((10,10),(50,50))';
set enable_bitmapscan = off;
select id, p <-> point(600, 600) from gp order by p <-> point(600, 600) limit 10;
reset enable_bitmapscan;
reset enable_seqscan;

-- multi-column and INCLUDE
create index gp_pr on gp using gist (p, r) include (id);
set enable_seqscan = off;
explain (costs off) select id from gp where p <@ box '((0,0),(200,200))' and r && int4range(0, 1000);
select count(*) from gp where p <@ box '((0,0),(200,200))' and r && int4range(0, 1000);
reset enable_seqscan;
drop index gp_pr;

-- expression columns
create index gp_ec on gp using gist (circle(p, 1), r);
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select id from gp where circle(p, 1) @> circle(point(0, 0), 0.5);
select count(*) from gp where circle(p, 1) && circle(point(10, 10), 2);
explain (costs off) select p from gp order by circle(p, 1) <-> point(0, 0) limit 1;
select p from gp order by circle(p, 1) <-> point(0, 0) limit 1;
reset enable_seqscan;
reset enable_bitmapscan;
drop index gp_ec;

-- polygons and circles
create table gq (id int4, pg polygon, c circle) with (autovacuum_enabled = off);
insert into gq select i,
  polygon(box(point(i % 100, i % 37), point(i % 100 + 3, i % 37 + 4))),
  circle(point((i * 7) % 100, (i * 3) % 100), i % 5 + i * 0.0001)
  from generate_series(1, 2000) i;
create index gq_pg on gq using gist (pg);
create index gq_c on gq using gist (c);
vacuum gq;
explain (costs off) select id from gq where pg && polygon '((10,10),(20,10),(15,20))';
select count(*) from gq where pg && polygon '((10,10),(20,10),(15,20))';
select count(*) from gq where pg @> polygon '((50,20),(51,20),(51,21))';
select count(*) from gq where c && circle '<(50,50),5>';
select count(*) from gq where c <@ circle '<(50,50),20>';
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select id from gq order by c <-> point(50, 50) limit 5;
select id, c <-> point(-50, -40) from gq order by c <-> point(-50, -40) limit 5;

select id, pg <-> point(0, 0) from gq order by pg <-> point(0, 0) limit 5;
reset enable_seqscan;
reset enable_bitmapscan;

-- inet_ops
create table gi (id int4, a inet) with (autovacuum_enabled = off);
insert into gi select i,
  case when i % 5 = 0 then ('10.' || (i % 7) || '.' || (i % 256) || '.0/24')::inet
       when i % 5 = 1 then ('10.' || (i % 7) || '.' || (i % 256) || '.' || (i % 251))::inet
       when i % 5 = 2 then ('192.168.' || (i % 13) || '.' || (i % 256))::inet
       when i % 5 = 3 then ('2001:db8:' || to_hex(i % 97) || '::' || to_hex(i))::inet
       else null end
  from generate_series(1, 3000) i;
create index gi_a on gi using gist (a inet_ops);
vacuum gi;
explain (costs off) select id from gi where a << '10.1.0.0/16';
explain select id from gi where a << '10.1.0.0/16';
select count(*) from gi where a << '10.1.0.0/16';
select count(*) from gi where a <<= '10.1.0.0/16';
select count(*) from gi where a >> '10.2.30.7';
select count(*) from gi where a >>= '10.2.30.0/24';
select count(*) from gi where a && '192.168.0.0/20';
select count(*) from gi where a = '192.168.3.200';
select count(*) from gi where a <> '192.168.3.200';
select count(*) from gi where a < '10.3.0.0';
select count(*) from gi where a <= '10.3.0.0';
select count(*) from gi where a > '192.168.10.0';
select count(*) from gi where a >= '2001:db8::';
select count(*) from gi where a << '2001:db8::/32';
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select a from gi where a << '10.1.20.0/24';
select a from gi where a << '10.1.20.0/24';
select id, a from gi where a >>= '10.4.4.4' order by id;
reset enable_seqscan;
reset enable_bitmapscan;

-- tsvector_ops and tsquery_ops
create table gt (id int4, v tsvector, q tsquery) with (autovacuum_enabled = off);
insert into gt select i,
  to_tsvector('simple', 'w' || (i % 100) || ' x' || (i % 7) || ' y' || i || ' z' || (i % 13)),
  ('w' || (i % 50) || case when i % 3 = 0 then ' & x' || (i % 7) else '' end)::tsquery
  from generate_series(1, 3000) i;
create index gt_v on gt using gist (v);
create index gt_q on gt using gist (q);
vacuum gt;
explain (costs off) select id from gt where v @@ 'w5 & x3';
select count(*) from gt where v @@ 'w5 & x3';
select count(*) from gt where v @@ 'w5 | z1';
select count(*) from gt where v @@ '!w5';
select count(*) from gt where v @@ 'w1:*';
select count(*) from gt where v @@ 'y1000';
select count(*) from gt where q @> 'w5';
select count(*) from gt where q <@ 'w5 & x2';
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select id from gt where v @@ 'y1234';
select id from gt where v @@ 'y1234 | y999' order by id;
select id from gt where q @> 'w7 & x0' order by id;
reset enable_seqscan;
reset enable_bitmapscan;
insert into gt select i, to_tsvector('simple', 'n' || i), 'n1'::tsquery from generate_series(1, 2000) i;
select count(*) from gt where v @@ 'n15';
create index gt_v2 on gt using gist (v tsvector_ops (siglen = 16));
create index gt_v3 on gt using gist (v tsvector_ops (siglen = 0));
create index gt_v3 on gt using gist (v tsvector_ops (siglen = 2048));
create index gt_v3 on gt using gist (v tsvector_ops (foo = 1));
create index gt_v3 on gt using gist (q tsquery_ops (siglen = 1));
select pg_get_indexdef('gt_v2'::regclass);
select attname, attoptions from pg_attribute where attrelid = 'gt_v2'::regclass;
drop index gt_v, gt_q;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*) from gt where v @@ 'w5 & x3';
select id from gt where v @@ 'y1234 | n77' order by id;
reset enable_seqscan;
reset enable_bitmapscan;
drop table gi, gt;

-- pg_trgm's gist_trgm_ops
create extension pg_trgm;
create table gw (id int4, t text) with (autovacuum_enabled = off);
insert into gw select i, 'word' || (i % 300) || ' other' || (i % 17) || ' x' || md5(i::text)
  from generate_series(1, 3000) i;
create index gw_t on gw using gist (t gist_trgm_ops);
vacuum gw;
explain (costs off) select id from gw where t % 'word12 other3';
select count(*) from gw where t % 'word12 other3';
select count(*) from gw where t like '%rd12 oth%';
select count(*) from gw where t ilike '%RD12 OTH%';
select count(*) from gw where t = 'word1 other1 xc4ca4238a0b923820dcc509a6f75849b';
select count(*) from gw where 'word12' <% t;
select count(*) from gw where 'word12' <<% t;
select count(*) from gw where t ~ 'word2[0-9] ';
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select id, t <-> 'word77 other7' as d from gw order by t <-> 'word77 other7' limit 5;
select id, t <-> 'word77 other7' as d from gw order by t <-> 'word77 other7', id limit 5;
select t <-> 'word77 other7' as d from gw order by t <-> 'word77 other7' limit 5;
select id from gw where t like '%word299 other%' order by id;
reset enable_seqscan;
reset enable_bitmapscan;
create index gw_t2 on gw using gist (t gist_trgm_ops (siglen = 64));
select pg_get_indexdef('gw_t2'::regclass);
drop index gw_t;
set enable_seqscan = off;
select count(*) from gw where t % 'word12 other3';
select count(*) from gw where t like '%rd12 oth%';
reset enable_seqscan;
drop table gw;
drop extension pg_trgm;

-- what GiST can't do, and options
create unique index on gp using gist (p);
create index on gp using gist (p desc);
create index on gp using gist (p nulls first);
create index on gp using gist (p) with (buffering = invalid_value);
create index on gp using gist (p) with (fillfactor = 5);
create index gp_p2 on gp using gist (p) with (buffering = on, fillfactor = 50);
create index gp_p3 on gp using gist (p) with (buffering = off);
create index gp_r2 on gp using gist (r) with (fillfactor = 60);
select relname, reloptions from pg_class where relname in ('gp_p2', 'gp_p3', 'gp_r2') order by 1;
select relpages, reltuples from pg_class where relname = 'gp_r2';
reindex index gp_r2;
select relpages, reltuples from pg_class where relname = 'gp_r2';
truncate gp;
select count(*) from gp where p <@ box '((0,0),(10,10))';
insert into gp values (1, point(1, 1), box(point(0,0), point(1,1)), int4range(1, 2));
set enable_seqscan = off;
select id from gp where p <@ box '((0,0),(10,10))';
reset enable_seqscan;
drop table gp, gq;
