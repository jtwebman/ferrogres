-- P5-4 (TPC-H Q9, Q22): a Gather Merge whose sort keys are expressions
-- (prepare_sort_from_pathkeys's resjunk columns): over a scan, a join, an
-- Incremental Sort on an expression index, under a nested loop.
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set min_parallel_index_scan_size = 0;
create table gm (k int, d date, ph char(15), x int);
insert into gm select i, date '1992-01-01' + (i % 2000), (10 + i % 25)::text || '-123-456-7890', i % 1000
  from generate_series(1, 20000) i;
create table gw (k int, w int);
insert into gw select i, i % 7 from generate_series(1, 20000) i;
analyze gm, gw;
explain (costs off, verbose)
select substring(ph from 1 for 2) as c, count(distinct k) from gm group by c order by c;
select substring(ph from 1 for 2) as c, count(distinct k) from gm group by c order by c;
explain (costs off, verbose)
select substring(ph from 1 for 2) as c, count(distinct w) from gm join gw using (k) group by c order by c;
select substring(ph from 1 for 2) as c, count(distinct w) from gm join gw using (k) group by c order by c;
explain (costs off, verbose)
select extract(year from d) as y, count(distinct x) from gm group by y order by y desc;
select extract(year from d) as y, count(distinct x) from gm group by y order by y desc;
-- Q22's shape: an anti join over the sorted customers
explain (costs off)
select substring(ph from 1 for 2) as c, count(*), sum(x) from gm
  where not exists (select 1 from gw where gw.k = gm.k and gw.w = 0) and x > 500
  group by c order by c;
select substring(ph from 1 for 2) as c, count(*), sum(x) from gm
  where not exists (select 1 from gw where gw.k = gm.k and gw.w = 0) and x > 500
  group by c order by c;
create index gm_ex on gm ((k % 1000));
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off, verbose)
select k % 1000 as m, count(distinct x) from gm where k % 1000 > 990 group by m order by m;
select k % 1000 as m, count(distinct x) from gm where k % 1000 > 990 group by m order by m;
explain (costs off, verbose)
select k, x from gm order by k % 1000, k limit 5;
select k, x from gm order by k % 1000, k limit 5;
reset enable_seqscan;
reset enable_bitmapscan;
drop table gm, gw;
