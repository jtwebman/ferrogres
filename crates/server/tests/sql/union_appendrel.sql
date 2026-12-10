-- P1-282: a UNION ALL subquery in FROM is an appendrel (prepjointree.c
-- pull_up_simple_union_all): its leaves' tables are the members, nested
-- UNION ALLs and inheritance children flattened into one Append, the
-- leaves' outputs computed by the member scans, quals and parameterized
-- index paths per member, Merge Appends for ORDER BY and merge joins.
CREATE TABLE ua1 (a int PRIMARY KEY, b int, t text);
CREATE TABLE ua2 (a int PRIMARY KEY, b int, t text);
CREATE TABLE ua2c (c int) INHERITS (ua2);
CREATE TABLE ua3 (k int CHECK (k > 100), v int);
CREATE INDEX ON ua1 ((a + 1));
CREATE INDEX ON ua2 ((a * 2));
CREATE INDEX ON ua2c ((a * 2));
INSERT INTO ua1 SELECT g, g % 10, 'x' || g FROM generate_series(1, 2000) g;
INSERT INTO ua2 SELECT g * 3, g % 7, 'y' || g FROM generate_series(1, 1500) g;
INSERT INTO ua2c SELECT g * 5, g % 4, 'z' || g, g FROM generate_series(1, 500) g;
INSERT INTO ua3 SELECT 100 + g, g FROM generate_series(1, 50) g;
CREATE TABLE uo (f int);
INSERT INTO uo VALUES (5), (12), (42), (3001), (NULL);
ANALYZE ua1, ua2, ua2c, ua3, uo;

-- one Append of every member, the projections in the scans
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s WHERE x = 43;
SELECT * FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s WHERE x = 43 ORDER BY 1;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x, y FROM (SELECT a + 1 AS x, t AS y FROM ua1 UNION ALL SELECT a * 2, t FROM ua2) s WHERE x < 8;
SELECT x, y FROM (SELECT a + 1 AS x, t AS y FROM ua1 UNION ALL SELECT a * 2, t FROM ua2) s WHERE x < 8 ORDER BY 1, 2;
-- nested UNION ALL subqueries flatten
EXPLAIN (COSTS OFF) SELECT * FROM
  (SELECT x + 1 AS x FROM (SELECT a AS x FROM ua1 UNION ALL SELECT b FROM ua1) s0
   UNION ALL SELECT a FROM ua2) s WHERE x IN (3, 4);
SELECT * FROM
  (SELECT x + 1 AS x FROM (SELECT a AS x FROM ua1 UNION ALL SELECT b FROM ua1) s0
   UNION ALL SELECT a FROM ua2) s WHERE x IN (3, 4) ORDER BY 1;
