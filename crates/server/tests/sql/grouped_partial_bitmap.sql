-- P5-12a: GROUP BY over a lone table: the index path sorted for the
-- grouping makes no bitmap path, partial or not (get_index_paths), so no
-- Partial HashAggregate over a Parallel Bitmap Heap Scan.
create table dg (id bigint primary key, k int not null, pad text) with (autovacuum_enabled = off);
insert into dg select g, g % 1000, repeat('x', 100) from generate_series(1, 100000) g;
create index dg_k on dg (k);
analyze dg;
set enable_seqscan = off;
explain (costs off) select k, count(*) from dg where k >= 0 group by k order by k;
explain (costs off) select k, count(*) from dg group by k order by k;
set enable_indexonlyscan = off;
set enable_indexscan = off;
explain (costs off) select k, count(*) from dg where k >= 0 group by k;
set enable_hashagg = off;
explain (costs off) select k, count(*) from dg where k >= 0 group by k;
