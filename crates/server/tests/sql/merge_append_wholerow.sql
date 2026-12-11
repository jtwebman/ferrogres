-- P1-387: whole rows of appendrels (UNION ALL subqueries, inheritance and
-- partitioned parents) above a Merge Append whose members sort themselves:
-- each member computes the row below its Sort (prepare_sort_from_pathkeys
-- over the member's projection), a UNION ALL arm's computed columns too.
CREATE TABLE wa (a int PRIMARY KEY, b int);
CREATE TABLE wb (a int PRIMARY KEY, b int);
CREATE TABLE wt (k int PRIMARY KEY, v int);
INSERT INTO wa SELECT g, g * 10 FROM generate_series(1, 300) g;
INSERT INTO wb SELECT g * 2, g * 100 FROM generate_series(1, 300) g;
INSERT INTO wt SELECT g, 0 FROM generate_series(1, 20) g;
CREATE TABLE wp (a int, b int) PARTITION BY RANGE (a);
CREATE TABLE wp1 PARTITION OF wp FOR VALUES FROM (0) TO (100);
CREATE TABLE wp2 (b int, a int);
ALTER TABLE wp ATTACH PARTITION wp2 FOR VALUES FROM (100) TO (1000);
CREATE INDEX ON wp1 (a);
INSERT INTO wp SELECT g, g FROM generate_series(1, 500) g;
CREATE TABLE wi (a int, b int);
CREATE TABLE wi1 (c int, b int, a int);
ALTER TABLE wi1 INHERIT wi;
CREATE INDEX ON wi (a);
INSERT INTO wi SELECT g, g FROM generate_series(1, 200) g;
INSERT INTO wi1 SELECT 0, -g, g FROM generate_series(1, 200) g;
ANALYZE wa, wb, wt, wp, wi, wi1;
SET enable_sort = off;
SET enable_hashjoin = off;
SET enable_nestloop = off;
SET enable_seqscan = off;
-- an arm computing its columns, sorted (no index on the expression)
EXPLAIN (COSTS OFF) SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ORDER BY a LIMIT 5;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ORDER BY a LIMIT 5;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b * 2 FROM wb) ss ORDER BY a DESC LIMIT 5;
SELECT ss, ss.b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, -b FROM wb) ss ORDER BY a, b LIMIT 6;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ORDER BY a + 0 LIMIT 5;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT b, a FROM wb) ss ORDER BY a LIMIT 5;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a, 7 FROM wb) ss ORDER BY a LIMIT 5;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT a, b FROM wb WHERE b > 1000 UNION ALL SELECT a + 1, b FROM wa) ss ORDER BY a LIMIT 7;
SELECT ss FROM (SELECT a, b FROM wa UNION ALL SELECT DISTINCT a + 1, b FROM wb UNION ALL SELECT 0, 0) ss ORDER BY a LIMIT 5;
-- merge joined
EXPLAIN (COSTS OFF) SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ON wt.k = ss.a;
SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT count(ss), count(ss.*) FROM wt JOIN (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ON wt.k = ss.a;
-- UPDATE/DELETE ... FROM it, RETURNING the whole row
EXPLAIN (COSTS OFF) UPDATE wt SET v = ss.b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wt.k = ss.a RETURNING wt.*, ss.*, ss;
BEGIN;
UPDATE wt SET v = ss.b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wt.k = ss.a RETURNING wt.*, ss.*, ss;
SELECT * FROM wt ORDER BY k;
ROLLBACK;
BEGIN;
DELETE FROM wt USING (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wt.k = ss.a AND ss.b > 100 RETURNING wt.k, ss;
ROLLBACK;
BEGIN;
UPDATE wt SET v = (ss).b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wt.k = ss.a AND ss IS NOT NULL RETURNING wt.k, ss;
ROLLBACK;
-- partitioned / inheritance parents, columns in another order per child
EXPLAIN (COSTS OFF) SELECT p FROM wp p ORDER BY a LIMIT 3;
SELECT p FROM wp p ORDER BY a LIMIT 3;
SELECT p FROM wp p ORDER BY a DESC LIMIT 3;
SELECT p, p.b FROM wp p WHERE a BETWEEN 95 AND 104 ORDER BY a;
SELECT p FROM wp p ORDER BY a + 1 LIMIT 3;
SELECT i FROM wi i ORDER BY a, b LIMIT 4;
SELECT i FROM wi i ORDER BY a + b, a LIMIT 4;
SELECT wt.k, p FROM wt JOIN wp p ON wt.k = p.a ORDER BY 1;
SELECT wt.k, i FROM wt JOIN wi i ON wt.k = i.a ORDER BY 1, 2;
BEGIN;
UPDATE wt SET v = p.b FROM wp p WHERE wt.k = p.a RETURNING wt.k, p;
UPDATE wt SET v = i.b FROM wi i WHERE wt.k = i.a RETURNING wt.k, i, i.*;
ROLLBACK;
-- UNION ALL over partitioned and inheritance members
SELECT ss FROM (SELECT a, b FROM wp UNION ALL SELECT a, b FROM wi) ss ORDER BY a, b LIMIT 6;
SELECT ss FROM (SELECT a + 1 AS a, b FROM wp UNION ALL SELECT a, b * 2 FROM wi) ss ORDER BY a, b LIMIT 6;
BEGIN;
UPDATE wt SET v = ss.b FROM (SELECT a, b FROM wp UNION ALL SELECT a + 1, b FROM wi) ss WHERE wt.k = ss.a RETURNING wt.k, ss;
ROLLBACK;
-- inherited UPDATE targets with a Merge Append source
BEGIN;
UPDATE wi SET b = ss.b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wi.a = ss.a AND wi.a < 5 RETURNING wi.*, ss;
UPDATE wp SET b = ss.b FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss WHERE wp.a = ss.a AND wp.a % 50 = 0 RETURNING wp.*, ss;
ROLLBACK;
-- FOR UPDATE: the subquery's whole row is its row mark
SELECT wt.k, ss.a FROM wt JOIN (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2 FOR UPDATE OF wt;
SELECT ss.a FROM (SELECT a, b FROM wa UNION ALL SELECT a + 1, b FROM wb) ss ORDER BY a LIMIT 3 FOR UPDATE;
