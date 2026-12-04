-- P1-211: outer joins reordered by the outer-join identities
-- (initsplan.c make_outerjoininfo, joinrels.c join_is_legal):
-- (A ⟕ B) ⋈ C = (A ⋈ C) ⟕ B, (A ⟕ B) ⟕ C = (A ⟕ C) ⟕ B, and
-- (A ⟕ B) ⟕ C on Pbc = A ⟕ (B ⟕ C) when Pbc is strict for B.
-- Reordered joins must give the same rows: NULL-extension in every shape.
create table oj1 (a int, b int);
create table oj2 (a int, b int);
create table oj3 (a int, b int not null);
create table oj4 (a int, b int);
insert into oj1 values (1, 1), (2, 2), (3, null), (null, 4);
insert into oj2 values (1, 1), (2, null), (4, 4), (null, null);
insert into oj3 values (2, 2), (3, 3), (4, 4);
insert into oj4 values (1, 1), (2, 2), (4, null);
analyze oj1;
analyze oj2;
analyze oj3;
analyze oj4;
-- predicate.sql: identity 3 through a strict ON qual
explain (costs off) select * from oj1 t1
  left join oj1 t2 on true
  left join oj3 t3 on t2.a = t3.a
  left join oj1 t4 on t3.b is not null;
select * from oj1 t1
  left join oj1 t2 on true
  left join oj3 t3 on t2.a = t3.a
  left join oj1 t4 on t3.b is not null
  order by 1, 2, 3, 4, 5, 6, 7, 8;
-- not strict for t3: no identity 3
explain (costs off) select * from oj1 t1
  left join oj1 t2 on true
  left join oj3 t3 on t2.a = t3.a
  left join oj1 t4 on t3.b is null;
select * from oj1 t1
  left join oj1 t2 on true
  left join oj3 t3 on t2.a = t3.a
  left join oj1 t4 on t3.b is null
  order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on coalesce(t2.b, 2) = t3.b
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b is not distinct from t3.a
  order by 1, 2, 3, 4, 5, 6;
-- identity 3 chains
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  left join oj4 t4 on t3.b = t4.a
  order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from oj1 t1
  left join (oj2 t2 left join oj3 t3 on t2.b = t3.a) on t1.a = t2.a
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join (oj2 t2 left join oj3 t3 on t2.b = t3.a) on t1.a = t3.b
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join (oj2 t2 left join oj3 t3 on t2.b = t3.a or t3.a is null)
    on t1.a = t2.a
  order by 1, 2, 3, 4, 5, 6;
-- identity 2: two LEFT joins off the same side
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t1.b = t3.a
  order by 1, 2, 3, 4, 5, 6;
-- identity 1: an inner join commutes with a LEFT join
explain (costs off) select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  join oj4 t4 on t1.b = t4.b;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  join oj4 t4 on t1.b = t4.b
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  join oj4 t4 on coalesce(t2.b, 0) = coalesce(t4.b, 0)
  order by 1, 2, 3, 4, 5, 6;
-- RIGHT joins
select * from oj2 t2
  right join oj1 t1 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  order by 3, 4, 1, 2, 5, 6;
select * from oj3 t3
  right join (oj2 t2 right join oj1 t1 on t1.a = t2.a) on t2.b = t3.a
  order by 5, 6, 3, 4, 1, 2;
-- FULL joins stay put
select * from oj1 t1
  full join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join (oj2 t2 full join oj3 t3 on t2.a = t3.a) on t1.a = t2.a
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  full join oj3 t3 on t2.b = t3.a
  order by 1, 2, 3, 4, 5, 6;
-- WHERE quals on a nullable side: strict ones make inner joins, others
-- wait for the null-extension
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  where t3.b is null
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  where t2.b is null
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  where coalesce(t3.b, t2.a, -1) < 3
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  where t3.b > 2
  order by 1, 2, 3, 4, 5, 6;
