-- P1-274: GROUP BY keys all redundant (equal to a constant through WHERE,
-- or constant themselves): a sorted Agg with no keys (planner.c
-- processed_groupClause, nodeAgg.c AGG_SORTED with numCols 0), which
-- gives no row for no input, unlike a plain Agg.
create table zk (a int, b int);
explain (costs off) select a, count(*) from zk where a = 1 group by a;
select a, count(*) from zk where a = 1 group by a;
explain select a, count(*) from zk where a = 1 group by a;
select count(*) from zk where a = 1 group by a;
explain (costs off) select a from zk where a = 1 group by a;
select a from zk where a = 1 group by a;
explain (costs off) select 'x'::text, count(*) from zk group by 1;
select 'x'::text, count(*) from zk group by 1;
select 1 as one, count(*) from zk where false group by 1;
explain (costs off) select a, sum(b) from zk where a = 1 group by a having sum(b) > 0;
select a, sum(b) from zk where a = 1 group by a having sum(b) > 0;
select v, count(*) from (select (select 1) v from zk) s group by v;
select (select grouping(v1)) from (values ((select 1))) v(v1) where false group by v1;
select (select grouping(v1)) from (values ((select 1))) v(v1) group by v1;
-- grouping sets keep their keys
select a, count(*) from zk where a = 1 group by grouping sets ((a), ()) order by 1;
insert into zk select i % 3, i from generate_series(1, 30) i;
analyze zk;
select a, count(*) from zk where a = 1 group by a;
select a, count(*) from zk where a = 5 group by a;
select a from zk where a = 1 group by a;
select a, count(*) from zk where a = 1 group by grouping sets ((a), ()) order by 1;
explain (costs off) select a, count(*) from zk where a = 1 group by a order by a;
select a, count(*) from zk where a = 1 group by a order by a;
explain (costs off) select a, b, count(*) from zk where a = 1 group by a, b order by a, b limit 3;
select a, b, count(*) from zk where a = 1 group by a, b order by a, b limit 3;
explain (costs off) select a, string_agg(b::text, ',' order by b) from zk where a = 1 group by a;
select a, string_agg(b::text, ',' order by b) from zk where a = 1 group by a;
-- a constant reached through a join's equivalence class
explain (costs off) select x.a, count(*) from zk x join zk y on x.a = y.b where y.b = 2 group by x.a;
select x.a, count(*) from zk x join zk y on x.a = y.b where y.b = 2 group by x.a;
select x.a, count(*) from zk x join zk y on x.a = y.b where y.b = 7 group by x.a;
-- a correlated subquery key is not a constant
explain (costs off) select (select zk.a) s, count(*) from zk group by 1 order by 1;
select (select zk.a) s, count(*) from zk group by 1 order by 1;
-- parallel plans
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 2;
explain (costs off) select a, count(*) from zk where a = 1 group by a;
select a, count(*) from zk where a = 1 group by a;
select a, count(*) from zk where a = 5 group by a;
alter table zk set (parallel_workers = 2);
insert into zk select i % 3, i from generate_series(1, 20000) i;
analyze zk;
explain (costs off) select a, count(*), sum(b) from zk where a = 1 group by a;
select a, count(*), sum(b) from zk where a = 1 group by a;
select a, count(*), sum(b) from zk where a = 5 group by a;
