-- P1-123: FROM subqueries pulled up into the query (prepjointree.c
-- pull_up_simple_subquery, is_simple_subquery's LATERAL rules), one-row
-- VALUES (pull_up_simple_values), join clauses of non-pushdown-safe
-- LATERAL subqueries as filters on their scan, nested IN sublinks.
create table pa (id int primary key, grp int, ten int, val text);
create table pb (a int, b int, note text);
create index pb_a on pb (a);
create table pc (x int, y int);
insert into pa select g, g % 50, g % 10, 'v' || g from generate_series(1, 2000) g;
insert into pb select g % 500, g % 37, 'n' || g from generate_series(1, 3000) g;
insert into pc select g * 7, g % 5 from generate_series(1, 40) g;
analyze pa;
analyze pb;
analyze pc;
set enable_mergejoin = off;

-- a LATERAL subquery under a LEFT JOIN: strict outputs, pulled up
explain (costs off)
select t1.ten, x from pa t1 left join lateral
  (select t1.ten + t2.b as x, t2.a from pb t2 offset 0) ss on t1.id = ss.a;
explain (costs off)
select t1.ten, x from pa t1 left join lateral
  (select t1.ten + t2.b as x, t2.a from pb t2) ss on t1.id = ss.a;
select t1.ten, sum(x) from pa t1 left join lateral
  (select t1.ten + t2.b as x, t2.a from pb t2) ss on t1.id = ss.a
group by t1.ten order by t1.ten;
-- plain subqueries join the level
explain (costs off)
select * from pc join (select * from pa where pa.grp = 3) s on s.id = pc.x;
select * from pc join (select * from pa where pa.grp = 3) s on s.id = pc.x order by 1;
explain (costs off)
select count(*) from (select pa.id, pb.b from pa join pb on pa.id = pb.a) s, pc
where s.b = pc.y;
select count(*) from (select pa.id, pb.b from pa join pb on pa.id = pb.a) s, pc
where s.b = pc.y;
-- on the nullable side, its WHERE goes into the ON clause
explain (costs off)
select pc.x, s.val from pc left join (select * from pa where grp < 10) s on s.id = pc.x;
select pc.x, s.val from pc left join (select * from pa where grp < 10) s on s.id = pc.x
order by 1;
-- a non-strict output read above the outer join stays a subquery
explain (costs off)
select pc.x, s.c from pc left join
  (select id, coalesce(grp, 0) as c from pa) s on s.id = pc.x
where s.c is null;
select pc.x, s.c from pc left join
  (select id, coalesce(grp, 0) as c from pa) s on s.id = pc.x
where s.c is null order by 1;
-- a FROM-less subquery under an inner join vanishes
explain (costs off)
select pc.*, pa.id from pc left join (pa join (select 123 as k) ss on pa.id = k) on pc.y = pa.grp;
-- one-row VALUES reading an earlier item
explain (costs off)
select count(*) from pa a, pb b join lateral (values (a.id)) ss(x) on b.a = ss.x;
select count(*) from pa a, pb b join lateral (values (a.id)) ss(x) on b.a = ss.x;
explain (costs off)
select count(*) from pa a, pb b join lateral (values (a.id), (-1)) ss(x) on b.a = ss.x;
-- grouping sets: outputs stay apart
select x, y from (select ten as x, ten as y from pa) as t
group by grouping sets (x, y) order by 1, 2;
-- a non-pushdown-safe LATERAL subquery: the join clause filters its scan
explain (costs off)
select count(*), avg(s.t1g) from pa t1 left join lateral
  (select t1.grp as t1g, * from pa t2 where t2.id < 4 offset 0) s
  on t1.grp = s.grp
where t1.id < 10;
select count(*), avg(s.t1g) from pa t1 left join lateral
  (select t1.grp as t1g, * from pa t2 where t2.id < 4 offset 0) s
  on t1.grp = s.grp
where t1.id < 10;
explain (costs off)
select * from pc t1 join
  (pc t2 cross join lateral
     (select y from pc where x < t1.x union all select y from pc where x < t1.x) s)
  on t1.x = s.y + t1.x;
select * from pc t1 join
  (pc t2 cross join lateral
     (select y from pc where x < t1.x union all select y from pc where x < t1.x) s)
  on t1.x = s.y + t1.x;
-- an IN inside the tested expression of another IN
explain (costs off)
select * from pc where
  (case when x in (select id from pa) then y else null end) in (select ten from pa b);
select * from pc where
  (case when x in (select id from pa) then y else null end) in (select ten from pa b)
order by 1;
-- PlaceHolderVars: outputs read above the outer join nulling them
explain (costs off)
select * from pc a left join (pc b join (select 14 as k) ss on b.x = k) on a.y = b.y
order by 1, 2, 3, 4;
select * from pc a left join (pc b join (select 14 as k) ss on b.x = k) on a.y = b.y
order by 1, 2, 3, 4;
explain (verbose, costs off)
select a.x, s.* from pc a left join
  (select x, x + 1 as x1, 7 as seven, coalesce(y, 0) as cy from pc) s on a.y * 7 = s.x
order by 1, 2;
select a.x, s.* from pc a left join
  (select x, x + 1 as x1, 7 as seven, coalesce(y, 0) as cy from pc) s on a.y * 7 = s.x
order by 1, 2;
-- read in WHERE above the (reduced) outer join, and at the scan
explain (costs off)
select a.x from pc a left join (select x, (y is not null) as yn from pc) s on a.y * 7 = s.x
where s.yn order by 1;
select a.x from pc a left join (select x, (y is not null) as yn from pc) s on a.y * 7 = s.x
where s.yn order by 1;
-- variable-free outputs in FULL JOIN quals
explain (costs off)
select * from (select x, y as n from pc where x < 30) s1
  full join (select x, 2 as n from pc where x < 15) s2 on s1.n = s2.n
order by 1, 2, 3, 4;
select * from (select x, y as n from pc where x < 30) s1
  full join (select x, 2 as n from pc where x < 15) s2 on s1.n = s2.n
order by 1, 2, 3, 4;
-- one-row VALUES under a FULL JOIN: Results
explain (costs off)
select * from (values (0)) v(p) full join (values (100)) w(p) using (p);
select * from (values (0)) v(p) full join (values (100)) w(p) using (p);
-- grouping sets over distinct plain columns
explain (costs off)
select x, y from (select x, y from pc) t group by grouping sets (x, y) order by 1, 2;
