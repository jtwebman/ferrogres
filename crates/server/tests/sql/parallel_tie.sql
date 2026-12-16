-- P5-12a: Finalize Aggregate -> Gather within 1% of the plain Aggregate:
-- add_path keeps the parallel-safe plain one (parallel_safe tie-break).
create table dg (id bigint primary key, k int not null, pad text) with (autovacuum_enabled = off);
insert into dg select g, g % 1000, repeat('x', 100) from generate_series(1, 100000) g;
create index dg_k on dg (k);
analyze dg;
set enable_seqscan = off;
set enable_bitmapscan = off;
set parallel_setup_cost = 0;
explain (costs off) select count(*) from dg where k >= 0;
set parallel_setup_cost = 450;
explain (costs off) select count(*) from dg where k >= 0;
set parallel_setup_cost = 300;
explain (costs off) select count(*) from dg where k >= 0;
