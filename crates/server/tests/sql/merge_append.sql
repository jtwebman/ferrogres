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
