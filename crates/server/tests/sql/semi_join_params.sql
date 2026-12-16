-- P5-12b: semi joins from EXISTS with a correlation equality (an
-- equivalence class with the outer join columns) and a non-equality.
-- (1) The WHERE conjuncts are below the pulled-up semi join (stock's
-- newf), so their class members come first: the semi join's class clause
-- is the first outer member's, the one the inner index scan uses (no
-- redundant Join Filter; its selectivity gives the rows). (2) A semi
-- join that can't be unique-ified (the <>) counts its RHS as one row in
-- the loop count of a table parameterized by it
-- (adjust_rowcount_for_semijoins), so that table's index scan is
-- parameterized by the LHS table (TPC-H Q21's orders).
create table su1 (id int, k int, v int) with (autovacuum_enabled = off);
insert into su1 select g, g % 3000, g % 7 from generate_series(1, 30000) g;
create table su2 (k int primary key, s char) with (autovacuum_enabled = off);
insert into su2 select g, case when g % 2 = 0 then 'F' else 'O' end from generate_series(0, 29999) g;
create table su3 (k int, v int) with (autovacuum_enabled = off);
insert into su3 select g % 3000, g % 5 from generate_series(1, 30000) g;
create index on su3 (k);
create table su4 (k int, v int) with (autovacuum_enabled = off);
insert into su4 select g % 30, g % 5 from generate_series(1, 30000) g;
create index on su4 (k);
analyze su1, su2, su3, su4;
set max_parallel_workers_per_gather = 0;
explain (costs off) select count(*) from su1, su2 where su2.k = su1.k and su2.s = 'F' and su1.id < 100
  and exists (select 1 from su3 where su3.k = su1.k and su3.v <> su1.v);
select count(*) from su1, su2 where su2.k = su1.k and su2.s = 'F' and su1.id < 100
  and exists (select 1 from su3 where su3.k = su1.k and su3.v <> su1.v);
set enable_mergejoin = off;
set enable_hashjoin = off;
explain (costs off) select count(*) from su1, su2 where su2.k = su1.k and su1.id < 1000
  and exists (select 1 from su4 where su4.k = su1.k and su4.v <> su1.v);
select count(*) from su1, su2 where su2.k = su1.k and su1.id < 1000
  and exists (select 1 from su4 where su4.k = su1.k and su4.v <> su1.v);
