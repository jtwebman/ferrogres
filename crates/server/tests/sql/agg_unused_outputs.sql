-- P5-91: a FROM subquery's aggregate outputs nobody reads become NULLs
-- (allpaths.c remove_unused_subquery_outputs), but the subquery still has
-- aggregates (parse->hasAggs): an Agg node with no aggregates
-- (GroupAggregate / HashAggregate, cost_agg), not a Group node.
create table auo (k int, c int, v int);
insert into auo select i, i % 100, i from generate_series(1, 5000) i;
analyze auo;
explain select count(*) from (select c, count(k) from auo group by c) s;
explain verbose select count(*) from (select c, count(k) from auo group by c) s;
select count(*) from (select c, count(k) from auo group by c) s;
set enable_hashagg = off;
explain select count(*) from (select c, count(k) from auo group by c) s;
explain verbose select count(*) from (select c, sum(v), max(k) from auo group by c) s;
select count(*) from (select c, count(k) from auo group by c) s;
explain select count(*) from (select c, sum(v) from auo where c = 1 group by c) s;
explain select count(*) from (select c, k, sum(v) from auo group by grouping sets ((c), (k))) s;
explain select c from (select c, count(k) from auo group by c) s where c > 5;
-- no aggregates at all: a Group node
explain select count(*) from (select c from auo group by c) s;
reset enable_hashagg;
-- partial / finalize
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
insert into auo select i, i % 100, i from generate_series(5001, 50000) i;
analyze auo;
explain select count(*) from (select c, count(k) from auo group by c) s;
set enable_hashagg = off;
explain select count(*) from (select c, count(k) from auo group by c) s;
select count(*) from (select c, count(k) from auo group by c) s;
