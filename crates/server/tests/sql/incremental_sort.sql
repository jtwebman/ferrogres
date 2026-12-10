-- P1-154: Incremental Sort (nodeIncrementalSort.c): ORDER BY over rows
-- sorted on a prefix (a sorted subquery, an index), window sorts after
-- windows, DISTINCT; full-sort and prefix-sort modes, bounded sorts,
-- rescans under a nested loop; results with duplicates and NULLs.
CREATE TABLE inc (a int, b int, c text);
-- groups of 1, 5, 40 and 300 rows, NULLs in both columns
INSERT INTO inc SELECT 1, g % 3, 'x' FROM generate_series(1, 1) g;
INSERT INTO inc SELECT 2, (g * 7) % 5, 'y' FROM generate_series(1, 5) g;
INSERT INTO inc SELECT 3, (g * 13) % 17, 'z' || g % 4 FROM generate_series(1, 40) g;
INSERT INTO inc SELECT 4, (g * 31) % 101, 'w' FROM generate_series(1, 300) g;
INSERT INTO inc SELECT 5 + g / 3, g % 4, 'v' FROM generate_series(1, 200) g;
INSERT INTO inc VALUES (NULL, 1, 'n'), (NULL, NULL, 'n'), (3, NULL, 'n'), (4, NULL, 'n');
ANALYZE inc;

CREATE FUNCTION inc_analyze(query text) RETURNS SETOF text LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
    FOR ln IN EXECUTE 'EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF, BUFFERS OFF) ' || query
    LOOP
        RETURN NEXT regexp_replace(ln, '\d+kB', 'NNkB', 'g');
    END LOOP;
END;
$$;

-- a sorted subquery's order is the presorted prefix
EXPLAIN (COSTS OFF) SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b DESC;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b NULLS FIRST;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a DESC) s ORDER BY a DESC, b;
SELECT a, b, c FROM (SELECT * FROM inc ORDER BY a, b) s ORDER BY a, b, c;
EXPLAIN (COSTS OFF) SELECT a, b, c FROM (SELECT * FROM inc ORDER BY a, b) s ORDER BY a, b, c;
-- different direction: no prefix
EXPLAIN (COSTS OFF) SELECT a, b FROM (SELECT * FROM inc ORDER BY a DESC) s ORDER BY a, b;

-- bounded: LIMITs around the group sizes
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 1;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 5;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 31;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 32;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 33;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 65 OFFSET 20;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 120;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b OFFSET 340 LIMIT 30;
SELECT count(*), sum(a), sum(b) FROM (SELECT * FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b) x;
EXPLAIN (COSTS OFF) SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 10;

-- EXPLAIN ANALYZE: full-sort and pre-sorted groups
SELECT inc_analyze('SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b');
SELECT inc_analyze('SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 10');
SELECT inc_analyze('SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 70');

-- rescans: under a nested loop, once per outer row
EXPLAIN (COSTS OFF)
SELECT v.x, l.* FROM (VALUES (2), (3), (4), (99)) v(x),
  LATERAL (SELECT a, b FROM (SELECT * FROM inc WHERE a >= v.x ORDER BY a) s
           ORDER BY a, b LIMIT 3) l;
SELECT v.x, l.* FROM (VALUES (2), (3), (4), (99)) v(x),
  LATERAL (SELECT a, b FROM (SELECT * FROM inc WHERE a >= v.x ORDER BY a) s
           ORDER BY a, b LIMIT 3) l;
SELECT v.x, l.* FROM (VALUES (1), (4)) v(x),
  LATERAL (SELECT a, b FROM (SELECT * FROM inc WHERE a >= v.x ORDER BY a) s
           ORDER BY a, b LIMIT 40) l;

