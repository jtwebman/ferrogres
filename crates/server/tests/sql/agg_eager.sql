-- P1-270: eager aggregation (a Partial Agg below a join, Finalize above):
-- inner, LEFT/RIGHT, semi and anti joins, three-way joins, parallel; every
-- result also with enable_eager_aggregate off.
create table ea1 (a int, b int, c numeric, t text);
create table ea2 (a int, b int, c numeric, t text);
create table ea3 (a int, b int, c numeric);
insert into ea1 select g % 10, g % 50, g / 7.0, 'k' || (g % 4) from generate_series(1, 2000) g;
insert into ea2 select g % 5, g % 50, g / 3.0, 'k' || (g % 3) from generate_series(1, 4000) g;
insert into ea2 values (null, 1, 1, null), (1, null, null, 'k1');
insert into ea3 select g % 3, g, g from generate_series(1, 50) g;
analyze ea1;
analyze ea2;
analyze ea3;
set enable_hashagg = off;
explain (verbose, costs off)
select t1.a, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
reset enable_hashagg;
explain (verbose, costs off)
select t1.a, sum(t2.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
explain (costs off)
select t1.a, avg(t2.c) from ea1 t1 right join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
explain (costs off)
select t1.a, avg(t1.c) from ea1 t1 where exists (select 1 from ea2 t2 where t2.b = t1.b)
group by t1.a order by t1.a;
explain (costs off)
select t1.a, sum(t3.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b join ea3 t3 on t2.b = t3.b
group by t1.a order by t1.a;
-- the results, eager aggregation on, then off
set enable_eager_aggregate = on;
select t1.a, avg(t2.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
select t1.a, sum(t2.c), min(t2.t), max(t2.a) from ea1 t1 join ea2 t2 on t1.b = t2.b
group by t1.a having sum(t2.c) > 1000 order by t1.a;
select t2.a, count(t1.c), sum(t1.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t2.a order by t2.a;
select t1.t, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.t order by t1.t;
select t1.a, avg(t2.c) from ea1 t1 right join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
select t2.a, avg(t2.c), count(t1.a) from ea2 t2 left join ea1 t1 on t1.b = t2.b group by t2.a order by t2.a;
select t1.a, avg(t1.c) from ea1 t1 where exists (select 1 from ea2 t2 where t2.b = t1.b)
group by t1.a order by t1.a;
select t1.a, count(*) from ea1 t1 where not exists (select 1 from ea3 t3 where t3.b = t1.b)
group by t1.a order by t1.a;
select t1.a, sum(t3.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b join ea3 t3 on t2.b = t3.b
group by t1.a order by t1.a;
select t3.a, sum(t1.c) from ea1 t1 join ea3 t3 on t1.b = t3.b and t1.a < t3.c group by t3.a order by t3.a;
select t1.a, sum(t2.c + random() * 0) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
set enable_eager_aggregate = off;
select t1.a, avg(t2.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
select t1.a, sum(t2.c), min(t2.t), max(t2.a) from ea1 t1 join ea2 t2 on t1.b = t2.b
group by t1.a having sum(t2.c) > 1000 order by t1.a;
select t2.a, count(t1.c), sum(t1.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t2.a order by t2.a;
select t1.t, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.t order by t1.t;
select t1.a, avg(t2.c) from ea1 t1 right join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
select t2.a, avg(t2.c), count(t1.a) from ea2 t2 left join ea1 t1 on t1.b = t2.b group by t2.a order by t2.a;
select t1.a, avg(t1.c) from ea1 t1 where exists (select 1 from ea2 t2 where t2.b = t1.b)
group by t1.a order by t1.a;
select t1.a, count(*) from ea1 t1 where not exists (select 1 from ea3 t3 where t3.b = t1.b)
group by t1.a order by t1.a;
select t1.a, sum(t3.c), count(*) from ea1 t1 join ea2 t2 on t1.b = t2.b join ea3 t3 on t2.b = t3.b
group by t1.a order by t1.a;
select t3.a, sum(t1.c) from ea1 t1 join ea3 t3 on t1.b = t3.b and t1.a < t3.c group by t3.a order by t3.a;
reset enable_eager_aggregate;
-- parallel: Partial Aggs under a Parallel Hash Join, Gather Merge above
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 2;
set enable_hashagg = off;
explain (verbose, costs off)
select t1.a, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
select t1.a, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
set enable_eager_aggregate = off;
select t1.a, avg(t2.c) from ea1 t1 join ea2 t2 on t1.b = t2.b group by t1.a order by t1.a;
reset enable_eager_aggregate;
reset enable_hashagg;
reset max_parallel_workers_per_gather;
reset min_parallel_table_scan_size;
reset parallel_tuple_cost;
reset parallel_setup_cost;
-- a VIRTUAL column nulled by an outer join as the key: not pushed down
create table ev (a int, c int generated always as (42) virtual, d int generated always as (a % 3) virtual);
insert into ev select g % 7 from generate_series(1, 100) g;
analyze ev;
explain (costs off)
select ev.c, count(*) from ea1 t1 left join ev on t1.b = ev.a group by ev.c;
select ev.c, count(*) from ea1 t1 left join ev on t1.b = ev.a group by ev.c order by 1;
select ev.d, count(*), sum(t1.c) from ea1 t1 left join ev on t1.b = ev.a group by ev.d order by 1;
set enable_eager_aggregate = off;
select ev.c, count(*) from ea1 t1 left join ev on t1.b = ev.a group by ev.c order by 1;
select ev.d, count(*), sum(t1.c) from ea1 t1 left join ev on t1.b = ev.a group by ev.d order by 1;
reset enable_eager_aggregate;
drop table ev;
drop table ea1, ea2, ea3;
