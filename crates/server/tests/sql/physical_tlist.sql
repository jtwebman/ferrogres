create table few(id int, dataa text, datab text);
create table pt1(a int, b int, c int);
create table pt2(a int, b int, c int);
create index on pt2(a);
create table ptd(a int, b int, c int);
alter table ptd drop column b;
insert into pt1 select i, i % 3, i % 5 from generate_series(1, 20) i;
insert into pt2 select i, i % 4, i % 2 from generate_series(1, 20) i;
analyze pt1;
analyze pt2;
-- physical tlist under ProjectSet, Agg, joins
explain (verbose, costs off) select 'foo' as f, generate_series(1,2) as g from few order by 1;
explain (verbose, costs off) select a+1, generate_series(1, a) from pt1;
explain (verbose, costs off) select count(*) from pt1;
explain (verbose, costs off) select a, sum(b) from pt1 group by a;
explain (verbose, costs off) select distinct a from pt1;
explain (verbose, costs off) select count(*) from pt1 where a > 0;
explain (verbose, costs off) select (select count(*) from pt2 where pt2.b = pt1.a) from pt1;
set enable_mergejoin = off;
explain (verbose, costs off) select pt1.a from pt1 join pt2 on pt1.a = pt2.b;
explain (verbose, costs off) select pt1.a from pt1 left join pt2 on pt1.a = pt2.b;
set enable_hashjoin = off;
explain (verbose, costs off) select pt1.a from pt1 join pt2 on pt1.a = pt2.b;
reset enable_hashjoin;
reset enable_mergejoin;
explain (verbose, costs off) select * from (values (1,2),(3,4)) v(x,y), pt1 where pt1.a = v.x;
explain (verbose, costs off) select count(*) from (values (1,2),(3,4)) v(x,y);
explain (verbose, costs off) select count(*) from rows from (generate_series(1,2), generate_series(3,4)) f(a,b);
explain (verbose, costs off) with w as materialized (select 1 x, 2 y) select count(*) from w;
-- not physical: exact or small tlists, label conflicts, dropped columns,
-- system columns, PlaceHolderVars of grouping sets
explain (verbose, costs off) select a from pt1 where b > 0;
explain (verbose, costs off) select a from pt1 order by b;
explain (verbose, costs off) select a from pt1 limit 1;
explain (verbose, costs off) select a from pt1 for update;
explain (verbose, costs off) select a+b, sum(c) from pt1 group by a+b;
explain (verbose, costs off) select a, row_number() over () from pt1;
explain (verbose, costs off) select count(*) from ptd;
explain (verbose, costs off) select a from pt1 union all select b from pt2;
explain (verbose, costs off) select x from (values (1,2),(3,4)) v(x,y) order by x;
explain (verbose, costs off) select a from (select a, b from pt1) s group by rollup(a);
explain (verbose, costs off) select a from pt1 group by rollup(a);
-- an EXISTS subplan returns no columns
explain (verbose, costs off) select a from pt1 where exists (select 1 from pt2 where pt2.c = pt1.c and pt2.a > pt1.b) or a = 1;
select a from pt1 where exists (select 1 from pt2 where pt2.c = pt1.c and pt2.a > pt1.b * 10) or a = 1 order by a;
select count(*) from pt1 where exists (select a from pt2 where pt2.b = pt1.b order by 1 limit 3);
drop table few, pt1, pt2, ptd;