-- ORDER BY ... LIMIT: a Merge Append of the members' index scans
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s ORDER BY x LIMIT 5;
SELECT * FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s ORDER BY x LIMIT 5;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a FROM ua1 UNION ALL SELECT a FROM ua2) s ORDER BY a DESC LIMIT 3;
SELECT * FROM (SELECT a FROM ua1 UNION ALL SELECT a FROM ua2) s ORDER BY a DESC LIMIT 3;
-- joined: parameterized index scans of the members under a nested loop
EXPLAIN (COSTS OFF) SELECT * FROM uo JOIN (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s ON s.x = uo.f;
SELECT * FROM uo JOIN (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s ON s.x = uo.f ORDER BY 1, 2;
SELECT * FROM uo LEFT JOIN (SELECT a + 1 AS x, t FROM ua1 UNION ALL SELECT a * 2, t FROM ua2) s ON s.x = uo.f ORDER BY 1, 2, 3;
-- constant columns: a member whose qual folds to false goes away
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 1 AS k, a FROM ua1 UNION ALL SELECT 2, a FROM ua2) s WHERE k = 2 AND a < 10;
SELECT * FROM (SELECT 1 AS k, a FROM ua1 UNION ALL SELECT 2, a FROM ua2) s WHERE k = 2 AND a < 10 ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 0 AS k, a FROM ua1 UNION ALL SELECT 1, a FROM ua2) s WHERE k = 0 OR a = 6;
SELECT count(*) FROM (SELECT 0 AS k, a FROM ua1 UNION ALL SELECT 1, a FROM ua2) s WHERE k = 0 OR a = 6;
-- CHECK constraints exclude a member
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a AS k FROM ua1 UNION ALL SELECT k FROM ua3) s WHERE k < 50;
SELECT count(*) FROM (SELECT a AS k FROM ua1 UNION ALL SELECT k FROM ua3) s WHERE k < 50;
-- min/max over the appendrel
EXPLAIN (COSTS OFF) SELECT min(x), max(x) FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s;
SELECT min(x), max(x) FROM (SELECT a + 1 AS x FROM ua1 UNION ALL SELECT a * 2 FROM ua2) s;
-- aggregates and grouping above it
SELECT b, count(*), sum(a) FROM (SELECT a, b FROM ua1 UNION ALL SELECT a, b FROM ua2) s GROUP BY b ORDER BY b;
-- P1-287: leaves that stay subqueries are subquery members, FROM-less
-- ones RESULT members (pull_up_union_leaf_queries)
SELECT * FROM (SELECT DISTINCT b FROM ua1 UNION ALL SELECT a FROM ua2) s WHERE b < 3 ORDER BY 1;
SELECT * FROM (SELECT a FROM ua1 WHERE a < 3 UNION ALL SELECT a FROM ua2 WHERE a < 7) s ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT DISTINCT b FROM (SELECT DISTINCT b, a % 3 AS m FROM ua1 UNION ALL SELECT DISTINCT b, a % 5 FROM ua2) s WHERE m = 1;
SELECT DISTINCT b FROM (SELECT DISTINCT b, a % 3 AS m FROM ua1 UNION ALL SELECT DISTINCT b, a % 5 FROM ua2) s WHERE m = 1;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 1 AS a, 2 AS b UNION ALL SELECT a, b FROM ua1 WHERE b = 5 UNION ALL SELECT 3, 4) s WHERE a < 20 ORDER BY 1, 2;
SELECT * FROM (SELECT 1 AS a, 2 AS b UNION ALL SELECT a, b FROM ua1 WHERE b = 5 UNION ALL SELECT 3, 4) s WHERE a < 20 ORDER BY 1, 2;
SELECT count(*) FROM (SELECT 1 AS a UNION ALL SELECT 2) s;
EXPLAIN (COSTS OFF) SELECT u.f, s.v FROM uo u, LATERAL (SELECT u.f AS v UNION ALL SELECT b FROM ua1 WHERE a = u.f) s ORDER BY 1, 2;
SELECT u.f, s.v FROM uo u, LATERAL (SELECT u.f AS v UNION ALL SELECT b FROM ua1 WHERE a = u.f) s ORDER BY 1, 2;
SELECT u.f, s.v FROM uo u LEFT JOIN LATERAL (SELECT u.f + 1 AS v UNION ALL SELECT DISTINCT b FROM ua2 WHERE a = u.f) s ON true ORDER BY 1, 2;
-- whole-row references keep it too
SELECT s FROM (SELECT a, t FROM ua1 UNION ALL SELECT a, t FROM ua2) s WHERE a IN (1, 3) ORDER BY 1;
-- a mixed-type UNION ALL is no appendrel
SELECT * FROM (SELECT a FROM ua1 UNION ALL SELECT a::bigint FROM ua2) s WHERE a = 6;
-- P1-289: InitPlan quals push down into subqueries; partitioned leaves
-- flatten with plan-time and run-time pruning per leaf
CREATE TABLE upt (a int NOT NULL, b int NOT NULL) PARTITION BY LIST (a);
CREATE TABLE upt1 PARTITION OF upt FOR VALUES IN (1) PARTITION BY LIST (b);
CREATE TABLE upt11 PARTITION OF upt1 FOR VALUES IN (1);
CREATE TABLE upt12 PARTITION OF upt1 FOR VALUES IN (2);
CREATE TABLE upt2 PARTITION OF upt FOR VALUES IN (2);
CREATE TABLE upt_empty (a int, b int) PARTITION BY LIST (a);
INSERT INTO upt VALUES (1, 1), (1, 2), (2, 1), (2, 2);
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT DISTINCT a, b FROM ua1) s WHERE b = (SELECT 5);
EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF, BUFFERS OFF)
SELECT * FROM (SELECT * FROM upt WHERE a = 1 UNION ALL SELECT * FROM upt) s WHERE b = (SELECT 1);
SELECT * FROM (SELECT * FROM upt WHERE a = 1 UNION ALL SELECT * FROM upt) s WHERE b = (SELECT 1) ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a, b FROM upt UNION ALL SELECT a, b FROM ua1 UNION ALL SELECT * FROM upt_empty) s WHERE a = 2;
PREPARE upq (int) AS SELECT * FROM (SELECT tableoid::regclass, a, b FROM upt UNION ALL SELECT tableoid::regclass, a, b FROM ua1 UNION ALL SELECT 'upt'::regclass, 2, 2) s WHERE a = $1 AND b = (SELECT 2);
SET plan_cache_mode = force_generic_plan;
EXPLAIN (ANALYZE, COSTS OFF, SUMMARY OFF, TIMING OFF, BUFFERS OFF) EXECUTE upq (2);
EXECUTE upq (1);
EXECUTE upq (2);
RESET plan_cache_mode;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a, b FROM ua1 UNION ALL SELECT 1, 1) s WHERE a = random() AND b = (SELECT 1);
DROP TABLE upt, upt_empty;
-- top-level UNION ALL ORDER BY: members with repeated or constant keys
-- sorted (incrementally on the leading ones), volatile leaves stay subqueries
CREATE TABLE uso (a int, b int, c int);
INSERT INTO uso SELECT i / 10, i, i % 7 FROM generate_series(1, 5000) i;
CREATE INDEX ON uso (a, b);
CREATE INDEX ON uso (c);
VACUUM ANALYZE uso;
EXPLAIN (COSTS OFF) SELECT a, b FROM uso UNION ALL SELECT a, a FROM uso ORDER BY a, b;
EXPLAIN (COSTS OFF) SELECT a, b, a + b AS x FROM uso UNION ALL SELECT 42, 42, c FROM uso ORDER BY a, b;
EXPLAIN (COSTS OFF) SELECT a, b FROM uso UNION ALL SELECT a, (random() * 0)::int FROM uso ORDER BY a, b;
SELECT * FROM (SELECT a, b FROM uso UNION ALL SELECT a, a FROM uso ORDER BY a, b) s WHERE a = 3;
DROP TABLE uso;
EXPLAIN (COSTS OFF) SELECT a, b FROM ua1 UNION ALL SELECT 42, 42 FROM ua1 ORDER BY a, b;
EXPLAIN (COSTS OFF) SELECT a, b FROM ua1 UNION ALL SELECT a, (random() * 0)::int FROM ua1 ORDER BY a, b;
SELECT a, b FROM ua1 UNION ALL SELECT a, a FROM ua1 ORDER BY a, b;
DROP TABLE ua1, ua2, ua2c, ua3, uo;
-- a LATERAL UNION ALL leaf over a kept subquery (P1-358): its LATERAL
-- references stay one level up, nested loop parameters of the member
CREATE TABLE ul4 (f1 int);
INSERT INTO ul4 VALUES (0), (123456), (-123456), (2147483647), (-2147483647);
ANALYZE ul4;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM ul4 i4, LATERAL (SELECT i4.f1 > 1 AS b, 1 AS id FROM (SELECT random() ORDER BY 1) AS t1
  UNION ALL SELECT true AS b, 2 AS id) AS t2 WHERE b AND f1 >= 0;
SELECT * FROM ul4 i4, LATERAL (SELECT i4.f1 > 1 AS b, 1 AS id FROM (SELECT random() ORDER BY 1) AS t1
  UNION ALL SELECT true AS b, 2 AS id) AS t2 WHERE b AND f1 >= 0 ORDER BY 1, 3;
SELECT * FROM ul4 i4, LATERAL (SELECT i4.f1 AS b, 1 AS id FROM (SELECT random() ORDER BY 1 OFFSET 0) AS t1
  UNION ALL SELECT i4.f1 - 1, 2 FROM (SELECT random() ORDER BY 1) AS t3) AS t2 ORDER BY 1, 3;
DROP TABLE ul4;
