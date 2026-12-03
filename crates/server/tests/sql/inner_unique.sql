-- P1-169: innerrel_is_unique (analyzejoins.c): an inner side proven to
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

-- results
SELECT count(*) FROM iu1 JOIN iu2 ON iu1.id = iu2.id;
SELECT count(*) FROM iu3 LEFT JOIN iu2 ON iu3.id = iu2.id;
SELECT count(*) FROM iu1 JOIN (SELECT DISTINCT w FROM iu3) s ON iu1.v = s.w;
SELECT count(*) FROM iu3 JOIN iu4 ON iu3.id = iu4.a AND iu3.w = iu4.b;
