-- P1-267: Finalize Agg combines partial states (combine functions,
-- serialized native states), shared transition states, count(x) to
-- count(*), useless GROUP BY columns, partitionwise aggregation.
create table ap (a int, b int, c text, n numeric, f float8, i interval);
insert into ap select g, g % 10, 'x' || (g % 7), g / 3.0, g / 7.0, g * interval '1 min'
  from generate_series(1, 5000) g;
analyze ap;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 4;
explain (costs off) select sum(a), avg(a), sum(n), avg(n), stddev(f), avg(i) from ap;
select sum(a), avg(a), sum(n), avg(n), round(stddev(f)::numeric, 6), avg(i) from ap;
select b, sum(a), avg(n), variance(n), count(*) from ap group by b order by b;
select length(string_agg(c, ',')), cardinality(array_agg(b)) from ap;
-- numeric states beyond the datum range survive serialization (P1-276)
create table apn (a numeric, i int8, j int4);
insert into apn select 1e1000 * (g % 5), 9223372036854775807 - g % 3, 2147483647 from generate_series(1, 2000) g;
insert into apn values (3e-500), (-3e-500), (4e-500 - 1e-16383), (0), ('NaN');
analyze apn;
explain (costs off) select variance(a) from apn;
select trim_scale(variance(a) * 1e1000), trim_scale(var_pop(a) * 1e1000) from apn where a <> 'NaN';
select round(stddev(a) / 1e1000, 6), round(avg(a) / 1e1000, 6) from apn where a <> 'NaN';
select sum(a) > 0, avg(a) = 'NaN' from apn;
select sum(i) > 0, avg(i), avg(j), variance(i), stddev_pop(j), sum(j) from apn;
select variance(a) from (select 1e1000 * g a from generate_series(1, 2000) g) s;
select variance(a) from (select g * 1e-5000 a from generate_series(1, 2000) g) s;
drop table apn;
-- a combine function returning NULL
begin;
create function balkifnull(int8, int8) returns int8 parallel safe strict
  language plpgsql as $$
begin
  if $1 is null then raise 'erroneously called with NULL argument'; end if;
  return null;
end$$;
create aggregate balk(int4) (sfunc = int4_sum(int8, int4), stype = int8,
  combinefunc = balkifnull(int8, int8), parallel = safe, initcond = '0');
alter table ap set (parallel_workers = 4);
explain (costs off) select balk(b) from ap;
select balk(b) from ap;
rollback;
reset max_parallel_workers_per_gather;
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
-- aggregates with the same transition share one state
begin;
create type ap_state as (total bigint, count bigint);
create function ap_transfn(state ap_state, n int) returns ap_state as $$
begin
  raise notice 'ap_transfn called with %', n;
  if state is null then
    return row(n, 1)::ap_state;
  end if;
  return row(state.total + n, state.count + 1)::ap_state;
end$$ language plpgsql;
create function ap_avg(state ap_state) returns int4 as
  'begin return state.total / state.count; end' language plpgsql;
create function ap_sum(state ap_state) returns int4 as
  'begin return state.total; end' language plpgsql;
create aggregate my_avg(int4) (stype = ap_state, sfunc = ap_transfn, finalfunc = ap_avg);
create aggregate my_sum(int4) (stype = ap_state, sfunc = ap_transfn, finalfunc = ap_sum);
select my_avg(one), my_avg(one) from (values (1), (3)) t(one);
select my_avg(one), my_sum(one) from (values (1), (3)) t(one);
select my_avg(one) filter (where one > 1), my_sum(one) from (values (1), (3)) t(one);
rollback;
-- count(non-null) is count(*)
create temp table apn (a int not null, b int);
explain (verbose, costs off) select count(a), count(1), count(b) from apn;
-- GROUP BY columns the primary key determines
create temp table apk (x int, y int, z int, primary key (x, y));
explain (costs off) select * from apk group by x, y, z;
explain (costs off) select x, y, z from apk group by z, y, x;
-- partitionwise aggregation
create table apt (a int, b int, c text) partition by list (c);
create table apt_p1 partition of apt for values in ('0000', '0001', '0002', '0003');
create table apt_p2 partition of apt for values in ('0004', '0005', '0006', '0007');
create table apt_p3 partition of apt for values in ('0008', '0009', '0010', '0011');
insert into apt select i % 20, i % 30, to_char(i % 12, 'FM0000') from generate_series(0, 2999) i;
analyze apt;
set enable_partitionwise_aggregate = true;
explain (costs off)
select c, sum(a), avg(b), count(*) from apt group by c having avg(b) < 15 order by 1, 2, 3;
select c, sum(a), avg(b), count(*) from apt group by c having avg(b) < 15 order by 1, 2, 3;
explain (costs off)
select a, sum(b), avg(b), count(*) from apt group by a having avg(b) < 15 order by 1, 2, 3;
select a, sum(b), avg(b), count(*) from apt group by a having avg(b) < 15 order by 1, 2, 3;
set enable_hashagg = false;
explain (costs off)
select c, sum(a), count(*) from apt group by c order by 1;
reset enable_hashagg;
reset enable_partitionwise_aggregate;
drop table apt;
drop table ap;
-- P1-397: a whole-row reference under grouping is computed at the scan;
-- partitionwise, each partition's scan returns its converted whole row
create table wra (a int, b int, c text) partition by range (a);
create table wra1 partition of wra for values from (0) to (10);
create table wra2 (c text, b int, a int);
alter table wra attach partition wra2 for values from (10) to (20);
insert into wra select i % 20, i % 50, 'x' from generate_series(1, 3000) i;
create table wrp (a int, b int, c text);
insert into wrp select i % 20, i % 50, 'x' from generate_series(1, 300) i;
analyze wra, wrp;
explain (verbose, costs off) select a, count(t1) from wrp t1 group by a;
explain (verbose, costs off) select a, count(t1) from wra t1 group by a;
set enable_partitionwise_aggregate = true;
explain (verbose, costs off) select a, count(t1) from wra t1 group by a;
explain (verbose, costs off) select b, count(t1) from wra t1 group by b;
explain (verbose, costs off)
select a, count(t1), count(t1::text) from wra t1 where t1 is not null group by a;
select a, count(t1), max(t1::text) from wra t1 group by a order by a limit 3;
select b, count(t1), max(t1::text) from wra t1 group by b order by b limit 3;
reset enable_partitionwise_aggregate;
-- P1-398: without grouping, each member's projection carries the converted
-- whole row through Sort / Limit
explain (verbose, costs off) select t1 from wra t1 order by a;
explain (verbose, costs off) select t1 from wra t1 limit 1;
explain (verbose, costs off) select t1, b from wra t1 order by b limit 2;
explain (verbose, costs off) select t1::text from wra t1 order by a, b;
select t1 from wra t1 order by a, b limit 3;
select t1 from wra t1 where a = 10 limit 1;
drop table wra, wrp;
