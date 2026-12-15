-- P5-4 (TPC-H Q3): eager aggregation with the grouped relation (a Partial
-- Aggregate of el) as the inner side of a partial nested loop: no
-- parameterized scan of el stands in for it (the Partial Aggregate was
-- lost: "variable not found in subplan target list"). Results only: our
-- costs pick the eager plan here, stock's don't.
set parallel_setup_cost = 0;
set min_parallel_table_scan_size = 0;
set min_parallel_index_scan_size = 0;
set min_eager_agg_group_size = 0;
create table ec (k int primary key, seg int);
create table eo (k int primary key, ck int, d int);
create table el (k int, v int);
insert into ec select i, i % 5 from generate_series(1, 1000) i;
insert into eo select i, i % 1000 + 1, i % 50 from generate_series(1, 10000) i;
insert into el select i % 10000 + 1, i from generate_series(1, 40000) i;
create index on el (k);
analyze ec, eo, el;
select el.k, eo.d, sum(el.v) from ec, eo, el
  where ec.seg = 1 and ec.k = eo.ck and el.k = eo.k and eo.d < 25
  group by el.k, eo.d order by 3 desc, 1 limit 5;
set enable_hashjoin = off;
set enable_mergejoin = off;
select el.k, eo.d, sum(el.v) from ec, eo, el
  where ec.seg = 1 and ec.k = eo.ck and el.k = eo.k and eo.d < 25
  group by el.k, eo.d order by 3 desc, 1 limit 5;
drop table ec, eo, el;
