-- P1-348: LATERAL subquery pull-up with PlaceHolderVars. Sort keys over
-- PHVs computed at the scan below (createplan.c prepare_sort_from_pathkeys),
-- unread subquery outputs needed at no join, a lateral whole-row join
-- reference pulls up (prepjointree.c get_relids_in_jointree), and a lateral
-- reference to a join PHV counts its evaluating relations (ph_eval_at).
create table j8_i4 (f1 int);
insert into j8_i4 values (0), (123456), (-123456), (2147483647), (-2147483647);
create table j8_i8 (q1 int8, q2 int8);
insert into j8_i8 values (123, 456), (123, 4567890123456789), (4567890123456789, 123),
  (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
create table j8_tk (unique1 int, unique2 int);
insert into j8_tk select g, (g * 7919) % 10000 from generate_series(0, 9999) g;
create index j8_tk_u1 on j8_tk (unique1);
analyze j8_i4;
analyze j8_i8;
analyze j8_tk;

-- RTE_RESULT whose PHV is nested in a PHV evaluated at some sibling rels
explain (verbose, costs off)
select ss.z
from (select 1) s1 left join
  ((select 1) s2 left join (select 1 as x) v on true
   cross join (lateral (select coalesce(v.x, 0) as z, f1 from j8_i4) ss
               cross join lateral (select ss.f1 offset 0) g))
  on true;
select ss.z
from (select 1) s1 left join
  ((select 1) s2 left join (select 1 as x) v on true
   cross join (lateral (select coalesce(v.x, 0) as z, f1 from j8_i4) ss
               cross join lateral (select ss.f1 offset 0) g))
  on true;

-- a lateral PHV under from_collapse_limit
begin;
set local from_collapse_limit to 2;
explain (verbose, costs off)
select * from j8_i8 t1
  left join
    (select coalesce(t2.q1 + x, 0) from j8_i8 t2,
       lateral (select t3.q1 as x from j8_i8 t3,
                  lateral (select t2.q1, t3.q1 offset 0) s))
  on true;
rollback;

-- lateral whole-row join reference, in the tlist and the quals
explain (verbose, costs off)
select * from
  (select v.k from j8_i4 a
     left join (j8_i4 b cross join j8_i4 c) j on true
     left join lateral (select j as k from j8_i4 d) v on true
   where v.k::text is not null) ss;
select count(*) from
  (select v.k from j8_i4 a
     left join (j8_i4 b cross join j8_i4 c) j on true
     left join lateral (select j as k from j8_i4 d) v on true
   where v.k::text is not null) ss;

-- sort keys over PHVs computed at the scan below
set enable_hashjoin to off;
set enable_nestloop to off;
explain (verbose, costs off)
select * from j8_i4 t1
  left join lateral
    (select t1.f1 from j8_i4 t3 where t3.f1 = 0) s(x) on true
  join j8_i4 t2 on -s.x = t2.f1
where t1.f1 = 123456;
select * from j8_i4 t1
  left join lateral
    (select t1.f1 from j8_i4 t3 where t3.f1 = 0) s(x) on true
  join j8_i4 t2 on -s.x = t2.f1
where t1.f1 = 123456;
explain (verbose, costs off)
select count(*) from j8_i4 t1
  left join lateral
    (select t1.f1, t3.g from generate_series(1, 1000) t3(g), j8_i4 t4) s(x, y) on true
  join j8_tk t2 on s.x + s.y = t2.unique1
where t1.f1 = 0;
select count(*) from j8_i4 t1
  left join lateral
    (select t1.f1, t3.g from generate_series(1, 1000) t3(g), j8_i4 t4) s(x, y) on true
  join j8_tk t2 on s.x + s.y = t2.unique1
where t1.f1 = 0;
reset enable_hashjoin;
reset enable_nestloop;
