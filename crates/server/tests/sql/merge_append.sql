-- P1-183: Merge Append (nodeMergeAppend.c, cost_merge_append): UNION as
-- Unique over a Merge Append of sorted leaves, INTERSECT/EXCEPT on sorted
-- leaves, ordered appends of inheritance parents and partitioned tables
-- (generate_orderedappend_paths), ordered UNION ALL.
CREATE TABLE ma1 (a int, b int);
CREATE TABLE ma2 (a int, b int);
CREATE INDEX ON ma1 (a);
CREATE INDEX ON ma2 (a);
INSERT INTO ma1 SELECT g, g % 3 FROM generate_series(1, 3000) g;
INSERT INTO ma2 SELECT g / 2, 10 + g % 4 FROM generate_series(1, 2000) g;
ANALYZE ma1, ma2;

-- UNION: the leaves' index order feeds a Merge Append
SET enable_hashagg = off;
EXPLAIN SELECT a FROM ma1 UNION SELECT a FROM ma2;
SELECT count(*) FROM (SELECT a FROM ma1 UNION SELECT a FROM ma2) s;
EXPLAIN SELECT a FROM ma1 WHERE a < 20 UNION SELECT a FROM ma2 WHERE a < 20;
SELECT a FROM ma1 WHERE a < 20 UNION SELECT a FROM ma2 WHERE a < 20;
-- INTERSECT / EXCEPT: sorted inputs from the indexes
EXPLAIN SELECT a FROM ma1 INTERSECT SELECT a FROM ma2;
SELECT count(*) FROM (SELECT a FROM ma1 INTERSECT SELECT a FROM ma2) s;
EXPLAIN SELECT a FROM ma1 EXCEPT SELECT a FROM ma2 WHERE a <> 5;
SELECT count(*) FROM (SELECT a FROM ma1 EXCEPT SELECT a FROM ma2 WHERE a <> 5) s;
RESET enable_hashagg;

-- UNION ALL under ORDER BY: equal keys from both inputs come out in the
-- binary heap's order
EXPLAIN SELECT a, b FROM ma1 UNION ALL SELECT a, b FROM ma2 ORDER BY a LIMIT 12;
SELECT a, b FROM ma1 UNION ALL SELECT a, b FROM ma2 ORDER BY a LIMIT 12;
EXPLAIN SELECT a, b FROM ma1 WHERE a > 2990 UNION ALL SELECT a, b FROM ma2 WHERE a > 990 ORDER BY a DESC;
SELECT a, b FROM ma1 WHERE a > 2990 UNION ALL SELECT a, b FROM ma2 WHERE a > 990 ORDER BY a DESC;

-- inheritance: a Merge Append of the members' index scans, a Sort where a
-- member has no index
CREATE TABLE mp (a int, b int);
CREATE TABLE mc1 () INHERITS (mp);
CREATE TABLE mc2 () INHERITS (mp);
CREATE INDEX ON mc1 (a);
CREATE INDEX ON mc2 (a);
INSERT INTO mp SELECT g, 1 FROM generate_series(1, 50) g;
INSERT INTO mc1 SELECT g, 2 FROM generate_series(1, 500) g;
INSERT INTO mc2 SELECT g, 3 FROM generate_series(1, 400) g;
ANALYZE mp, mc1, mc2;
EXPLAIN SELECT * FROM mp ORDER BY a LIMIT 7;
SELECT * FROM mp ORDER BY a LIMIT 7;
EXPLAIN SELECT * FROM mp ORDER BY a DESC LIMIT 4;
SELECT * FROM mp ORDER BY a DESC LIMIT 4;

-- partitions in key order: a plain Append is ordered (backwards for DESC);
-- a default partition breaks the order, so a Merge Append
CREATE TABLE rp (a int, b int) PARTITION BY RANGE (a);
CREATE TABLE rp1 PARTITION OF rp FOR VALUES FROM (0) TO (100);
CREATE TABLE rp2 PARTITION OF rp FOR VALUES FROM (100) TO (200);
CREATE INDEX ON rp (a);
INSERT INTO rp SELECT g % 200, g FROM generate_series(1, 2000) g;
ANALYZE rp;
EXPLAIN SELECT * FROM rp ORDER BY a LIMIT 3;
SELECT * FROM rp ORDER BY a, b LIMIT 3;
EXPLAIN SELECT a FROM rp ORDER BY a DESC LIMIT 3;
SELECT a FROM rp ORDER BY a DESC LIMIT 3;
CREATE TABLE rpd PARTITION OF rp DEFAULT;
INSERT INTO rpd VALUES (500, 1), (-5, 2);
ANALYZE rp;
EXPLAIN SELECT * FROM rp ORDER BY a LIMIT 3;
SELECT * FROM rp ORDER BY a LIMIT 3;
-- LIST partitions with interleaved values: a Merge Append
CREATE TABLE lp (a int) PARTITION BY LIST (a);
CREATE TABLE lp13 PARTITION OF lp FOR VALUES IN (1, 3);
CREATE TABLE lp24 PARTITION OF lp FOR VALUES IN (2, 4);
CREATE INDEX ON lp (a);
INSERT INTO lp SELECT 1 + g % 4 FROM generate_series(1, 400) g;
ANALYZE lp;
EXPLAIN (COSTS OFF) SELECT * FROM lp ORDER BY a LIMIT 5;
SELECT * FROM lp ORDER BY a LIMIT 5;
DROP TABLE ma1, ma2, mp, mc1, mc2, rp, lp;

