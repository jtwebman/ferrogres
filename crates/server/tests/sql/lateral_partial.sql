-- P1-295: a join may form while a LATERAL item still needs a relation
-- outside it (join_is_legal's lateral checks, min_join_parameterization);
-- the outstanding relation joins later as the outer side of a nested loop.
create table la (a int, b int);
insert into la select g, g % 3 from generate_series(1, 4) g;
create table lb (c int, d int);
insert into lb select g, g % 2 from generate_series(1, 3) g;
create table lc (e int, f text);
insert into lc select g, 'v' || g from generate_series(1, 5) g;
analyze la;
analyze lb;
analyze lc;
-- the sqljson_jsontable shape: a function reading two FROM items
explain (costs off)
select * from generate_series(1, 3) x, generate_series(1, 3) y,
  lateral (select x + y as s, g from generate_series(1, x * y) g) f;
select * from generate_series(1, 3) x, generate_series(1, 3) y,
  lateral (select x + y as s, g from generate_series(1, x * y) g) f;
-- tables on both sides, in other FROM orders
explain (costs off)
select la.a, lb.c, f.g from la, lb, lateral generate_series(la.a, la.a + lb.c) f(g)
order by 1, 2, 3;
select la.a, lb.c, f.g from la, lb, lateral generate_series(la.a, la.a + lb.c) f(g)
order by 1, 2, 3;
explain (costs off)
select la.a, lb.c, f.g from lb, la, lateral generate_series(la.a, la.a + lb.c) f(g)
order by 1, 2, 3;
select la.a, lb.c, f.g from lb, la, lateral generate_series(la.a, la.a + lb.c) f(g)
order by 1, 2, 3;
explain (costs off)
select la.a, lb.c, f.g from la, lateral generate_series(la.a, la.a + 1) f(g), lb,
  lateral generate_series(f.g, f.g + lb.d) h(i)
order by 1, 2, 3;
-- with a join clause to a third table
explain (costs off)
select la.a, lb.c, lc.f, f.g from la, lb, lc,
  lateral generate_series(la.a, lb.c + 2) f(g)
where lc.e = f.g order by 1, 2, 3, 4;
select la.a, lb.c, lc.f, f.g from la, lb, lc,
  lateral generate_series(la.a, lb.c + 2) f(g)
where lc.e = f.g order by 1, 2, 3, 4;
-- a LATERAL subquery reading two items, and a chain (indirect reference)
explain (costs off)
select la.a, lb.c, s.e, t.v from la, lb,
  lateral (select lc.e from lc where lc.e = la.a + lb.d) s,
  lateral (select s.e * 10 + la.b as v) t
order by 1, 2, 3;
select la.a, lb.c, s.e, t.v from la, lb,
  lateral (select lc.e from lc where lc.e = la.a + lb.d) s,
  lateral (select s.e * 10 + la.b as v) t
order by 1, 2, 3;
-- LEFT JOIN LATERAL reading its LHS and an item outside the join
explain (costs off)
select la.a, lb.c, f.g from lb, la
  left join lateral (select g from generate_series(1, la.b + lb.d) g where g > 1) f on true
order by 1, 2, 3;
select la.a, lb.c, f.g from lb, la
  left join lateral (select g from generate_series(1, la.b + lb.d) g where g > 1) f on true
order by 1, 2, 3;
-- the outstanding relation on the nullable side of an outer join
explain (costs off)
select la.a, lb.c, f.g from la left join lb on la.b = lb.d,
  lateral generate_series(la.a, la.a + coalesce(lb.c, 0)) f(g)
order by 1, 2, 3;
select la.a, lb.c, f.g from la left join lb on la.b = lb.d,
  lateral generate_series(la.a, la.a + coalesce(lb.c, 0)) f(g)
order by 1, 2, 3;
select la.a, lb.c, s.x from la
  left join (lb cross join lateral (select la.a * lb.c as x) s0) on la.b = lb.d
  cross join lateral (select coalesce(s0.x, -1) + lb.c as x) s
order by 1, 2, 3;
-- PlaceHolderVars: a pulled-up subquery's non-strict outputs read laterally
-- (ponytail: no memoize here, its PlaceHolderVar key isn't estimated)
set enable_memoize = off;
explain (costs off)
select la.a, ss.y, f.g from la
  left join (select lb.c, coalesce(lb.d, 7) as y from lb) ss on la.b = ss.c,
  lc, lateral (select g from generate_series(lc.e, lc.e + coalesce(ss.y, 0)) g) f
where lc.e < 3 order by 1, 2, 3;
reset enable_memoize;
select la.a, ss.y, f.g from la
  left join (select lb.c, coalesce(lb.d, 7) as y from lb) ss on la.b = ss.c,
  lc, lateral (select g from generate_series(lc.e, lc.e + coalesce(ss.y, 0)) g) f
where lc.e < 3 order by 1, 2, 3;
explain (costs off)
select la.a, lb.c, ss.z from la, lb
  left join lateral (select la.a + lb.c as z, lc.e from lc where lc.e = lb.c) ss on true
order by 1, 2, 3;
select la.a, lb.c, ss.z from la, lb
  left join lateral (select la.a + lb.c as z, lc.e from lc where lc.e = lb.c) ss on true
order by 1, 2, 3;
select la.a, ss.z, f.g from la
  left join (select lb.c, la2.a + lb.c as z from lb, la la2 where la2.a = lb.c) ss
    on la.a = ss.c,
  lateral generate_series(1, coalesce(ss.z, 0) + la.b) f(g)
order by 1, 2, 3;
-- semi join whose RHS reads two outer items
explain (costs off)
select la.a, lb.c from la, lb
where exists (select 1 from generate_series(1, la.a + lb.c) g where g = 3)
order by 1, 2;
select la.a, lb.c from la, lb
where exists (select 1 from generate_series(1, la.a + lb.c) g where g = 3)
order by 1, 2;
-- two LATERAL items each reading two outer items
explain (costs off)
select la.a, lb.c, f.g, h.i from la, lb,
  lateral generate_series(la.a, la.a + lb.d) f(g),
  lateral generate_series(lb.c, f.g + la.b) h(i)
order by 1, 2, 3, 4;
select la.a, lb.c, f.g, h.i from la, lb,
  lateral generate_series(la.a, la.a + lb.d) f(g),
  lateral generate_series(lb.c, f.g + la.b) h(i)
order by 1, 2, 3, 4;
-- a hash join inside the side rescanned per row of the outstanding item
select count(*), sum(f.g * lc.e) from la, lb, lc,
  lateral generate_series(lb.c, la.a + lb.c) f(g)
where lc.e = f.g + lb.d;
select count(*), sum(f.g * x.e) from lb, lc x, la, lc y,
  lateral (select g from generate_series(y.e, la.a + lb.c) g where g <> x.e) f
where x.e = y.e + 1;
-- a Memoize key the outer side doesn't have: the upper nested loop's parameter
create table la2 as select * from la union all select * from la;
create table lb2 as select * from lb union all select * from lb;
analyze la2;
analyze lb2;
explain (costs off)
select la2.a, lb2.c, f.g from lb2, la2
  left join lateral (select g from generate_series(1, la2.b + lb2.d) g where g > 1) f on true;
select la2.a, lb2.c, f.g from lb2, la2
  left join lateral (select g from generate_series(1, la2.b + lb2.d) g where g > 1) f on true
order by 1, 2, 3;
