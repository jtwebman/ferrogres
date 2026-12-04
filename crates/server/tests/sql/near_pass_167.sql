-- a subquery scan whose subquery has resjunk columns is removed under a
-- parent that takes a physical tlist (setrefs.c trivial_subqueryscan)
create table np167_g(p point);
create index np167_g_p on np167_g using gist (p);
create index np167_g_m on np167_g using gist (circle(p, 1), p);
insert into np167_g select point(i * 0.05, i * 0.05) from generate_series(0, 1000) i;
vacuum analyze np167_g;
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off)
select p from
  (values (box(point(0,0), point(0.5,0.5))),
          (box(point(0.8,0.8), point(1.0,1.0)))) as v(bb)
cross join lateral
  (select p from np167_g where p <@ bb order by p <-> bb[0] limit 2) ss;
explain (verbose, costs off)
select p from
  (values (box(point(0,0), point(0.5,0.5))),
          (box(point(0.8,0.8), point(1.0,1.0)))) as v(bb)
cross join lateral
  (select p from np167_g where p <@ bb order by p <-> bb[0] limit 2) ss;
select p from
  (values (box(point(0,0), point(0.5,0.5))),
          (box(point(0.8,0.8), point(1.0,1.0)))) as v(bb)
cross join lateral
  (select p from np167_g where p <@ bb order by p <-> bb[0] limit 2) ss;
-- an index-only scan's index expression prints parenthesized
explain (verbose, costs off)
select p from np167_g where circle(p, 1) @> circle(point(0,0), 0.95);
explain (verbose, costs off)
select p from np167_g order by circle(p, 1) <-> point(0,0) limit 1;
reset enable_seqscan;
reset enable_bitmapscan;
drop table np167_g;
-- the final target over a Sort keeps its own Result
create table np167_t(a int, b int, c int);
insert into np167_t select i, i % 10, i % 7 from generate_series(1, 100) i;
analyze np167_t;
create temp sequence np167_seq;
explain (verbose, costs off)
select a, b, nextval('np167_seq') from np167_t order by c limit 3;
select a, b, nextval('np167_seq') from np167_t order by c, a limit 3;
-- ... but over a grouping that's already ordered, it's the Agg's own
create index np167_t_b on np167_t(b, a);
set enable_seqscan = off;
explain (verbose, costs off)
select sum(a) as s1, sum(a) + random() * 0 as s2 from np167_t group by b order by b limit 3;
select sum(a) as s1, sum(a) + random() * 0 as s2 from np167_t group by b order by b limit 3;
reset enable_seqscan;
drop table np167_t;
