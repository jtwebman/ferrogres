-- P1-224: parallel plans (Gather / Gather Merge over a parallel seq scan,
-- partial aggregation, debug_parallel_query), as select_parallel.sql
-- encourages them on small tables.
create table pp (a int, b int, c text);
insert into pp select g, g % 10, 'x' || g from generate_series(1, 5000) g;
analyze pp;
create temp table pp_temp as select * from pp;
analyze pp_temp;
create function pp_restricted(int) returns int as 'begin return $1; end'
  language plpgsql parallel restricted;
-- default costs on a small table: no parallel plan
explain (costs off) select count(*) from pp;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 4;
explain (costs off) select * from pp where b = 3;
select count(*), sum(a) from pp where b = 3;
explain (costs off) select count(*), sum(a), avg(a) from pp;
select count(*), sum(a), avg(a) from pp;
explain (costs off) select b, count(*) from pp group by b;
select b, count(*) from pp group by b order by b;
explain (costs off) select b, count(*) from pp group by b having count(*) > 10 order by b;
explain (costs off) select * from pp where b = 3 order by a;
select * from pp where b = 3 order by a limit 3;
explain (costs off) select * from pp where b = 3 limit 3;
explain (verbose, costs off) select pp_restricted(a) from pp where b = 3;
explain (costs off) select sum(pp_restricted(a)) from pp;
explain (costs off) select count(*) from pp_temp;
explain (costs off) select string_agg(c, ',') from pp;
explain (costs off) select count(distinct b) from pp;
set enable_hashagg = off;
explain (costs off) select b, count(*) from pp group by b;
reset enable_hashagg;
alter table pp set (parallel_workers = 2);
explain (costs off) select count(*) from pp;
alter table pp reset (parallel_workers);
set max_parallel_workers_per_gather = 0;
explain (costs off) select count(*) from pp;
reset max_parallel_workers_per_gather;
set parallel_leader_participation = off;
explain (costs off) select count(*) from pp where b = 1;
reset parallel_leader_participation;
explain (costs off) select * from pp where a = (select max(a) from pp);
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
set debug_parallel_query = on;
explain (costs off) select * from pp where b = 3;
explain (costs off) select 1;
explain (costs off) select * from pp_temp;
select count(*) from pp;
set debug_parallel_query = regress;
explain (costs off) select count(*) from pp;
select count(*) from pp;
reset debug_parallel_query;
-- P1-226: parallel TID range scans, Gather of a base relation in a join
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 4;
create table ptid (id int, data text) with (fillfactor = 10);
insert into ptid select i, repeat('x', 100) from generate_series(1, 200) i;
explain select count(*) from ptid where ctid < '(30,1)';
select count(*) from ptid where ctid > '(10,0)' and ctid < '(30,1)';
explain (costs off) select t.ctid, t2.c from ptid t,
  lateral (select count(*) c from ptid t2 where t2.ctid <= t.ctid) t2
  where t.ctid < '(1,0)';
select t.ctid, t2.c from ptid t,
  lateral (select count(*) c from ptid t2 where t2.ctid <= t.ctid) t2
  where t.ctid < '(1,0)';
explain (costs off) select r.lo, (select count(*) from ptid t where t.ctid >= (select r.lo)) c
  from (values ('(30,0)'::tid), ('(10,0)'), ('(0,0)')) r(lo);
explain select b, count(*) from pp group by b;
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
reset max_parallel_workers_per_gather;
-- P1-226: partial join paths, Parallel Hash, partial aggregation over joins
create table pj (id int, t text);
insert into pj select g, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' from generate_series(1, 20000) g;
insert into pj values (null, null);
alter table pj set (parallel_workers = 2);
analyze pj;
set min_parallel_table_scan_size = 0;
set parallel_setup_cost = 0;
set max_parallel_workers_per_gather = 2;
set enable_parallel_hash = off;
explain (costs off) select count(*) from pj r join pj s using (id);
select count(*) from pj r join pj s using (id);
set enable_parallel_hash = on;
explain (costs off) select count(*) from pj r join pj s using (id);
select count(*) from pj r join pj s using (id);
explain (costs off) select count(*) from pj r left join pj s using (id);
explain (costs off) select count(*) from pj r full join pj s using (id);
select count(*) from pj r full join pj s using (id);
explain (costs off) select * from pj r join pj s using (id) where r.id < 100;
explain (costs off) select count(*) from pj r join pp on pp.a = r.id;
set parallel_leader_participation = off;
set enable_parallel_hash = off;
explain (costs off) select count(*) from pp
  left join (select r.id from pj r join pj s using (id)) ss on pp.a < ss.id + 1 and pp.a > ss.id - 1;
reset parallel_leader_participation;
reset enable_parallel_hash;
reset min_parallel_table_scan_size;
reset parallel_setup_cost;
reset max_parallel_workers_per_gather;
