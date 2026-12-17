-- P5-45: EXPLAIN ANALYZE loop counts of nodes under a correlated SubPlan
-- whose plan has a nested loop with an unparameterized inner side (ours
-- reads that inner side once per run of the join and replays it).
create table sp_o (k int);
insert into sp_o select g from generate_series(1, 30) g;
create table sp_r (r int, name text);
insert into sp_r values (1, 'a'), (2, 'b'), (3, 'c');
create table sp_i (k int, v int);
insert into sp_i select g % 30 + 1, g from generate_series(1, 300) g;
create index on sp_i (k);
analyze sp_o, sp_r, sp_i;
set enable_hashjoin = off;
set enable_mergejoin = off;
set enable_material = off;
set enable_bitmapscan = off;
explain (analyze, costs off, timing off, summary off, buffers off)
select k, (select min(v) from sp_r, sp_i where sp_i.k = sp_o.k and sp_r.name = 'b' and sp_i.v > sp_r.r) from sp_o;
explain (analyze, costs off, timing off, summary off, buffers off)
select k, (select count(*) from sp_r r1, sp_r r2, sp_i where sp_i.k = sp_o.k and r1.r = r2.r) from sp_o;
-- TPC-H Q2's shape: the inner side is itself a parameterized nested loop
-- over index scans
set enable_seqscan = off;
explain (analyze, costs off, timing off, summary off, buffers off)
select k, (select min(i2.v) from sp_r, sp_i i1, sp_i i2
           where i1.k = sp_o.k and i2.k = i1.v % 30 + 1 and sp_r.name = 'b' and i2.v > sp_r.r)
from sp_o;
reset enable_seqscan;
-- an empty outer side: the inner side never runs
explain (analyze, costs off, timing off, summary off, buffers off)
select k, (select min(v) from sp_r, sp_i where sp_i.k = sp_o.k and sp_r.name = 'z' and sp_i.v > sp_r.r) from sp_o;
drop table sp_o, sp_r, sp_i;
