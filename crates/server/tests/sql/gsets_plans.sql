-- P1-269: grouping sets over presorted inputs (constant keys redundant),
-- GROUPING() arguments' own SubPlans, group input columns in target list
-- order, SRF keys over a ProjectSet, window arguments over aggregates.
create table gp (a int primary key, b int, c int);
insert into gp select g, g % 10, g % 7 from generate_series(1, 1000) g;
create table gq (x int, y int);
insert into gq select g % 50, g from generate_series(1, 500) g;
create index gq_x on gq (x);
analyze gp;
analyze gq;
set enable_hashagg = false;
-- a WHERE constant makes the first rollup's key redundant: no Sort
explain (costs off) select a, b from gp where a = 1 group by grouping sets (a, b) order by 1, 2;
select a, b from gp where a = 1 group by grouping sets (a, b) order by 1, 2;
explain (costs off) select p.a, q.y from gp p, gq q where p.a = 1 and q.x = p.b
  group by grouping sets (p.a, q.y) order by 1, 2;
-- an index scan supplies the rollup's order
set enable_seqscan = false;
explain (costs off) select a, b, count(*) from gp group by grouping sets (a, b, ()) order by a, b;
reset enable_seqscan;
-- with indexscans off, the disabled presorted path loses
set enable_indexscan = false;
explain (costs off) select a, count(*) from gp group by grouping sets (a, b);
reset enable_indexscan;
reset enable_hashagg;
-- GROUPING() keeps its arguments' SubPlans; it makes an Agg, not a Group
explain (verbose, costs off) select grouping((select g.b)) from gp g group by (select g.b);
explain (verbose, costs off) select (select grouping(ss.x)) from gp i
  cross join lateral (select (select i.b) as x) ss group by ss.x;
select grouping((select g.b)) from gp g group by (select g.b) limit 1;
-- the input's group key columns follow the target list
explain (verbose, costs off) select grouping((select g.c from gq h where h.y = g.a)),
    (select g.c from gq h where h.y = g.a) as s
  from gp g group by grouping sets (b, s) order by 2 nulls first;
-- SRF keys over a ProjectSet, the Agg under it returns the SRFs' inputs first
explain (verbose, costs off) select generate_series(1, a) as g, a + b as ab
  from (values (1, 1), (2, 2)) as t (a, b) group by rollup (a, ab) order by 1, 2;
select generate_series(1, a) as g, a + b as ab
  from (values (1, 1), (2, 2)) as t (a, b) group by rollup (a, ab) order by 1, 2;
explain (verbose, costs off) select generate_series(1, a) as g
  from (values (1, 1), (2, 2)) as t (a, b) group by rollup (g);
-- a window function's arguments read the aggregates as child columns
explain (costs off) select b, c, sum(a), sum(sum(a)) over (order by b, c) as rs
  from gp group by cube (b, c) order by rs, b, c;
explain (verbose, costs off) select b, sum(sum(a) + 1) over (order by b) from gp group by b;
