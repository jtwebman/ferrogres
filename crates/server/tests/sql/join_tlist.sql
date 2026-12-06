-- P1-290: a join returns only the columns needed above it (attr_needed /
-- build_joinrel_tlist); EC join filter
-- operand order after check_index_predicates; a repeated semi join key;
-- presorted subquery merge keys; ANY-SubPlan strictness.
create table ta (unique1 int primary key, unique2 int, hundred int, f1 text);
insert into ta select g, (g * 7) % 100, g % 10, 'x' || g from generate_series(0, 99) g;
create table tb (unique1 int primary key, unique2 int, two int);
insert into tb select g, g % 50, g % 2 from generate_series(0, 49) g;
create table tc (q1 int, q2 int);
insert into tc values (1, 2), (2, 3), (3, 4), (4, 5);
analyze ta;
analyze tb;
analyze tc;
-- a join clause's columns stay below the join
explain (verbose, costs off)
select t2.unique1, t2.unique2 from ta t1
  left join tb t2 on t1.unique1 = t2.unique1
  left join tc t3 on true;
-- an outer join's ON columns are needed up to its scope
explain (verbose, costs off)
select t1.f1 from ta t1
  left join (tb t2 left join tc t3 on t2.unique2 = t3.q1) on t1.unique1 = t2.unique1
  left join tc t4 on t3.q2 = t4.q2;
-- a column a written qual reads above stays, though a constant class took it
explain (verbose, costs off)
select 1 from tc tt1
  inner join tc tt2 on (tt1.q1 = 1)
  left join tc tt3 on (tt3.q1 = 1)
  left join tc tt4 on (tt3.q1 = tt4.q1),
  lateral (select tt4.q1 as c0 from tc tt5 limit 1) ss1
where tt1.q1 = ss1.c0;
-- a join computing a PlaceHolderVar
explain (verbose, costs off)
select v.x, ss.k from (values (0), (1)) v(x)
  left join (select q1 as k, 666 as b from tc t1 left join tb t2 on t2.unique1 = t1.q1) ss
  on v.x = ss.k;
-- a relation with a partial index derived the join clause first
create table tp1 (id1 int, id2 int, primary key (id1, id2));
create table tp2 (id1 int, id2 int, primary key (id1, id2));
create unique index tp1_id2_idx on tp1 (id2) where id2 > 0;
explain (verbose, costs off) select * from tp1 inner join tp2 on tp1.id2 = tp2.id2;
-- a column twice in IN is one grouping key
explain (costs off)
select 1 from ta where (hundred, unique2) in (select two, two from tb);
-- a full merge join uses the subquery's own order
set enable_hashjoin = off;
explain (costs off)
select * from tc full join (select * from tb order by unique2 desc, two) s
  on tc.q1 = s.unique2 and tc.q1 = s.two;
select * from tc full join (select * from tb order by unique2 desc, two) s
  on tc.q1 = s.unique2 and tc.q1 = s.two order by 1, 3, 4, 5;
reset enable_hashjoin;
-- an ANY sublink proves its lefthand side's relation not null
explain (costs off)
select a.unique1, b.q1 from ta a left join tc b on a.unique1 = b.q1
  where (b.q2, random() > 0) = any (select unique2, random() > 0 from tb c where c.unique1 < b.q1);
