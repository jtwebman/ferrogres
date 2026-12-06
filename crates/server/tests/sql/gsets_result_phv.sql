-- P1-314: a FROM-less subquery under grouping sets is a RESULT entry whose
-- outputs are PlaceHolderVars: each copy with a sublink is its own InitPlan
-- at the level's top, copies in sublink subqueries first.
explain (costs off)
select (select grouping(v1)) from (values ((select 1))) v(v1) group by cube(v1);
select (select grouping(v1)) from (values ((select 1))) v(v1) group by cube(v1);
explain (costs off, verbose)
select v1, grouping(v1), (select grouping(v1)) from (values ((select 1))) v(v1) group by cube(v1);
select v1, grouping(v1), (select grouping(v1)) from (values ((select 1))) v(v1) group by cube(v1);
explain (costs off, verbose)
select v1, x, grouping(v1) from (select (select 1) as v1, 2 as x) v group by rollup(v1, x);
select v1, x, grouping(v1) from (select (select 1) as v1, 2 as x) v group by rollup(v1, x);
explain (costs off, verbose)
select v1, sum(v1), grouping(v1) from (select (select 5) v1) s group by rollup(v1) order by 1;
select v1, sum(v1), grouping(v1) from (select (select 5) v1) s group by rollup(v1) order by 1;
select v1, (select v1 + 1) from (select (select 5) v1) s group by rollup(v1) order by 1;
create temp table gs_t (a int);
insert into gs_t values (1), (2);
select v1 from (select (select max(a) from gs_t) v1) s group by grouping sets ((), (v1));
select * from gs_t where a in (select v1 from (select (select 1) v1) s group by rollup(v1));

-- the IN side made unique per worker (create_partial_unique_paths), join
-- members sorted below a Gather Merge on the query's leading pathkeys
create table gs_semi (a int, b int);
insert into gs_semi select i % 10, i % 10 from generate_series(1, 1000) i;
create index on gs_semi (a, b);
analyze gs_semi;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 4;
set enable_indexscan = off;
explain (verbose, costs off)
select * from gs_semi t1, gs_semi t2
where (t1.a, t2.a) in (select a, b from gs_semi t3)
order by t1.a, t2.a;
select count(*), sum(t1.a * 7 + t2.a) from gs_semi t1, gs_semi t2
where (t1.a, t2.a) in (select a, b from gs_semi t3);
reset enable_indexscan;
reset max_parallel_workers_per_gather;
reset min_parallel_table_scan_size;
reset parallel_tuple_cost;
reset parallel_setup_cost;
drop table gs_semi;
