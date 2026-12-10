-- P1-356 (qfuzz seed 10): a pulled-up subquery whose FROM is one join and
-- whose WHERE has a variable-free conjunct, under an inner join: the
-- conjunct is the subquery's gating qual, not the join's ON clause.
create table lj1 (id int, a int, d date);
insert into lj1 select g, g % 5, date '2024-01-01' + g from generate_series(1, 6) g;
create table lj2 (id int, a int);
insert into lj2 select g, g % 3 from generate_series(1, 4) g;
create table lj3 (id int);
insert into lj3 select generate_series(1, 3);
analyze lj1;
analyze lj2;
analyze lj3;
-- the fuzzer's query
set enable_nestloop = off;
with w0 as not materialized (select date '2024-01-01' as c0
  from (lj1 as x1 left join lateral (select x1.d as c0 from lj2 as x2) as q4 on true)
  where false)
select 'a' as c0 from lj3 as x6
having (not exists (select 1.00 as c0 from (w0 as x12 join w0 as x13 on true)));
explain (verbose, costs off)
with w0 as not materialized (select date '2024-01-01' as c0
  from (lj1 as x1 left join lateral (select x1.d as c0 from lj2 as x2) as q4 on true)
  where false)
select 'a' as c0 from lj3 as x6
having (not exists (select 1.00 as c0 from (w0 as x12 join w0 as x13 on true)));
reset enable_nestloop;
-- minimized: WHERE false of a LEFT JOIN subquery under JOIN ... ON true
select count(*) from (select 1 from lj1 x1 left join lj2 x2 on true where false) a
  join lj3 on true;
explain (costs off)
select count(*) from (select 1 from lj1 x1 left join lj2 x2 on true where false) a
  join lj3 on true;
select exists (select 1 from (select 1 from lj1 x1 left join lj2 x2 on true where false) a
  join (select 1 from lj1 x1 left join lj2 x2 on true where false) b on true);
-- a stable gating qual must not replace the ON clause (inner and left)
select count(*) from (select 1 from lj1 x1 join lj2 x2 on x1.a = x2.a
  where now() is not null) a join lj3 on true;
explain (costs off)
select count(*) from (select 1 from lj1 x1 join lj2 x2 on x1.a = x2.a
  where now() is not null) a join lj3 on true;
select count(*) from (select 1 from lj1 x1 left join lj2 x2 on x1.a = x2.a
  where now() is not null) a join lj3 on true;
explain (costs off)
select count(*) from (select 1 from lj1 x1 left join lj2 x2 on x1.a = x2.a
  where now() is not null) a join lj3 on true;
-- under the nullable side of an outer join
select count(*) from lj3 left join ((select 1 from lj1 x1 left join lj2 x2
  on x1.a = x2.a where false) a join lj2 b on true) on true;
explain (costs off)
select count(*) from lj3 left join ((select 1 from lj1 x1 left join lj2 x2
  on x1.a = x2.a where false) a join lj2 b on true) on true;
