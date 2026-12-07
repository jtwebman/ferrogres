-- P1-311: Memoize over a LATERAL subquery (cache keys: its join clauses'
-- outer sides, then its lateral references; an anti join with a unique
-- inner side), join clauses moved into a LATERAL join relation, the
-- orientation of class-made clauses in parameterized scans, a Sort's
-- computed keys in EXPLAIN VERBOSE, quals of UNION ALL members reading
-- only LATERAL relations, and views' FOR UPDATE.
create table tab_anti (a int, b boolean);
insert into tab_anti select i % 3, false from generate_series(1, 100) i;
analyze tab_anti;
explain (costs off)
select count(*) from tab_anti t1 left join
lateral (select distinct on (a) a, b, t1.a as x from tab_anti t2) t2
on t1.a + 1 = t2.a
where t2.a is null;
select count(*) from tab_anti t1 left join
lateral (select distinct on (a) a, b, t1.a as x from tab_anti t2) t2
on t1.a + 1 = t2.a
where t2.a is null;
explain (costs off)
select * from tab_anti t1 where t1.a in
 (select a from tab_anti t2 where t2.b in
  (select t1.b from tab_anti t3 where t2.a > 1 offset 0));
create table big (u1 int primary key, u2 int unique, four int, ten int, th int);
insert into big select g, 10001 - g, g % 4, g % 10, g % 1000 from generate_series(1, 10000) g;
create index big_th on big (th);
create table sm (u1 int primary key, ten int);
insert into sm select g, g % 10 from generate_series(1, 1000) g;
analyze big;
analyze sm;
set enable_mergejoin = off;
set enable_hashjoin = off;
explain (costs off)
select * from big a, sm b where a.u2 = b.u1 and a.four = b.ten and a.th < 4;
explain (costs off)
select * from sm where (u1, ten) in (values (1, 1), (20, 0), (99, 9), (17, 99));
explain (costs off)
select * from sm where (u1, ten) in (select u2, four from big where th < 4);
reset enable_mergejoin;
reset enable_hashjoin;
explain (verbose, costs off)
select * from sm a left join sm b on a.u1 = coalesce(b.u1, 1)
where coalesce(b.u1, 1) > 0;
explain (costs off)
select * from sm i4, lateral (select i4.u1 > 1 as b, 1 as id from tab_anti t1
  union all select true as b, 2 as id) as t2
where b and i4.ten >= 0;
explain (costs off)
select * from sm i4, lateral (select i4.u1 > 1 as b, 1 as id
  from (select random() order by 1) as t1
  union all select true as b, 2 as id) as t2
where b and i4.ten >= 0;
create view locked_v as
select * from (select * from sm), big as unnamed_subquery
  where ten = th
  for update of unnamed_subquery;
select pg_get_viewdef('locked_v'::regclass);
create view locked_v2 as select * from sm x for share of x nowait;
select pg_get_viewdef('locked_v2'::regclass);
select count(*) from locked_v2;
-- a rule action's FOR UPDATE: its row marks follow the action's range
-- table into the rewritten query
create table rules_base(f1 int, f2 int);
insert into rules_base values (1, 2), (11, 12);
create rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 1 for update;
update rules_base set f2 = f2 + 1;
create or replace rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 11 for update of rules_base;
update rules_base set f2 = f2 + 1;
select pg_get_ruledef(oid) from pg_rewrite where rulename = 'r1';
create or replace rule r1 as on update to rules_base do instead
  select * from rules_base where f1 = 11 for update of old;
drop table rules_base;