-- P1-299: Merge Append on ORDER BY expressions (members compute the key),
-- min/max over it, a prefix Merge Append under an Incremental Sort, a
-- sub-partitioned partition's own Merge Append inside an ordered Append
CREATE TABLE mx0 (id int PRIMARY KEY, name text);
CREATE TABLE mx1 (id int PRIMARY KEY) INHERITS (mx0);
CREATE TABLE mx2 (id int PRIMARY KEY) INHERITS (mx0);
CREATE INDEX ON mx0 ((1 - id));
CREATE INDEX ON mx1 ((1 - id));
INSERT INTO mx1 SELECT g, 'n' || g FROM generate_series(1, 300) g;
INSERT INTO mx2 SELECT g, 'm' || g FROM generate_series(301, 600) g;
ANALYZE mx0, mx1, mx2;
SET enable_seqscan = off;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM mx0 ORDER BY 1 - id;
SELECT * FROM mx0 ORDER BY 1 - id LIMIT 4;
EXPLAIN (VERBOSE, COSTS OFF) SELECT min(1 - id) FROM mx0;
SELECT min(1 - id) FROM mx0;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT 1 - id AS c FROM (SELECT id FROM mx1 UNION ALL SELECT id * 2 FROM mx1) s ORDER BY c LIMIT 3;
SELECT 1 - id AS c FROM (SELECT id FROM mx1 UNION ALL SELECT id * 2 FROM mx1) s ORDER BY c LIMIT 3;
RESET enable_seqscan;
CREATE TABLE mxp (a int, b int, c int) PARTITION BY RANGE (a);
CREATE TABLE mxp1 PARTITION OF mxp FOR VALUES FROM (0) TO (100) PARTITION BY LIST (b);
CREATE TABLE mxp1_1 PARTITION OF mxp1 FOR VALUES IN (1);
CREATE TABLE mxp1_2 PARTITION OF mxp1 FOR VALUES IN (2);
CREATE TABLE mxp2 PARTITION OF mxp FOR VALUES FROM (100) TO (200);
CREATE INDEX ON mxp (a);
CREATE INDEX ON mxp (a, abs(c));
INSERT INTO mxp SELECT g % 200, 1 + g % 2, g % 7 - 3 FROM generate_series(1, 4000) g;
ANALYZE mxp;
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT * FROM mxp ORDER BY a DESC;
SELECT * FROM mxp ORDER BY a DESC, b, c LIMIT 5;
EXPLAIN (COSTS OFF) SELECT * FROM mxp ORDER BY a, b;
EXPLAIN (COSTS OFF) SELECT c FROM mxp ORDER BY a, abs(c);
SELECT c FROM mxp WHERE a = 99 ORDER BY a, abs(c), c LIMIT 6;
RESET enable_sort;
EXPLAIN (COSTS OFF) SELECT * FROM mxp ORDER BY a, b LIMIT 5;
CREATE TABLE mxr (a int, b int) PARTITION BY RANGE (a);
CREATE TABLE mxr1 PARTITION OF mxr FOR VALUES FROM (0) TO (100);
CREATE TABLE mxr2 PARTITION OF mxr FOR VALUES FROM (100) TO (200) PARTITION BY RANGE (a);
CREATE TABLE mxr2_1 PARTITION OF mxr2 FOR VALUES FROM (100) TO (150);
CREATE TABLE mxr2_2 PARTITION OF mxr2 FOR VALUES FROM (150) TO (200);
CREATE INDEX ON mxr (a);
INSERT INTO mxr SELECT g % 200, g FROM generate_series(1, 20000) g;
ANALYZE mxr;
EXPLAIN (COSTS OFF) SELECT * FROM mxr ORDER BY a;
EXPLAIN (COSTS OFF) SELECT * FROM mxr ORDER BY a DESC LIMIT 5;
SELECT a, b FROM mxr ORDER BY a DESC LIMIT 1;
EXPLAIN (COSTS OFF) SELECT a, min(b) OVER (PARTITION BY a ORDER BY a) FROM mxr WHERE a >= 140;
EXPLAIN (COSTS OFF) SELECT a, min(b) OVER (PARTITION BY a ORDER BY a) FROM mxr WHERE a >= 140 LIMIT 3;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
EXPLAIN (COSTS OFF) SELECT b FROM mxr1 WHERE b % 3 = 0 UNION ALL SELECT b FROM mxr2_1 WHERE b % 3 = 0;
SELECT count(*) FROM (SELECT b FROM mxr1 WHERE b % 3 = 0 UNION ALL SELECT b FROM mxr2_1 WHERE b % 3 = 0) s;
RESET parallel_setup_cost;
RESET parallel_tuple_cost;
RESET min_parallel_table_scan_size;
DROP TABLE mxr;
DROP TABLE mx0, mx1, mx2, mxp;