SELECT inc_analyze('SELECT v.x, l.* FROM (VALUES (2), (3), (4), (99)) v(x),
  LATERAL (SELECT a, b FROM (SELECT * FROM inc WHERE a >= v.x ORDER BY a) s
           ORDER BY a, b LIMIT 40) l');
-- two presorted keys, NULLs, DESC
SELECT a, b, c FROM (SELECT * FROM inc ORDER BY a, b) s ORDER BY a, b, c DESC LIMIT 50;
SELECT a, b, c FROM (SELECT * FROM inc ORDER BY a NULLS FIRST, b DESC) s
ORDER BY a NULLS FIRST, b DESC, c LIMIT 60;
-- DISTINCT sorts on the input's order first
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT DISTINCT b, a FROM (SELECT * FROM inc ORDER BY a) s;
SELECT DISTINCT b, a FROM (SELECT * FROM inc ORDER BY a) s;
RESET enable_hashagg;

-- an index on the prefix
CREATE INDEX inc_a ON inc (a);
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT a, b FROM inc ORDER BY a, b LIMIT 5;
SELECT a, b FROM inc ORDER BY a, b LIMIT 5;
EXPLAIN (COSTS OFF) SELECT a, b FROM inc WHERE a > 3 ORDER BY a, b;
SELECT a, b FROM inc WHERE a > 3 ORDER BY a, b;
RESET enable_seqscan;
DROP INDEX inc_a;

-- windows: a later window's sort over an earlier one's order
EXPLAIN (COSTS OFF)
SELECT a, b, c, rank() OVER (PARTITION BY a ORDER BY b), count(*) OVER (PARTITION BY a ORDER BY c)
FROM inc;
SELECT a, b, c, rank() OVER (PARTITION BY a ORDER BY b), count(*) OVER (PARTITION BY a ORDER BY c)
FROM inc WHERE a < 4 ORDER BY a, b, c;
-- DISTINCT over a window's order
SET enable_hashagg = off;
EXPLAIN (COSTS OFF)
SELECT DISTINCT a, b, sum(b) OVER (PARTITION BY a ORDER BY b) FROM inc ORDER BY a, b;
SELECT DISTINCT a, b, sum(b) OVER (PARTITION BY a ORDER BY b) FROM inc WHERE a < 5 ORDER BY a, b;
RESET enable_hashagg;
-- an index order covering the window's and the ORDER BY's
CREATE INDEX inc_a_b ON inc (a, b);
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT a, b, row_number() OVER (ORDER BY a) FROM inc ORDER BY a, b;
RESET enable_seqscan;
DROP INDEX inc_a_b;

-- enable_incremental_sort off: full sorts
SET enable_incremental_sort = off;
EXPLAIN (COSTS OFF) SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 10;
EXPLAIN (COSTS OFF)
SELECT a, b, c, rank() OVER (PARTITION BY a ORDER BY b), count(*) OVER (PARTITION BY a ORDER BY c)
FROM inc;
SELECT a, b FROM (SELECT * FROM inc ORDER BY a) s ORDER BY a, b LIMIT 10;
RESET enable_incremental_sort;

-- a merge join's outer side sorted incrementally on a joined subquery's order
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT * FROM inc ORDER BY a) s JOIN inc t ON s.a = t.a AND s.b = t.b;
SELECT s.a, s.b, t.c FROM (SELECT * FROM inc ORDER BY a) s JOIN inc t ON s.a = t.a AND s.b = t.b
ORDER BY 1, 2, 3 LIMIT 20;
-- the same with full sorts (the subquery's columns have inc's statistics)
SET enable_incremental_sort = off;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT * FROM inc ORDER BY a) s JOIN inc t ON s.a = t.a AND s.b = t.b;
EXPLAIN SELECT * FROM (SELECT * FROM inc ORDER BY a) s JOIN inc t ON s.a = t.a AND s.b = t.b;
RESET enable_incremental_sort;
RESET enable_hashjoin;
RESET enable_nestloop;
-- a UNION over parallel scans: the Gather of their Parallel Append has
-- the scans' total rows (P1-358), the Merge Append of Gather Merges wins
SET min_parallel_table_scan_size = '1kB';
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET max_parallel_workers_per_gather = 2;
SET enable_hashagg = off;
CREATE TABLE incu (a int, b int, c int);
INSERT INTO incu SELECT mod(i, 10), mod(i, 10), i FROM generate_series(1, 10000) s(i);
CREATE INDEX ON incu (a);
ANALYZE incu;
EXPLAIN SELECT * FROM incu UNION SELECT * FROM incu ORDER BY 1, 3;
DROP TABLE incu;
RESET enable_hashagg;
RESET max_parallel_workers_per_gather;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET min_parallel_table_scan_size;
