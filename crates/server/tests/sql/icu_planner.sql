-- P1-249: the planner keeps the collation of the operators it rewrites.
CREATE COLLATION case_sensitive (provider = icu, locale = '');
CREATE COLLATION case_insensitive (provider = icu, locale = '@colStrength=secondary', deterministic = false);
CREATE TABLE test1ci (x text COLLATE case_insensitive);
CREATE TABLE test3ci (x text COLLATE case_insensitive);
CREATE TABLE test3cs (x text COLLATE case_sensitive);
INSERT INTO test1ci VALUES ('abc'), ('def'), ('ghi');
INSERT INTO test3ci VALUES ('abc'), ('ABC'), ('def'), ('ghi');
INSERT INTO test3cs VALUES ('abc'), ('ABC'), ('def'), ('ghi');
CREATE INDEX ON test1ci (x);
CREATE INDEX ON test3cs (x);
ANALYZE test1ci, test3ci, test3cs;
-- semijoin RHS made unique under the join's collation (sorted and hashed)
BEGIN;
SET LOCAL enable_seqscan TO off;
SET LOCAL enable_material TO off;
SET LOCAL enable_hashjoin TO off;
SET LOCAL enable_mergejoin TO off;
SET LOCAL enable_hashagg TO off;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM test1ci WHERE x COLLATE case_insensitive IN (SELECT x FROM test3cs);
SELECT count(*) FROM test1ci WHERE x COLLATE case_insensitive IN (SELECT x FROM test3cs);
SET LOCAL enable_hashagg TO on;
SET LOCAL enable_sort TO off;
SELECT count(*) FROM test1ci WHERE x COLLATE case_insensitive IN (SELECT x FROM test3cs);
ROLLBACK;
-- HAVING conflicting with the GROUP BY collation stays in HAVING
EXPLAIN (COSTS OFF)
SELECT x, count(*) FROM test3ci GROUP BY x HAVING x = 'abc' COLLATE case_sensitive;
SELECT x, count(*) FROM test3ci GROUP BY x HAVING x = 'abc' COLLATE case_sensitive;
SELECT x, count(*) FROM test3ci GROUP BY x HAVING upper(x) = 'ABC' COLLATE case_sensitive;
SELECT x, count(*) FROM test3ci GROUP BY x HAVING ROW(x, 1) < ROW('ABC' COLLATE case_sensitive, 1);
SELECT x, count(*) FROM test3ci GROUP BY x
  HAVING (CASE x WHEN 'abc' COLLATE case_sensitive THEN true ELSE false END);
EXPLAIN (COSTS OFF)
SELECT x, count(*) FROM test3ci GROUP BY x
  HAVING (CASE x WHEN JSON_OBJECT('a': 'b' RETURNING text) THEN true ELSE false END);
SELECT x, row(x, 1) < row('ABC' COLLATE case_sensitive, 1) FROM test3ci ORDER BY x COLLATE "C";
-- quals over DISTINCT / UNION outputs under another collation stay above
SELECT * FROM (SELECT DISTINCT x FROM test3ci) s WHERE x = 'abc' COLLATE case_sensitive;
SELECT * FROM (SELECT x FROM test3ci UNION SELECT x FROM test3ci) s
  WHERE x = 'ABC' COLLATE case_sensitive;
-- merge joins sort under the clause's collation
CREATE TABLE e1 (x text COLLATE "en-x-icu");
CREATE TABLE e2 (x text COLLATE "en-x-icu");
INSERT INTO e1 VALUES ('a'), ('B'), ('c'), ('D');
INSERT INTO e2 VALUES ('a'), ('B'), ('c'), ('D');
INSERT INTO test3cs VALUES ('Abc'), ('aBC'), ('abd'), ('ABD');
INSERT INTO test1ci VALUES ('ABD');
BEGIN;
SET LOCAL enable_hashjoin TO off;
SET LOCAL enable_nestloop TO off;
EXPLAIN (COSTS OFF) SELECT count(*) FROM e1, e2 WHERE e1.x = e2.x;
SELECT count(*) FROM e1, e2 WHERE e1.x = e2.x;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM test1ci t1, test3cs t2 WHERE t1.x = t2.x COLLATE case_insensitive;
SELECT count(*) FROM test1ci t1, test3cs t2 WHERE t1.x = t2.x COLLATE case_insensitive;
EXPLAIN (COSTS OFF)
SELECT count(*) FROM test3cs t1, test3cs t2 WHERE t1.x = t2.x COLLATE case_insensitive;
SELECT count(*) FROM test3cs t1, test3cs t2 WHERE t1.x = t2.x COLLATE case_insensitive;
EXPLAIN (COSTS OFF)
SELECT * FROM test3cs t1 LEFT JOIN test3cs t2 ON t1.x = t2.x COLLATE case_insensitive
ORDER BY t1.x COLLATE "C", t2.x COLLATE "C";
SELECT * FROM test3cs t1 LEFT JOIN test3cs t2 ON t1.x = t2.x COLLATE case_insensitive
ORDER BY t1.x COLLATE "C", t2.x COLLATE "C";
ROLLBACK;
-- class-made clauses expose the class's collation
EXPLAIN (COSTS OFF)
SELECT * FROM test3cs a, test3cs b
WHERE a.x = b.x COLLATE case_insensitive AND a.x = 'abc' COLLATE case_insensitive;
