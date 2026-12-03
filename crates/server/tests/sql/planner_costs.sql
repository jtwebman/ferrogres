-- P1-169: planner cost gaps.
-- innerrel_is_unique (analyzejoins.c): an inner side proven to
-- have one match per outer row by a unique index (join clauses, or
-- restrictions to constants) or by a subquery's DISTINCT / GROUP BY /
-- UNION / aggregate is "Inner Unique", and its join is costed as stopping
-- at the first match (SemiAntiJoinFactors; has_indexed_join_quals).
CREATE TABLE iu1 (id int PRIMARY KEY, v int);
CREATE TABLE iu2 (id int PRIMARY KEY, w int);
CREATE TABLE iu3 (id int, w int);
CREATE TABLE iu4 (a int, b int, t text, UNIQUE (a, b));
INSERT INTO iu1 SELECT g, g % 10 FROM generate_series(1, 2000) g;
INSERT INTO iu2 SELECT g * 2, g % 7 FROM generate_series(1, 1500) g;
INSERT INTO iu3 SELECT g % 300, g FROM generate_series(1, 3000) g;
INSERT INTO iu4 SELECT g % 100, g / 100, 't' || g FROM generate_series(1, 5000) g;
ANALYZE iu1, iu2, iu3, iu4;

-- base relations: a unique index on the join column
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu1 JOIN iu2 ON iu1.id = iu2.id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu1 JOIN iu3 ON iu1.id = iu3.id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu3 LEFT JOIN iu2 ON iu3.id = iu2.id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu1 FULL JOIN iu2 ON iu1.id = iu2.id;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu1 JOIN iu2 ON iu1.id > iu2.id;
EXPLAIN SELECT * FROM iu3 JOIN iu1 ON iu3.w = iu1.id;
EXPLAIN SELECT * FROM iu3 LEFT JOIN iu1 ON iu3.w = iu1.id;
EXPLAIN SELECT * FROM iu3 JOIN iu1 ON iu3.w = iu1.id WHERE iu3.id < 5;
EXPLAIN SELECT * FROM iu1 a JOIN iu1 b ON a.v = b.id;
-- multi-column unique index: both columns, or one plus a constant
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu3 JOIN iu4 ON iu3.id = iu4.a AND iu3.w = iu4.b;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu3 JOIN iu4 ON iu3.id = iu4.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM iu3 JOIN iu4 ON iu3.id = iu4.a AND iu4.b = 3;
EXPLAIN SELECT * FROM iu3 JOIN iu4 ON iu3.id = iu4.a AND iu3.w = iu4.b;
-- subqueries: DISTINCT, GROUP BY, aggregates, UNION
EXPLAIN SELECT * FROM iu1 JOIN (SELECT DISTINCT w FROM iu3) s ON iu1.v = s.w;
EXPLAIN SELECT * FROM iu1 LEFT JOIN (SELECT DISTINCT w FROM iu2) s ON iu1.v = s.w;
EXPLAIN SELECT * FROM iu1 JOIN (SELECT w, count(*) FROM iu2 GROUP BY w) s ON iu1.v = s.w;
EXPLAIN SELECT * FROM iu1 JOIN (SELECT id FROM iu2 UNION SELECT id FROM iu3) s ON iu1.v = s.id;
EXPLAIN SELECT * FROM iu1 JOIN (SELECT w, max(id) FROM iu3 GROUP BY w) s ON iu1.v = s.w;
EXPLAIN SELECT * FROM iu1 JOIN (SELECT max(id) AS m FROM iu3) s ON iu1.v = s.m;
EXPLAIN (FORMAT JSON, COSTS OFF) SELECT iu1.id FROM iu1 JOIN iu2 ON iu1.id = iu2.id;

-- mergejoinscansel: a merge join reads its inputs only over the range
-- where both have values (histogram and MCV ends)
CREATE TABLE ms1 (a int, b int8, c int);
CREATE TABLE ms2 (a int, b int8);
INSERT INTO ms1 SELECT g, g, g % 100 FROM generate_series(1, 10000) g;
INSERT INTO ms2 SELECT g % 700 + 300, g % 700 + 300 FROM generate_series(1, 2000) g;
INSERT INTO ms2 SELECT NULL, NULL FROM generate_series(1, 50) g;
CREATE INDEX ms1_a ON ms1 (a);
CREATE INDEX ms1_b ON ms1 (b);
ANALYZE ms1, ms2;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.a = ms2.a;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.b = ms2.a;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.a = ms2.b;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.a = ms2.a ORDER BY ms1.a DESC;
EXPLAIN SELECT * FROM ms2 LEFT JOIN ms1 ON ms1.a = ms2.a;
EXPLAIN SELECT * FROM ms1 LEFT JOIN ms2 ON ms1.a = ms2.a;
EXPLAIN SELECT * FROM ms1 WHERE NOT EXISTS (SELECT 1 FROM ms2 WHERE ms2.a = ms1.a);
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.c = ms2.a;
SET enable_hashjoin = off;
SET enable_nestloop = off;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.c = ms2.a;
EXPLAIN SELECT * FROM ms1 JOIN ms2 ON ms1.a = ms2.a ORDER BY ms1.a NULLS FIRST;
RESET enable_hashjoin;
RESET enable_nestloop;

-- results
SELECT count(*) FROM iu1 JOIN iu2 ON iu1.id = iu2.id;
SELECT count(*) FROM iu3 LEFT JOIN iu2 ON iu3.id = iu2.id;
SELECT count(*) FROM iu1 JOIN (SELECT DISTINCT w FROM iu3) s ON iu1.v = s.w;
SELECT count(*) FROM iu3 JOIN iu4 ON iu3.id = iu4.a AND iu3.w = iu4.b;
SELECT count(*), min(ms1.a), max(ms1.a) FROM ms1 JOIN ms2 ON ms1.a = ms2.a;
