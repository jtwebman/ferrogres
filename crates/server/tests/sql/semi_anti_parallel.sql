-- P5-12b: a semi or anti join's partial nested loop takes the inner
-- side's parameterized paths (consider_parallel_nestloop), so the join
-- runs under the Gather (TPC-H Q21's NOT EXISTS). A semi join's ON
-- conjuncts are in its RHS tables' joininfo: the inner index scan filters
-- by them (TPC-H Q21's EXISTS).
create table pa (id int, k int) with (autovacuum_enabled = off);
insert into pa select g, g % 5000 from generate_series(1, 30000) g;
create table pb (k int, v int) with (autovacuum_enabled = off);
insert into pb select g % 6000, g from generate_series(1, 30000) g;
create index on pb (k);
analyze pa, pb;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (costs off) select count(*) from pa where not exists (select 1 from pb where pb.k = pa.k and pb.v <> pa.id);
select count(*) from pa where not exists (select 1 from pb where pb.k = pa.k and pb.v <> pa.id);
explain (costs off) select count(*) from pa where exists (select 1 from pb where pb.k = pa.k and pb.v <> pa.id);
select count(*) from pa where exists (select 1 from pb where pb.k = pa.k and pb.v <> pa.id);
