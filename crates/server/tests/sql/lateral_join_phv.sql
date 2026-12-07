-- P1-333: a lateral PlaceHolderVar evaluated at a join (the subquery is
-- pulled up): the join reads the reference as a nested loop parameter,
-- its relations get parameterized paths (join rels inside LATERAL
-- problems, inheritance parents' Appends, partitionwise child joins and
-- sub-partitioned positions).
create table ljp1 (a int, b int, c varchar) partition by range (a);
create table ljp1_p1 partition of ljp1 for values from (0) to (250);
create table ljp1_p2 partition of ljp1 for values from (250) to (500);
create table ljp1_p3 partition of ljp1 for values from (500) to (600);
insert into ljp1 select i, i % 25, to_char(i, 'FM0000') from generate_series(0, 599) i where i % 2 = 0;
create index ljp1_p1_a on ljp1_p1 (a);
create index ljp1_p2_a on ljp1_p2 (a);
create index ljp1_p3_a on ljp1_p3 (a);
create table ljp2 (a int, b int, c varchar) partition by range (b);
create table ljp2_p1 partition of ljp2 for values from (0) to (250);
create table ljp2_p2 partition of ljp2 for values from (250) to (500);
create table ljp2_p3 partition of ljp2 for values from (500) to (600);
insert into ljp2 select i % 25, i, to_char(i, 'FM0000') from generate_series(0, 599) i where i % 3 = 0;
create index ljp2_p1_b on ljp2_p1 (b);
create index ljp2_p2_b on ljp2_p2 (b);
create index ljp2_p3_b on ljp2_p3 (b);
analyze ljp1;
analyze ljp2;
create table lji (q1 int8, q2 int8);
insert into lji values (123, 456), (123, 4567890123456789), (4567890123456789, 123),
  (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
set enable_partitionwise_join = on;
explain (costs off)
select * from ljp1 t1 left join lateral
  (select t2.a as t2a, t3.a as t3a, least(t1.a, t2.a, t3.b) from ljp1 t2 join ljp2 t3 on t2.a = t3.b) ss
  on t1.a = ss.t2a where t1.b = 0 order by t1.a;
select * from ljp1 t1 left join lateral
  (select t2.a as t2a, t3.a as t3a, least(t1.a, t2.a, t3.b) from ljp1 t2 join ljp2 t3 on t2.a = t3.b) ss
  on t1.a = ss.t2a where t1.b = 0 order by t1.a;
reset enable_partitionwise_join;
select * from ljp1 t1 left join lateral
  (select t2.a as t2a, t3.a as t3a, least(t1.a, t2.a, t3.b) from ljp1 t2 join ljp2 t3 on t2.a = t3.b) ss
  on t1.a = ss.t2a where t1.b = 0 order by t1.a;
-- (no index: parameterized seq scans of the PlaceHolderVar's tables;
-- plans differ: no Materialize over a parameterized path yet)
select * from lji a left join lateral
  (select b.q1 as bq1, c.q1 as cq1, least(a.q1, b.q1, c.q1) from lji b cross join lji c) ss
  on a.q2 = ss.bq1 order by 1, 2, 3, 4, 5;
-- (an inner join inside: the reference also in a join qual)
select a.q1, ss.* from lji a cross join lateral
  (select b.q2 as bq2, greatest(a.q2, b.q2, c.q2) as g from lji b join lji c on b.q1 = c.q2) ss
  order by 1, 2, 3;
-- (a pulled-up FROM list's variable-free WHERE gates its join)
explain (verbose, costs off)
select * from lji i8 left join lateral
  (select *, i8.q2 from lji i1, lji i2 where false) ss on true;
explain (costs off)
select * from lji i8 left join
  (select * from lji i1, lji i2 where false) ss on true;
-- a multi-level partitioned table under the lateral PlaceHolderVar
create table ljm (a int, b int, c varchar) partition by range (a);
create table ljm_p1 partition of ljm for values from (0) to (100) partition by range (b);
create table ljm_p2 partition of ljm for values from (100) to (200);
create table ljm_p1_1 partition of ljm_p1 for values from (0) to (100);
insert into ljm values (1, 1, 'x'), (101, 101, 'y');
create table lju (a int, b int, c varchar);
insert into lju values (101, 101, 'y'), (2, 2, 'z');
explain (verbose, costs off)
select t1.b, ss.phv from lju t1 left join lateral
  (select t2.a as t2a, t3.a t3a, least(t1.a, t2.a, t3.a) phv
   from ljm t2 join lju t3 on t2.a = t3.b) ss
  on t1.a = ss.t2a order by t1.a;
select t1.b, ss.phv from lju t1 left join lateral
  (select t2.a as t2a, t3.a t3a, least(t1.a, t2.a, t3.a) phv
   from ljm t2 join lju t3 on t2.a = t3.b) ss
  on t1.a = ss.t2a order by t1.a;
-- sub-partitioned positions
create table ljl1 (a int, b int, c varchar) partition by range (a);
create table ljl1_p1 partition of ljl1 for values from (0) to (250);
create table ljl1_p2 partition of ljl1 for values from (250) to (500) partition by list (c);
create table ljl1_p2_p1 partition of ljl1_p2 for values in ('0000', '0001');
create table ljl1_p2_p2 partition of ljl1_p2 for values in ('0002', '0003');
create table ljl1_p3 partition of ljl1 for values from (500) to (600);
insert into ljl1 select i, i % 25, to_char(i % 4, 'FM0000') from generate_series(0, 599, 2) i;
analyze ljl1;
create table ljl2 (a int, b int, c varchar) partition by range (b);
create table ljl2_p1 partition of ljl2 for values from (0) to (250);
create table ljl2_p2 partition of ljl2 for values from (250) to (500) partition by list (c);
create table ljl2_p2_p1 partition of ljl2_p2 for values in ('0000', '0001');
create table ljl2_p2_p2 partition of ljl2_p2 for values in ('0002', '0003');
create table ljl2_p3 partition of ljl2 for values from (500) to (600);
insert into ljl2 select i % 25, i, to_char(i % 4, 'FM0000') from generate_series(0, 599, 3) i;
analyze ljl2;
set enable_partitionwise_join = on;
explain (costs off)
select * from ljl1 t1 left join lateral
  (select t2.a as t2a, t2.c as t2c, t3.b as t3b, least(t1.a, t2.a, t3.b) from ljl1 t2 join ljl2 t3 on t2.a = t3.b and t2.c = t3.c) ss
  on t1.a = ss.t2a and t1.c = ss.t2c where t1.b = 0 order by t1.a;
select * from ljl1 t1 left join lateral
  (select t2.a as t2a, t2.c as t2c, t3.b as t3b, least(t1.a, t2.a, t3.b) from ljl1 t2 join ljl2 t3 on t2.a = t3.b and t2.c = t3.c) ss
  on t1.a = ss.t2a and t1.c = ss.t2c where t1.b = 0 order by t1.a;
reset enable_partitionwise_join;
