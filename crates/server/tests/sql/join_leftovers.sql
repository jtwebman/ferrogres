-- P1-312: join planner leftovers. A gating Result for variable-free quals
-- of a nested join problem, foreign key join selectivity, an upper outer
-- join commuting with lower ones, Sort inputs computing merge keys,
-- GROUP BY () without aggregates, and semi join unique-ification.
create table jl (f1 int);
insert into jl values (0), (123456), (-123456), (2147483647), (-2147483647);
create table jo (unique1 int, unique2 int, two int, ten int, hundred int);
insert into jo select g, (g * 7) % 1000, g % 2, g % 10, g % 100
  from generate_series(0, 999) g;
create unique index jo_u1 on jo (unique1);
analyze jl;
analyze jo;
-- a variable-free qual of the inner join under a FULL join: a gating Result
explain (costs off)
select * from (jl a join jl b on a.f1 = b.f1 and a.f1 = (select 1))
  full join jl c on c.f1 = a.f1
  where coalesce(c.f1, a.f1) = 0;
select * from (jl a join jl b on a.f1 = b.f1 and a.f1 = (select 1))
  full join jl c on c.f1 = a.f1
  where coalesce(c.f1, a.f1) = 0;
-- the upper LEFT join reads both sides of a lower one that commuted below
-- another: it waits for both
explain (costs off)
select * from jo t1
    left join jo t2 on t1.unique1 = t2.unique1
    left join jo t3 on t2.unique1 = t3.unique1
    left join (jo t4 join jo t5 on t4.ten = t5.ten)
      on t3.unique1 = t5.unique1 and t3.hundred = t4.unique1 + t5.two
         and t2.unique2 = t4.unique2
where t1.unique1 < 1;
-- multi-column foreign key with a constant qual
begin;
create table fkest (x integer, x10 integer, x10b integer, x100 integer);
insert into fkest select x, x/10, x/10, x/100 from generate_series(1,1000) x;
create unique index on fkest(x, x10, x100);
analyze fkest;
alter table fkest add constraint fk
  foreign key (x, x10b, x100) references fkest (x, x10, x100);
explain (costs off)
select * from fkest f1
  join fkest f2 on (f1.x = f2.x and f1.x10 = f2.x10b and f1.x100 = f2.x100)
  join fkest f3 on f1.x = f3.x
  where f1.x100 = 2;
rollback;
-- GROUP BY () without aggregates: one row, the input never read
explain (costs off)
select 1 from jl t1 left join jl t2 on t1.f1 = t2.f1 where t1.f1 = 1 group by ();
select 1 from jl where false group by ();
select 1 from jl group by ();
-- a semi join's RHS keys equated to constants aren't unique-ified
begin;
create temp table t (a int unique, b int);
insert into t values (1, 2);
explain (verbose, costs off)
select t1.a from t t1
  left join t t2 on t1.a = t2.a
       join t t3 on true
where exists (select 1 from t t4
                join t t5 on t4.b = t5.b
                join t t6 on t5.b = t6.b
              where t1.a = t4.a and t3.a = t5.a and t4.a = 1);
rollback;
begin;
create temp table t (a int, b int);
insert into t values (1, 2);
explain (costs off)
select * from t t1, t t2 where exists
  (select 1 from t t3 where t1.a = t3.a and t2.b = t3.b and t3.a = 1 and t3.b = 2);
select * from t t1, t t2 where exists
  (select 1 from t t3 where t1.a = t3.a and t2.b = t3.b and t3.a = 1 and t3.b = 2);
rollback;
drop table jl, jo;
