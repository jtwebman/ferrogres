-- P1-308: parameterized join paths. A join relation's paths can need
-- rows of relations outside it (required outer relations), so a nested
-- loop's inner side is a parameterized join: below a LEFT join (its ON
-- clauses enforced inside the join, once), and star schemas (an index on
-- columns joined to two other tables).
create table pjf (a int, b int, c int, d int, e int, u int);
insert into pjf select g, g % 100, g % 1000, (g / 1000) % 10, g % 10, g
  from generate_series(1, 10000) g;
create index pjf_a on pjf (a);
create index pjf_b on pjf (b);
create index pjf_cd on pjf (c, d);
create index pjf_cu on pjf (c, u);
create table pjd (k int, v int, w int);
insert into pjd select g, g % 3, g % 7 from generate_series(1, 30) g;
create table pjs (q1 int, q2 int);
insert into pjs values (123, 1), (456, 2), (5123, 3), (4567, 4), (9123, 5);
analyze pjf;
analyze pjd;
analyze pjs;
-- star schema: the fact table's index scan reads both dimensions
explain (costs off)
select * from pjf, pjs x, pjs y
where pjf.c = x.q1 and pjf.u = y.q1 and x.q2 = 1 and y.q2 = 3;
select * from pjf, pjs x, pjs y
where pjf.c = x.q1 and pjf.u = y.q1 and x.q2 = 1 and y.q2 = 3;
-- a LEFT join's nullable side is a join parameterized by the LHS; the ON
-- clause on the inner pair is the parameterized join's filter
explain (costs off)
select * from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e = t3.e
where t1.a = 1;
select count(*), sum(t2.a), sum(t3.a) from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e = t3.e
where t1.a = 1;
explain (costs off)
select * from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e + t2.e = t3.e
where t1.a = 1;
select count(*), sum(t2.a), sum(t3.a) from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e + t2.e = t3.e
where t1.a = 1;
-- unmatched outer rows are null-extended, not dropped
select t1.a, t2.a, t3.a from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e + 100 = t3.e
where t1.a < 3 order by 1, 2, 3;
-- parameterized by two outer relations (the RIGHT join's LHS and an
-- inner join partner)
explain (costs off)
select b.a from
  pjf a join pjf b on a.a = b.c
  left join pjf c on b.a = 42 and c.b = a.b
  join pjs i1 on b.c = i1.q1
  right join pjs i2 on i2.q1 = b.u
  order by 1;
select b.a from
  pjf a join pjf b on a.a = b.c
  left join pjf c on b.a = 42 and c.b = a.b
  join pjs i1 on b.c = i1.q1
  right join pjs i2 on i2.q1 = b.u
  order by 1;
-- a join clause from above the LEFT join stays above it
select count(*), sum(t2.a) from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b
where t1.a < 5 and coalesce(t3.e, 0) = t1.e;
-- equivalence classes across a parameterized join: enforced once
explain (costs off)
select * from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e = t3.e and t1.c = t2.c
where t1.a = 1;
select count(*), sum(t2.a), sum(t3.a) from pjf t1 left join
  (pjf t2 join pjf t3 on t2.c = t3.a)
  on t1.b = t2.b and t1.e = t3.e and t1.c = t2.c
where t1.a < 300;
