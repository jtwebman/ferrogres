-- P1-123: LATERAL in the join search (initsplan.c create_lateral_join_info,
-- joinrels.c join_is_legal's lateral checks: a LATERAL item is the inner
-- side of a nested loop over what it reads), quals pushed into subqueries
-- (allpaths.c set_subquery_pathlist), Memoize.
create table pk (id int primary key, grp int, val text);
create table pk2 (a int, b int, note text);
create index pk2_ab on pk2 (a, b);
create table tiny (z int);
create table small (x int, y int);
insert into pk select g, g % 50, 'v' || g from generate_series(1, 5000) g;
insert into pk2 select g % 1000, g % 37, 'n' || g from generate_series(1, 4000) g;
insert into tiny values (3), (14), (null), (700);
insert into small select g * 7, g % 5 from generate_series(1, 40) g;
analyze pk;
analyze pk2;
analyze tiny;
analyze small;
set enable_memoize = off;
set enable_mergejoin = off;

-- a multi-row VALUES reading an earlier item: nested loop, then an index
-- probe with its column
explain (costs off)
select pk.id, v.x from tiny t, pk join lateral (values (t.z), (t.z + 1)) v(x) on pk.id = v.x;
select pk.id, v.x from tiny t, pk join lateral (values (t.z), (t.z + 1)) v(x) on pk.id = v.x
order by 1, 2;
-- grouped LATERAL subqueries run per outer row with their parameters
explain (costs off)
select t.z, ss.m from tiny t, lateral (select sum(b) m from pk2 where pk2.a = t.z) ss;
select t.z, ss.m from tiny t, lateral (select sum(b) m from pk2 where pk2.a = t.z) ss
order by 1;
explain (costs off)
select t.z, ss.c from tiny t left join lateral
  (select count(*) c from pk2 where pk2.a = t.z) ss on true;
select t.z, ss.c from tiny t left join lateral
  (select count(*) c from pk2 where pk2.a = t.z) ss on true order by 1;
-- with a third relation joined to the outer side
explain (costs off)
select s.x, t.z, ss.m from small s, tiny t,
  lateral (select sum(b) m from pk2 where pk2.a = t.z) ss
where s.x = t.z;
select s.x, t.z, ss.m from small s, tiny t,
  lateral (select sum(b) m from pk2 where pk2.a = t.z) ss
where s.x = t.z order by 1;
-- quals on a subquery go into it
explain (costs off) select * from (select id, val from pk) ss where ss.id = 7;
select * from (select id, val from pk) ss where ss.id = 7;
explain (costs off)
select * from (select id, grp, val from pk where grp = 3) ss where ss.id < 200;
select * from (select id, grp, val from pk where grp = 3) ss where ss.id < 200 order by 1;
-- join clauses into a LATERAL subquery that reads their other relations
explain (costs off)
select t.z, ss.w, ss.val from tiny t left join lateral
  (select t.z + 1 as w, pk.id, pk.val from pk) ss on ss.id = t.z;
select t.z, ss.w, ss.val from tiny t left join lateral
  (select t.z + 1 as w, pk.id, pk.val from pk) ss on ss.id = t.z order by 1;
explain (analyze, costs off, summary off, timing off, buffers off)
select pk.id, v.x from tiny t, pk join lateral (values (t.z), (t.z + 1)) v(x) on pk.id = v.x;
