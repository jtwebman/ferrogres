-- P5-39: TPC-H Q10's plan choices. A grouping's input sorted under a
-- Gather Merge has the relation's rows (allpaths.c
-- generate_useful_gather_paths; create_ordered_paths' compute_gather_rows
-- is only the final ORDER BY's), for a join and for a table; the grouped
-- rel's add_path breaks a cost tie by the fewer rows (a Finalize
-- GroupAggregate over partial groups); partial join paths compare startup
-- costs too under a LIMIT (pathnode.c add_partial_path, consider_startup).
create table gra (a int, v int) with (autovacuum_enabled = off, parallel_workers = 2);
create table grb (a int primary key, w int, f int, pad text) with (autovacuum_enabled = off, parallel_workers = 2);
create table grc (a int, w int, f int, pad text) with (autovacuum_enabled = off, parallel_workers = 2);
create table grd (d int primary key, name text) with (autovacuum_enabled = off, parallel_workers = 0);
insert into gra select g, g % 25 from generate_series(1, 1004) g;
insert into grb select g, g % 25, g % 20, repeat('x', 400) from generate_series(1, 30000) g;
insert into grc select g, g % 25, g % 20, repeat('x', 400) from generate_series(1, 30000) g;
insert into grd select g, 'name ' || g from generate_series(0, 24) g;
analyze gra, grb, grc, grd;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set enable_hashagg = off;
-- 1004 rows, 418 per worker: a Gather Merge of 1004 (not 1003) under
-- the merge join; over the hash join, the plain GroupAggregate's 1004 rows
-- lose to the Finalize GroupAggregate's 1003
explain select gra.a, sum(w) from gra join grb on gra.a = grb.a group by gra.a;
set enable_mergejoin = off;
set enable_nestloop = off;
explain select gra.a, sum(w) from gra join grb on gra.a = grb.a group by gra.a;
select count(*), sum(s) from (select gra.a, sum(w) s from gra join grb on gra.a = grb.a group by gra.a) x;
reset enable_hashagg;
reset enable_mergejoin;
reset enable_nestloop;
delete from gra where a > 3000;
insert into gra select g, g % 25 from generate_series(1005, 3000) g;
analyze gra;
-- the plain nested loop's startup is a hair under the Memoize one's
explain select gra.a, name, sum(v) from gra join grc on gra.a = grc.a join grd on d = w
  where f = 0 group by gra.a, name order by 3 desc limit 5;
select gra.a, name, sum(v) from gra join grc on gra.a = grc.a join grd on d = w
  where f = 0 group by gra.a, name order by 3 desc, 1 limit 5;
