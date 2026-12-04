-- P1-214: an equivalence class member reading several relations
-- (equivclass.c generate_join_implied_equalities_normal's new members):
-- `t1.c = COALESCE(t3.c, t5.f1::text)` is applied at the join where t3
-- and t5 meet, whatever the join order, method or parameterization.
create table p1 (a int, b int, c varchar);
insert into p1 select i, i % 2, to_char(i % 4, 'FM0000') from generate_series(0, 20) i;
create table p4 (a int, c varchar);
insert into p4 select i, to_char(i % 5, 'FM0000') from generate_series(0, 20) i;
create table p3 (a int);
insert into p3 select generate_series(0, 20);
create table i4 (f1 int);
insert into i4 values (0), (1);
analyze p1;
analyze p4;
analyze p3;
analyze i4;
set enable_mergejoin = off;
explain (costs off) select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
select t1.a, t1.c, t3.c, t5.f1 from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0 order by 1, 4;
-- every join method
set enable_hashjoin = off;
select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
set enable_nestloop = off;
set enable_mergejoin = on;
select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
reset enable_nestloop;
reset enable_hashjoin;
reset enable_mergejoin;
-- the member reads three relations
create table p5 (a int, d varchar);
insert into p5 select i, case when i % 3 = 0 then null else to_char(i % 4, 'FM0000') end
  from generate_series(0, 20) i;
analyze p5;
explain (costs off) select count(*) from p4 t1 join p1 t3 on t1.a = t3.a, i4 t5, p5 t6
  where t1.c = coalesce(t6.d, t3.c, t5.f1::text) and t3.b = 0;
select count(*) from p4 t1 join p1 t3 on t1.a = t3.a, i4 t5, p5 t6
  where t1.c = coalesce(t6.d, t3.c, t5.f1::text) and t3.b = 0;
-- two new members of one class, and a third plain member
select count(*) from p4 t1, p1 t3, i4 t5, p5 t6
  where t1.c = coalesce(t3.c, t5.f1::text) and coalesce(t3.c, t5.f1::text) = coalesce(t6.d, t5.f1::text)
    and t1.a = t3.a and t3.a = t6.a;
select count(*) from p4 t1, p1 t3, i4 t5, p5 t6
  where t1.c = coalesce(t3.c, t5.f1::text) and t6.d = t1.c and t1.a = t3.a;
-- under and around outer joins
select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  left join p1 t3 on t2.a = t3.a and t3.b = 0, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text);
select count(*) from p4 t0 left join (p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a cross join i4 t5) on t0.a = t1.a
    and t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
select count(*) from p4 t0 left join (select t1.a from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0) s on t0.a = s.a;
-- parameterized index scans
create index p3_a_idx on p3 (a);
create index p1_a_idx on p1 (a);
set enable_hashjoin = off;
set enable_mergejoin = off;
set enable_seqscan = off;
select count(*) from p4 t1 join p3 t2 on t1.a = t2.a
  join p1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0;
-- the inner index scan enforces `t5.g = t1.c` of the same class: the
-- new member's clause stays at the join
create table i5 (f1 int, g varchar);
insert into i5 select i % 3, to_char(i % 5, 'FM0000') from generate_series(0, 200) i;
create index i5_g_idx on i5 (g);
analyze i5;
explain (costs off) select count(*) from p4 t1 join p1 t3 on t1.a = t3.a + 0, i5 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t5.g = t1.c and t3.b = 0;
select count(*) from p4 t1 join p1 t3 on t1.a = t3.a + 0, i5 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t5.g = t1.c and t3.b = 0;
reset enable_seqscan;
reset enable_hashjoin;
reset enable_mergejoin;
-- partitioned tables (partition_join.sql's case), partitionwise or not
create table q1 (a int, b int, c varchar) partition by range (a);
create table q1_p1 partition of q1 for values from (0) to (8);
create table q1_p2 partition of q1 for values from (8) to (16);
create table q1_p3 partition of q1 for values from (16) to (24);
insert into q1 select a, b, c from p1;
create table q4 (a int, c varchar) partition by range (a);
create table q4_p1 partition of q4 for values from (0) to (8);
create table q4_p2 partition of q4 for values from (8) to (16);
create table q4_p3 partition of q4 for values from (16) to (24);
insert into q4 select a, c from p4;
create table q3 (a int) partition by range (a);
create table q3_p1 partition of q3 for values from (0) to (8);
create table q3_p2 partition of q3 for values from (8) to (16);
create table q3_p3 partition of q3 for values from (16) to (24);
insert into q3 select a from p3;
create index on q3 (a);
analyze q1;
analyze q4;
analyze q3;
select t1.a, t1.c, t3.c, t5.f1 from q4 t1 join q3 t2 on t1.a = t2.a
  join q1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0 order by 1, 4;
set enable_partitionwise_join = on;
select t1.a, t1.c, t3.c, t5.f1 from q4 t1 join q3 t2 on t1.a = t2.a
  join q1 t3 on t2.a = t3.a, i4 t5
  where t1.c = coalesce(t3.c, t5.f1::text) and t3.b = 0 order by 1, 4;
reset enable_partitionwise_join;
