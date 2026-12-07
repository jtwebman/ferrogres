-- Planner errors the random-query fuzzer found (P1-330).
create table qw (id int, ts timestamp, n numeric(10,2));
insert into qw select g, timestamp '2024-01-01' + g * interval '1 hour', g / 3.0
  from generate_series(1, 20) g;
create table qe (id int);
insert into qe select generate_series(1, 5);
create table qp (id int, a int, d date) partition by range (a);
create table qp_low partition of qp for values from (minvalue) to (10);
create table qp_high partition of qp for values from (10) to (maxvalue);
insert into qp select g, g, date '2024-01-01' + g % 3 from generate_series(1, 20) g;
analyze qw;
analyze qe;
analyze qp;
-- const-folding removes the only window function: no WindowAgg
explain (verbose, costs off)
select case when true then 1 else max(1) over (partition by x.id) end from qw x;
select case when true then 1 else max(1) over (partition by x.id) end from qw x;
select 1.00 from qp x where (date '2024-01-01' not in
  (select case when null::bool then max(date '2024-01-01')
     over (order by 1.00 range between current row and unbounded following)
   else y.ts::date end from qw y));
-- a subquery's unused window function column is nulled
select max(e.id) from (select min(1.00) over (partition by w.ts) from qw w) q, qe e;
-- a LATERAL reference to a partitioned table's column that a pushed
-- qual also reads: the Append returns it for the nested loop
explain (verbose, costs off)
select x1.id, q.d from qp x1 join lateral (select distinct x1.d from qe) q on true
where x1.d = date '2024-01-02' order by 1;
select x1.id from qp x1 join lateral (select distinct x1.d from qe) q on true
where x1.d = date '2024-01-02' order by 1;
select count(*) from qp x1 join lateral (select x1.d, qe.id from qe offset 0) q on true
where x1.d = date '2024-01-02';
-- ORDER BY an aggregate: no Gather Merge sorted on it below the Agg
create table qw2 (id int4, a int4, b int8, n numeric(10,2), s text collate "C",
  f bool, d date, ts timestamp, primary key (id));
insert into qw2 select g, g % 7, g * 1000, g / 3.0, 'x' || g, g % 2 = 0,
  date '2024-01-01' + g % 5, timestamp '2024-01-01' + (g % 9) * interval '1 hour'
  from generate_series(1, 40) g;
create table qe2 (like qw2 including all);
alter table qe2 drop constraint qe2_pkey;
analyze qw2, qe2;
set max_parallel_workers_per_gather = 4;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set min_parallel_index_scan_size = 0;
explain (costs off)
select (select max(e.id) from (select min(1.00) over (partition by w.ts) as c0
  from qw2 w join qw2 w2 on true) q, qe2 e where q.c0 is not null order by 1)
from qw2 x1;
select (select max(e.id) from (select min(1.00) over (partition by w.ts) as c0
  from qw2 w join qw2 w2 on true) q, qe2 e where q.c0 is not null order by 1)
from qw2 x1 limit 3;
select max(e.id) from qw w, qe e order by 1;
select max(e.id), count(*) over () from qw w, qe e order by 1, 2;
reset max_parallel_workers_per_gather;
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
reset min_parallel_index_scan_size;
drop table qp, qw, qe, qw2, qe2;
