-- P1-301: small plan fixes from groupingsets, equivclass, collate.icu.utf8,
-- aggregates (sorted grouping order of a subquery, join-alias GROUP BY
-- deparse, MIN/MAX InitPlan costs, parallel UNION ALL aggregation, ICU
-- ANALYZE, var = var of one relation, merge clauses without commutator).
CREATE TABLE sp (x int, y int);
INSERT INTO sp SELECT g, g % 10 FROM generate_series(1, 5000) g;
ANALYZE sp;
-- a sorted grouping's order serves the ORDER BY above it
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT y, count(x) FROM sp GROUP BY y) s ORDER BY y;
SELECT * FROM (SELECT y, count(x) FROM sp GROUP BY y) s ORDER BY y;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT y, count(x) FROM sp GROUP BY y) s ORDER BY y DESC;
RESET enable_hashagg;
-- a coerced USING column in GROUP BY
CREATE TABLE sp1 (f1 int, f2 int);
CREATE TABLE sp2 (f1 bigint, f2 oid);
CREATE VIEW spv AS SELECT f1::int FROM sp1 LEFT JOIN sp2 USING (f1) GROUP BY f1;
SELECT pg_get_viewdef('spv'::regclass);
-- MIN/MAX against DISTINCT and the plain aggregate
CREATE INDEX sp_x ON sp (x);
EXPLAIN (COSTS OFF) SELECT DISTINCT min(x), max(x) FROM sp;
SELECT DISTINCT min(x), max(x) FROM sp;
SET max_parallel_workers_per_gather = 0;
EXPLAIN (COSTS OFF) SELECT max(x) FROM sp WHERE x > 42000;
RESET max_parallel_workers_per_gather;
-- parallel aggregation over UNION ALL
BEGIN;
SET LOCAL parallel_setup_cost = 0;
SET LOCAL parallel_tuple_cost = 0;
SET LOCAL min_parallel_table_scan_size = 0;
SET LOCAL max_parallel_workers_per_gather = 4;
EXPLAIN (COSTS OFF) SELECT sum(x::int8), count(*) FROM (SELECT * FROM sp UNION ALL SELECT * FROM sp) u;
SELECT sum(x::int8), count(*) FROM (SELECT * FROM sp UNION ALL SELECT * FROM sp) u;
COMMIT;
-- var = var of one relation
CREATE TABLE spab (a int, b int);
INSERT INTO spab SELECT g % 3, g % 2 FROM generate_series(1, 60) g;
ANALYZE spab;
EXPLAIN SELECT * FROM spab WHERE a = b;
-- ANALYZE with a nondeterministic ICU collation
CREATE COLLATION sp_ci (provider = icu, locale = '@colStrength=secondary', deterministic = false);
CREATE TABLE spc (id int, val text COLLATE sp_ci);
INSERT INTO spc SELECT 1, 'a' FROM generate_series(1, 50);
INSERT INTO spc SELECT 1, 'A' FROM generate_series(1, 50);
ANALYZE spc;
SELECT n_distinct, most_common_freqs FROM pg_stats WHERE tablename = 'spc' AND attname = 'val';
-- ORDER BY a COLLATE over grouped partitions
CREATE TABLE spp (c text COLLATE sp_ci, b text) PARTITION BY LIST (c);
CREATE TABLE spp1 PARTITION OF spp FOR VALUES IN ('a', 'b');
CREATE TABLE spp2 PARTITION OF spp FOR VALUES IN ('c', 'd');
INSERT INTO spp SELECT substr('abcd', g % 4 + 1, 1), 'x' FROM generate_series(0, 11) g;
ANALYZE spp;
SET enable_partitionwise_aggregate = on;
EXPLAIN (COSTS OFF) SELECT c, count(*) FROM spp GROUP BY 1 ORDER BY c COLLATE "C";
SELECT c, count(*) FROM spp GROUP BY 1 ORDER BY c COLLATE "C";
RESET enable_partitionwise_aggregate;
-- GROUPING() of an InitPlan
EXPLAIN (COSTS OFF) SELECT (SELECT grouping(v1)) FROM (VALUES ((SELECT 1))) v(v1) GROUP BY v1;
SELECT (SELECT grouping(v1)) FROM (VALUES ((SELECT 1))) v(v1) GROUP BY v1;
