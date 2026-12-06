-- P1-283: run-time partition pruning (partprune.c, execPartition.c) and
-- what EXPLAIN shows of it.
set plan_cache_mode = force_generic_plan;

-- ModifyTable lists only the target partitions initial pruning kept
create table part_abc (a int, b text, c bool) partition by list (a);
create table part_abc_1 (b text, a int, c bool);
create table part_abc_2 (a int, c bool, b text);
alter table part_abc attach partition part_abc_1 for values in (1);
alter table part_abc attach partition part_abc_2 for values in (2);
insert into part_abc values (1, 'b', true), (2, 'c', true);
create view part_abc_view as select * from part_abc where b <> 'a' with check option;
prepare upd as update part_abc_view set b = $2 where a = $1 returning *;
explain (verbose, costs off) execute upd (1, 'd');
explain (verbose, costs off) execute upd (2, 'a');
explain (verbose, costs off) execute upd (3, 'a');
execute upd (1, 'd');
create function stable_one() returns int as $$ begin return 1; end; $$ language plpgsql stable;
explain (costs off)
merge into part_abc_view pt
using (select stable_one() as pid) as q join part_abc_1 pt1 on (q.pid = pt1.a) on pt.a = pt1.a
when matched then delete returning pt.a;
explain (costs off)
merge into part_abc_view pt
using (select stable_one() + 2 as pid) as q join part_abc_1 pt1 on (q.pid = pt1.a) on pt.a = pt1.a
when matched then delete returning pt.a;
-- the FROM-less subquery in MERGE's source goes away
explain (costs off)
merge into part_abc_view pt
using (select stable_one() + 1 as pid) as q join part_abc_2 pt2 on (q.pid = pt2.a) on pt.a = stable_one() + 2
when not matched then insert values (1, 'd', false) returning pt.a;
merge into part_abc_view pt
using (select stable_one() + 1 as pid) as q join part_abc_2 pt2 on (q.pid = pt2.a) on pt.a = stable_one() + 2
when not matched then insert values (1, 'd', false) returning pt.a;
table part_abc;
drop view part_abc_view;
drop table part_abc;

-- a stable cross-type comparison (timestamp < timestamptz) prunes at
-- executor startup
create table sqp (a timestamp) partition by range (a);
create table sqp1 partition of sqp for values from ('2000-01-01') to ('2000-02-01');
create table sqp2 partition of sqp for values from ('2000-02-01') to ('2000-03-01');
create table sqp3 partition of sqp for values from ('3000-02-01') to ('3000-03-01');
explain (costs off) select * from sqp where a < '2000-02-01'::timestamptz;
explain (costs off)
select * from sqp where a = any(array['2000-02-01', '2010-01-01']::timestamptz[]);
explain (costs off)
select * from sqp where a = any(array['2010-02-01', '2020-01-01']::timestamptz[]);
drop table sqp;

-- Parallel Append keeps its pruning (children in cost order)
create table ab (a int not null, b int not null) partition by list (a);
create table ab_a2 partition of ab for values in (2) partition by list (b);
create table ab_a2_b1 partition of ab_a2 for values in (1);
create table ab_a2_b2 partition of ab_a2 for values in (2);
create table ab_a1 partition of ab for values in (1) partition by list (b);
create table ab_a1_b1 partition of ab_a1 for values in (1);
create table ab_a1_b2 partition of ab_a1 for values in (2);
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 2;
prepare q4 (int, int) as select avg(a) from ab where a between $1 and $2 and b < 4;
explain (costs off) execute q4 (2, 2);
prepare q5 (int, int, int) as select avg(a) from ab where a in ($1, $2, $3) and b < 4;
explain (costs off) execute q5 (1, 1, 1);
explain (costs off) execute q5 (33, 44, 55);
execute q5 (1, 2, 3);
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
reset max_parallel_workers_per_gather;
drop table ab;

-- P1-309: an index condition's SubPlan used by exec-time pruning: under
-- ANALYZE the first index scan built its scan keys and shows it; an
-- uncorrelated SubPlan gives no exec-time pruning
create table asp_i4 (f1 int);
insert into asp_i4 values (0), (123456), (-123456), (2147483647), (-2147483647);
create table asptab (id int primary key) partition by range (id);
create table asptab0 partition of asptab for values from (0) to (1);
create table asptab1 partition of asptab for values from (1) to (2);
explain (analyze, costs off, timing off, summary off, buffers off)
select * from
  (select exists (select 1 from asp_i4 tinner where f1 = touter.f1) as b
   from asp_i4 touter) ss,
  asptab
where asptab.id > ss.b::int;
explain (costs off)
select * from asptab where id = (null::int in (select f1 from asp_i4))::int;
select * from asptab where id = (null::int in (select f1 from asp_i4))::int;
drop table asptab, asp_i4;
