-- LATERAL subquery outputs reading another relation pull up as lateral
-- PlaceHolderVars evaluated at a scan (P1-300); they go NULL when the
-- outer join above them nulls the scan. NOT NULL columns' IS NOT NULL
-- quals are dropped.
create temp table lp8 (q1 int8, q2 int8);
insert into lp8 values (123, 456), (123, 4567890123456789),
  (4567890123456789, 123), (4567890123456789, 4567890123456789),
  (4567890123456789, -4567890123456789);
create temp table lp4 (f1 int4);
insert into lp4 values (0), (123456), (-123456), (2147483647), (-2147483647);
create temp table lp2 (f1 int2);
insert into lp2 values (0), (1234), (-1234), (32767), (-32767);
analyze lp8;
analyze lp4;
analyze lp2;
-- an expression of the outer relation only
explain (costs off)
select t1.q1, x from
  lp8 t1 left join
  (lp8 t2 left join
   lateral (select t2.q1 + 1 as x, * from lp8 t3) t3 on t2.q2 = t3.q2)
  on t1.q2 = t2.q2
order by 1, 2;
select t1.q1, x from
  lp8 t1 left join
  (lp8 t2 left join
   lateral (select t2.q1 + 1 as x, * from lp8 t3) t3 on t2.q2 = t3.q2)
  on t1.q2 = t2.q2
order by 1, 2;
-- a bare column of the outer relation
explain (costs off)
select t1.q1, x from
  lp8 t1 left join
  (lp8 t2 left join
   lateral (select t2.q2 as x, * from lp8 t3) ss on t2.q2 = ss.q1)
  on t1.q1 = t2.q1
order by 1, 2;
select t1.q1, x from
  lp8 t1 left join
  (lp8 t2 left join
   lateral (select t2.q2 as x, * from lp8 t3) ss on t2.q2 = ss.q1)
  on t1.q1 = t2.q1
order by 1, 2;
-- reading both: evaluated at the subquery's table
select * from lp8 a left join lateral
  (select a.q1 + b.q2 as z, b.q1 from lp8 b where b.q1 = 123) s on true
order by 1, 2, 3, 4;
-- a non-strict one: NULL when no row joins
explain (costs off)
select a.q1, s.z from lp8 a left join lateral
  (select coalesce(a.q2, 0) as z from lp8 b where b.q2 = a.q1) s on true
order by 1, 2;
select a.q1, s.z from lp8 a left join lateral
  (select coalesce(a.q2, 0) as z from lp8 b where b.q2 = a.q1) s on true
order by 1, 2;
select a.q1, s.z, s.k from lp8 a left join lateral
  (select coalesce(a.q2, 0) as z, 42 as k from lp8 b where b.q2 = a.q1 and b.q1 > 200) s on true
order by 1, 2, 3;
-- a whole-row reference to the outer relation
select * from lp4 i left join
  lateral (select coalesce(i, i) from lp2 j where i.f1 = j.f1) k on true
order by 1;
-- reading another PlaceHolderVar
select ss2.* from
  lp8 t1 left join
  (lp8 t2 left join
   (select coalesce(q1, q1) as x, * from lp8 t3) ss1 on t2.q1 = ss1.q2 inner join
   lateral (select ss1.x as y, * from lp8 t4) ss2 on t2.q2 = ss2.q1)
  on t1.q2 = ss2.q1
order by 1, 2, 3;
-- under two outer joins, the inner one nulling it
select t1.q1, t2.q1, s.x from lp8 t1
  left join lp8 t2 on t1.q2 = t2.q1
  left join lateral (select t2.q2 * 2 as x from lp4 where lp4.f1 = 0) s on t2.q2 > 0
order by 1, 2, 3;
-- IS NOT NULL of NOT NULL columns
create temp table lpn (a int not null, b int);
insert into lpn values (1, 1), (2, 3);
analyze lpn;
explain (costs off)
select t1.a, s.a from lpn t1
  left join lpn t2 on t1.a = t2.b
  join lateral (select t1.a as a union all select t2.a as a) s on true
where s.a is not null;
select t1.a, s.a from lpn t1
  left join lpn t2 on t1.a = t2.b
  join lateral (select t1.a as a union all select t2.a as a) s on true
where s.a is not null
order by 1, 2;
explain (costs off)
select * from (select a from lpn union all select a from lpn) u where u.a is not null;
explain (costs off)
select * from lpn left join (select a, b from lpn) s on lpn.b = s.b where s.a is not null;
-- over inheritance trees and partitioned tables
create temp table lpp (a int, b int) partition by range (a);
create temp table lpp1 partition of lpp for values from (0) to (10);
create temp table lpp2 partition of lpp for values from (10) to (20);
insert into lpp select i, i % 5 from generate_series(0, 19) i;
create temp table lih (a int, b int);
create temp table lih1 () inherits (lih);
insert into lih values (1, 1), (2, 2);
insert into lih1 values (3, 3), (4, 1);
create temp table lpo (x int);
insert into lpo values (1), (2), (3), (null);
analyze lpp;
analyze lih;
analyze lih1;
analyze lpo;
select o.x, s.* from lpo o left join lateral
  (select o.x + 1 as y, lpp.a from lpp where lpp.b = o.x) s on true
order by 1, 2, 3;
select o.x, s.* from lpo o left join lateral
  (select coalesce(o.x, 7) as y, lih.a from lih where lih.b > 1 and lih.a < o.x) s on true
order by 1, 2, 3;
select o.x, s.* from lpo o left join lateral
  (select coalesce(o.x, 7) as y, lih1.a from lih1 where lih1.a < o.x + 2) s on o.x > 1
order by 1, 2, 3;
