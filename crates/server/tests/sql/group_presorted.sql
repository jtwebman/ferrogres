-- P1-158: grouping and DISTINCT over presorted input (index scans, sorted
-- subqueries, merge joins), GROUP BY keys reordered to the input's order
-- (enable_group_by_reordering), keys an equivalence class makes redundant.
CREATE TABLE btg AS SELECT
  i % 10 AS x,
  i % 10 AS y,
  'abc' || i % 10 AS z,
  i AS w
FROM generate_series(1, 100) AS i;
CREATE INDEX btg_x_y_idx ON btg(x, y);
ANALYZE btg;

SET enable_hashagg = off;
SET enable_seqscan = off;

-- the index order, keys reordered to it
EXPLAIN (COSTS OFF) SELECT count(*) FROM btg GROUP BY y, x;
SELECT y, x, count(*) FROM btg GROUP BY y, x;
-- incremental sort over the index prefix
EXPLAIN (COSTS OFF) SELECT count(*) FROM btg GROUP BY z, y, w, x;
SELECT z, y, x, count(*) FROM btg WHERE w < 30 GROUP BY z, y, w, x;
-- a sorted subquery's order
EXPLAIN (COSTS OFF) SELECT count(*)
FROM (SELECT * FROM btg ORDER BY x, y, w, z) AS q1
GROUP BY w, x, z, y;
SELECT x, y, count(*)
FROM (SELECT * FROM btg ORDER BY x, y) AS q1
GROUP BY y, x;
-- a merge join's order
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN (COSTS OFF)
SELECT count(*)
  FROM btg t1 JOIN btg t2 ON t1.w = t2.w AND t1.x = t2.x AND t1.z = t2.z
  GROUP BY t1.w, t1.z, t1.x;
SELECT t1.x, count(*)
  FROM btg t1 JOIN btg t2 ON t1.w = t2.w AND t1.x = t2.x AND t1.z = t2.z
  GROUP BY t1.w, t1.z, t1.x HAVING t1.w < 5;
RESET enable_nestloop;
RESET enable_hashjoin;
-- ORDER BY decides the keys' order
EXPLAIN (COSTS OFF)
SELECT count(*) FROM btg GROUP BY w, x, z, y ORDER BY y, x, z, w;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM btg GROUP BY w, x, y, z ORDER BY x*x, z;
-- aggregate keys past the group keys come presorted too
CREATE INDEX btg_y_x_w_idx ON btg(y, x, w);
EXPLAIN (VERBOSE, COSTS OFF)
SELECT y, x, array_agg(distinct w)
  FROM btg WHERE y < 0 GROUP BY x, y;
EXPLAIN (COSTS OFF)
SELECT y, x, array_agg(w ORDER BY w) FROM btg GROUP BY x, y;
SELECT y, x, array_agg(w ORDER BY w) FROM btg WHERE w < 25 GROUP BY x, y;
-- off: GROUP BY as written
SET enable_group_by_reordering = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM btg GROUP BY y, x;
SET enable_incremental_sort = off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM btg GROUP BY z, y, w, x;
RESET enable_incremental_sort;
RESET enable_group_by_reordering;

-- keys an equivalence class makes equal to an earlier one are dropped
CREATE TABLE group_agg_pk AS SELECT
  i % 10 AS x,
  i % 2 AS y,
  i % 2 AS z,
  2 AS w,
  i % 10 AS f
FROM generate_series(1,100) AS i;
ANALYZE group_agg_pk;
SET enable_nestloop = off;
SET enable_hashjoin = off;
EXPLAIN (COSTS OFF)
SELECT avg(c1.f ORDER BY c1.x, c1.y)
FROM group_agg_pk c1 JOIN group_agg_pk c2 ON c1.x = c2.x
GROUP BY c1.w, c1.z;
SELECT avg(c1.f ORDER BY c1.x, c1.y)
FROM group_agg_pk c1 JOIN group_agg_pk c2 ON c1.x = c2.x
GROUP BY c1.w, c1.z;
EXPLAIN (COSTS OFF)
SELECT c1.y,c1.x FROM group_agg_pk c1
  JOIN group_agg_pk c2 ON c1.x = c2.x
GROUP BY c1.y,c1.x,c2.x;
EXPLAIN (COSTS OFF)
SELECT c1.y,c1.x FROM group_agg_pk c1
  JOIN group_agg_pk c2 ON c1.x = c2.x
GROUP BY c1.y,c2.x,c1.x;
SELECT c1.y, c1.x, c2.x FROM group_agg_pk c1
  JOIN group_agg_pk c2 ON c1.x = c2.x
GROUP BY c1.y,c2.x,c1.x ORDER BY 1, 2;
RESET enable_nestloop;
RESET enable_hashjoin;

-- the scan's order matches the aggregate's, not the GROUP BY
CREATE TABLE agg_sort_order (c1 int PRIMARY KEY, c2 int);
CREATE UNIQUE INDEX agg_sort_order_c2_idx ON agg_sort_order(c2);
INSERT INTO agg_sort_order SELECT i, i FROM generate_series(1,100)i;
ANALYZE agg_sort_order;
EXPLAIN (COSTS OFF)
SELECT array_agg(c1 ORDER BY c2),c2
FROM agg_sort_order WHERE c2 < 100 GROUP BY c1 ORDER BY 2;

-- DISTINCT over the index order
CREATE TABLE dtbl AS SELECT i % 100 AS hundred, i % 2 AS two, i AS u
FROM generate_series(1, 2000) i;
CREATE INDEX dtbl_hundred ON dtbl(hundred);
CREATE INDEX dtbl_x_y ON dtbl(two, hundred);
ANALYZE dtbl;
SET work_mem = '64kB';
EXPLAIN (COSTS OFF) SELECT DISTINCT hundred, two FROM dtbl;
SELECT DISTINCT hundred, two FROM dtbl WHERE hundred < 4;
EXPLAIN (COSTS OFF) SELECT DISTINCT hundred, two FROM dtbl ORDER BY two;
EXPLAIN (COSTS OFF) SELECT DISTINCT two FROM dtbl;
SELECT DISTINCT two FROM dtbl;
-- incremental sort over an index prefix
DROP INDEX dtbl_x_y;
EXPLAIN (COSTS OFF) SELECT DISTINCT hundred, two FROM dtbl;
EXPLAIN (COSTS OFF) SELECT DISTINCT two, hundred FROM dtbl;
SELECT DISTINCT two, hundred FROM dtbl WHERE hundred > 95;
RESET work_mem;
RESET enable_seqscan;
RESET enable_hashagg;
