-- P1-345: outer-join leftovers. EXISTS over GROUP BY (subselect.c
-- simplify_EXISTS_query), RESULT rtes over LEFT joins (prepjointree.c
-- remove_useless_results_recurse), a top-level 'expr = constant' over an
-- outer join's nullable side (equivclass.c reconsider_outer_join_clause),
-- LATERAL subqueries whose WHERE reads a nullable rel (pulled up), and
-- parameterized Appends over sub-partitioned partitions.
create table jp_tk (unique1 int, unique2 int, thousand int, twothousand int);
insert into jp_tk select g, (g * 7919) % 10000, g % 1000, g % 2000 from generate_series(0, 9999) g;
create index jp_tk_u1 on jp_tk (unique1);
create index jp_tk_u2 on jp_tk (unique2);
create index jp_tk_th on jp_tk (thousand);
create table jp_i4 (f1 int);
insert into jp_i4 values (0), (123456), (-123456), (2147), (-2147), (1);
create table jp_i8 (q1 int8, q2 int8);
insert into jp_i8 values (123, 456), (123, 4567890123456789), (4567890123456789, 123),
  (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
analyze jp_tk;
analyze jp_i4;
analyze jp_i8;

-- EXISTS over a GROUP BY: the grouping is dropped
explain (costs off)
select a.* from jp_tk a
where exists (select 1 from jp_tk b where a.unique1 = b.unique2 group by b.unique1);
select count(*) from jp_tk a
where exists (select 1 from jp_tk b where a.unique1 = b.unique2 group by b.unique1);
select count(*) from jp_i4 a where not exists (select b.f1 from jp_i4 b where b.f1 = a.f1 + 1 group by b.f1);
select * from jp_i4 a where exists (select sum(b.f1) from jp_i4 b where b.f1 = a.f1 group by b.f1) order by 1;
select * from jp_i4 a where a.f1 > 0 and exists (select 1 from jp_i4 b where b.f1 < a.f1 group by b.f1 > 0) order by 1;

-- 'nullable expr = constant' at the top pushes the constant into the
-- join below
explain (costs off)
select * from jp_tk a left join jp_tk b on b.thousand = a.unique1
  left join jp_tk c on c.unique2 = coalesce(b.twothousand, 1)
  where coalesce(b.twothousand, 1) = 44 and a.unique2 < 10;
select a.unique1, b.unique1, c.unique1, coalesce(b.twothousand, a.twothousand)
  from jp_tk a left join jp_tk b on b.thousand = a.unique1
  left join jp_tk c on c.unique2 = coalesce(b.twothousand, a.twothousand)
  where a.unique2 < 100 and coalesce(b.twothousand, a.twothousand) = 44 order by 1, 2, 3;
select a.unique1, b.unique1, c.unique1, coalesce(b.twothousand, 44)
  from jp_tk a left join jp_tk b on b.thousand = a.unique1 + 5000
  left join jp_tk c on c.unique2 = coalesce(b.twothousand, 44)
  where a.unique2 < 3 and coalesce(b.twothousand, 44) = 44 order by 1, 2, 3;
select count(*), count(c.unique1)
  from jp_tk a left join jp_tk b on b.thousand = a.unique1
  left join jp_tk c on c.unique2 = coalesce(b.twothousand, a.twothousand)
  where coalesce(b.twothousand, a.twothousand) = 44;
select count(*), count(c.unique1) from jp_i4 x left join
  (jp_tk a left join jp_tk b on b.thousand = a.unique1
   left join jp_tk c on c.unique2 = coalesce(b.twothousand, a.twothousand)) on x.f1 = a.unique1
  where coalesce(b.twothousand, 44) = 44;

-- a LATERAL subquery whose WHERE reads the nullable side of a left join
explain (costs off)
select * from jp_i8 t1 left join jp_i8 t2 on t1.q2 = t2.q1,
  lateral (select * from jp_i8 t3 where t2.q1 = t2.q2) ss;
select * from jp_i8 t1 left join jp_i8 t2 on t1.q2 = t2.q1,
  lateral (select * from jp_i8 t3 where t2.q1 = t2.q2) ss order by 1, 2, 3, 4, 5, 6;
select * from jp_i8 t1 left join jp_i8 t2 on t1.q2 = t2.q1,
  lateral (select * from jp_i8 t3 where t2.q1 = t2.q2 or t2.q1 is null) ss order by 1, 2, 3, 4, 5, 6;
select * from jp_i8 t1 left join jp_i8 t2 on t1.q2 = t2.q1,
  lateral (select * from jp_i8 t3, jp_i4 t4 where t2.q1 = t2.q2 and t4.f1 = 0) ss order by 1, 2, 3, 4, 5, 6;
select count(*) from jp_i8 t1 left join jp_i8 t2 on t1.q2 = t2.q1,
  lateral (select * from jp_i8 t3 where coalesce(t2.q1, 0) = 0) ss;

-- a lateral VALUES-like subquery over a nullable rel (RESULT rte kept
-- where it reads the left join's nullable side)
explain (verbose, costs off)
select i8.*, ss.v, t.unique2
  from jp_i8 i8
    left join jp_i4 i4 on i4.f1 = 1
    left join lateral (select i4.f1 + 1 as v) as ss on true
    left join jp_tk t on t.unique2 = ss.v
where q2 = 456;
select i8.*, ss.v, t.unique2
  from jp_i8 i8
    left join jp_i4 i4 on i4.f1 = 1
    left join lateral (select i4.f1 + 1 as v) as ss on true
    left join jp_tk t on t.unique2 = ss.v
where q2 = 456;

-- parameterized Appends over sub-partitioned partitions inside a lateral
-- partitionwise join (partition_join.sql prt1_l / prt2_l)
create table jp_p1 (a int, b int, c varchar) partition by range (a);
create table jp_p1_p1 partition of jp_p1 for values from (0) to (250);
create table jp_p1_p2 partition of jp_p1 for values from (250) to (500) partition by list (c);
create table jp_p1_p2_p1 partition of jp_p1_p2 for values in ('0000', '0001');
create table jp_p1_p2_p2 partition of jp_p1_p2 for values in ('0002', '0003');
create table jp_p1_p3 partition of jp_p1 for values from (500) to (600) partition by range (b);
create table jp_p1_p3_p1 partition of jp_p1_p3 for values from (0) to (13);
create table jp_p1_p3_p2 partition of jp_p1_p3 for values from (13) to (25);
insert into jp_p1 select i, i % 25, to_char(i % 4, 'FM0000') from generate_series(0, 599, 2) i;
analyze jp_p1;
create table jp_p2 (a int, b int, c varchar) partition by range (b);
create table jp_p2_p1 partition of jp_p2 for values from (0) to (250);
create table jp_p2_p2 partition of jp_p2 for values from (250) to (500) partition by list (c);
create table jp_p2_p2_p1 partition of jp_p2_p2 for values in ('0000', '0001');
create table jp_p2_p2_p2 partition of jp_p2_p2 for values in ('0002', '0003');
create table jp_p2_p3 partition of jp_p2 for values from (500) to (600) partition by range (a);
create table jp_p2_p3_p1 partition of jp_p2_p3 for values from (0) to (13);
create table jp_p2_p3_p2 partition of jp_p2_p3 for values from (13) to (25);
insert into jp_p2 select i % 25, i, to_char(i % 4, 'FM0000') from generate_series(0, 599, 3) i;
analyze jp_p2;
set enable_partitionwise_join = on;
explain (costs off)
select * from jp_p1 t1 left join lateral
  (select t2.a as t2a, t2.c as t2c, t2.b as t2b, t3.b as t3b, least(t1.a, t2.a, t3.b)
   from jp_p1 t2 join jp_p2 t3 on (t2.a = t3.b and t2.c = t3.c)) ss
  on t1.a = ss.t2a and t1.c = ss.t2c where t1.b = 0 order by t1.a;
select * from jp_p1 t1 left join lateral
  (select t2.a as t2a, t2.c as t2c, t2.b as t2b, t3.b as t3b, least(t1.a, t2.a, t3.b)
   from jp_p1 t2 join jp_p2 t3 on (t2.a = t3.b and t2.c = t3.c)) ss
  on t1.a = ss.t2a and t1.c = ss.t2c where t1.b = 0 order by t1.a;
reset enable_partitionwise_join;