-- a qual between the two outer joins (a subquery's WHERE) keeps them in
-- order
select * from oj1 t1
  left join (select t2.a, t3.b from oj2 t2 left join oj3 t3 on t2.b = t3.a
             where t3.b is null) ss on t1.a = ss.a
  order by 1, 2, 3, 4;
select * from oj1 t1
  left join (select t2.a, t3.b from oj2 t2 left join oj3 t3 on t2.b = t3.a
             where coalesce(t3.b, 0) = 0 offset 0) ss on t1.a = ss.a
  order by 1, 2, 3, 4;
-- ON quals of the outer join reading one side only
select * from oj1 t1
  left join oj2 t2 on t1.a = 1
  left join oj3 t3 on t2.b = t3.a
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on t2.a = 1
  left join oj3 t3 on t2.b = t3.a and t1.a = 2
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join oj2 t2 on false
  left join oj3 t3 on t2.b = t3.a
  order by 1, 2, 3, 4, 5, 6;
-- inner joins inside a nullable side
select * from oj1 t1
  left join (oj2 t2 join oj3 t3 on t2.a = t3.a) on t1.a = t2.b
  left join oj4 t4 on t3.b = t4.a
  order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from oj1 t1
  left join (oj2 t2 join oj3 t3 on true) on t1.a = t2.b and t3.a = 3
  order by 1, 2, 3, 4, 5, 6;
-- placeholders from a pulled-up subquery on a nullable side
select * from oj1 t1
  left join (select t2.a, coalesce(t2.b, 0) as c, 1 as one from oj2 t2) ss
    on t1.a = ss.a
  left join oj3 t3 on ss.c = t3.a
  order by 1, 2, 3, 4, 5, 6, 7;
select * from oj1 t1
  left join (select t2.a, t2.b is null as n from oj2 t2) ss on t1.a = ss.a
  left join oj3 t3 on ss.n
  order by 1, 2, 3, 4, 5, 6;
-- LATERAL references
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join lateral (select t3.b, t2.b as x from oj3 t3 where t3.a = t2.b) ss
    on true
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join lateral (select t2.a, t1.b as x from oj2 t2 where t2.a = t1.a
                     offset 0) ss on true
  left join oj3 t3 on ss.x = t3.a
  order by 1, 2, 3, 4, 5, 6;
-- semi and anti joins next to outer joins
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  where exists (select 1 from oj3 t3 where t3.a = t2.b)
  order by 1, 2, 3, 4;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  where not exists (select 1 from oj3 t3 where t3.a = t2.b)
  order by 1, 2, 3, 4;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  where not exists (select 1 from oj3 t3 where t3.a = t1.b)
  order by 1, 2, 3, 4;
select * from oj1 t1
  left join (select * from oj2 t2
             where exists (select 1 from oj3 t3 where t3.a = t2.b)) ss
    on t1.a = ss.a
  order by 1, 2, 3, 4;
-- variable-free ON conjuncts
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  join oj4 t4 on false
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join (oj2 t2 join oj3 t3 on 1 = 0) on t1.a = t2.a
  order by 1, 2, 3, 4, 5, 6;
select count(*) from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  join oj4 t4 on true;
-- bigger: inner and outer joins mixed
select * from oj1 t1
  join oj4 t4 on t1.a = t4.a
  left join oj2 t2 on t4.b = t2.a
  left join oj3 t3 on t2.b = t3.a
  left join oj1 t5 on t3.b = t5.b and t1.a = t5.a
  order by 1, 2, 3, 4, 5, 6, 7, 8, 9, 10;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t1.b = t3.a
  left join oj4 t4 on t2.b = t4.a and t3.b = t4.b
  order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from oj1 t1
  left join oj2 t2 on t1.a = t2.a
  left join oj3 t3 on t2.b = t3.a
  left join oj4 t4 on t3.b = t4.a
  where coalesce(t4.b, t2.a, 0) <> 1
  order by 1, 2, 3, 4, 5, 6, 7, 8;
-- an IS NULL above a LEFT join made an anti join is redundant: it must
-- not filter the anti join's nullable side
select count(*) from (oj3 t2 left join oj4 t3 on t2.b = t3.a and t2.b > 1)
  join oj1 t4 on t3.a is null;
select * from (oj3 t2 left join oj4 t3 on t2.b = t3.a)
  join oj1 t4 on t3.a is null and t4.a = t2.a
  order by 1, 2, 3, 4, 5, 6;
select * from oj1 t1
  left join (oj3 t2 left join oj4 t3 on t3.a = t2.a) on t1.a = t2.b
  left join oj2 t4 on t3.a is null
  order by 1, 2, 3, 4, 5, 6, 7, 8;
