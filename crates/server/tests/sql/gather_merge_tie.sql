-- P5-12a: GROUP BY + ORDER BY with parallel costs zeroed: the Gather
-- Merge over the sorted Partial HashAggregate is fuzzily as cheap as the
-- Gather and has the group pathkeys, so the partially grouped rel's
-- add_path drops the Gather (no Sort over Gather).
create table dg (id bigint primary key, k int not null, pad text) with (autovacuum_enabled = off);
insert into dg select g, g % 1000, repeat('x', 100) from generate_series(1, 100000) g;
create index dg_k on dg (k);
analyze dg;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set enable_bitmapscan = off;
explain (costs off) select pad, count(*) from dg group by pad order by pad;
explain (costs off) select pad, count(*) from dg group by pad;
set enable_seqscan = off;
set min_parallel_index_scan_size = 1000;
explain (costs off) select pad, count(*) from dg where k >= 0 group by pad order by pad;
set enable_hashagg = off;
explain (costs off) select pad, count(*) from dg group by pad order by pad;
