-- P5-12b: a partial merge join of a partial outer path and a non-partial
-- inner one, both sorted (joinpath.c sort_inner_and_outer's
-- try_partial_mergejoin_path), and an Incremental Sort below a Gather
-- Merge over a partial path presorted on the leading query pathkeys
-- (allpaths.c generate_useful_gather_paths), sorting on the columns the
-- join returns (TPC-H Q18). A sort below a Gather Merge names the
-- returned member of a class, not one only the join's clauses read.
create table gi1 (id int, cid int, x int) with (autovacuum_enabled = off);
insert into gi1 select g, g % 3000, g % 97 from generate_series(1, 30000) g;
create table gi2 (id int, name text) with (autovacuum_enabled = off, parallel_workers = 0);
insert into gi2 select g, 'c' || g from generate_series(1, 3000) g;
create table gi3 (id int primary key, y int) with (autovacuum_enabled = off);
insert into gi3 select g, g % 11 from generate_series(1, 30000) g;
analyze gi1, gi2, gi3;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set enable_hashjoin = off;
explain (costs off)
select gi2.id, gi1.id, gi3.y from gi1 join gi2 on gi1.cid = gi2.id
  join gi3 on gi3.id = gi1.id where gi1.x = 5 order by gi2.id, gi1.id;
select gi2.id, gi1.id, gi3.y from gi1 join gi2 on gi1.cid = gi2.id
  join gi3 on gi3.id = gi1.id where gi1.x = 5 and gi2.id < 400 order by gi2.id, gi1.id;
set enable_incremental_sort = off;
explain (costs off)
select gi2.id, gi1.id, gi3.y from gi1 join gi2 on gi1.cid = gi2.id
  join gi3 on gi3.id = gi1.id where gi1.x = 5 order by gi2.id, gi1.id;
reset enable_incremental_sort;
set enable_mergejoin = off;
set enable_hashjoin = on;
alter table gi2 reset (parallel_workers);
explain (costs off)
select gi2.id, gi1.x, gi3.y from gi1 join gi2 on gi1.cid = gi2.id
  join gi3 on gi3.id = gi1.id order by gi2.id, gi1.x;
