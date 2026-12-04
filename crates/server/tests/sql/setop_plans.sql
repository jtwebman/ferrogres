-- P1-177: quals pushed into subqueries (allpaths.c subquery_is_pushdown_safe,
-- qual_is_pushdown_safe, subquery_push_qual): into each leaf of a UNION /
-- UNION ALL / INTERSECT (not EXCEPT), into DISTINCT and grouped subqueries
-- (HAVING, then WHERE); folded there like the subquery's own quals.
CREATE TABLE sp1 (a int, b int, t text);
CREATE TABLE sp2 (a int, b int, t text);
CREATE INDEX ON sp1 (a);
CREATE INDEX ON sp2 (a);
INSERT INTO sp1 SELECT g, g % 10, 'x' || g FROM generate_series(1, 2000) g;
INSERT INTO sp2 SELECT g * 2, g % 7, 'y' || g FROM generate_series(1, 1500) g;
ANALYZE sp1, sp2;

-- set operations: each leaf gets the qual
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a, b FROM sp1 UNION ALL SELECT a, b FROM sp2) s WHERE a = 42;
SELECT * FROM (SELECT a, b FROM sp1 UNION ALL SELECT a, b FROM sp2) s WHERE a = 42 ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a, b FROM sp1 UNION SELECT a, b FROM sp2) s WHERE a < 5;
SELECT * FROM (SELECT a, b FROM sp1 UNION SELECT a, b FROM sp2) s WHERE a < 5 ORDER BY 1, 2;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a FROM sp1 INTERSECT SELECT a FROM sp2) s WHERE a = 10;
SELECT * FROM (SELECT a FROM sp1 INTERSECT SELECT a FROM sp2) s WHERE a = 10;
-- EXCEPT: stays above
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a FROM sp1 EXCEPT SELECT a FROM sp2) s WHERE a = 11;
SELECT * FROM (SELECT a FROM sp1 EXCEPT SELECT a FROM sp2) s WHERE a = 11;
-- constant columns: the pushed qual folds, a false leaf goes away
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 1 AS k, a FROM sp1 UNION ALL SELECT 2, a FROM sp2) s WHERE k = 2 AND a = 4;
SELECT * FROM (SELECT 1 AS k, a FROM sp1 UNION ALL SELECT 2, a FROM sp2) s WHERE k = 2 AND a = 4;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 0 AS k, a FROM sp1 UNION ALL SELECT 1, a FROM sp2) s WHERE k = 0 OR a = 6;
-- volatile leaf column, volatile qual over DISTINCT leaves: not pushed
-- (UNION: stock's UNION ALL is an appendrel, a filter per member)
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a, random() AS r FROM sp1 UNION SELECT a, random() FROM sp2) s WHERE r < 2;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT DISTINCT a FROM sp1 UNION SELECT DISTINCT a FROM sp2) s WHERE a > random() * 3000;
-- DISTINCT and grouped subqueries
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT DISTINCT a, b FROM sp1) s WHERE a < 3;
SELECT * FROM (SELECT DISTINCT a, b FROM sp1) s WHERE a < 3 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT DISTINCT ON (b) b, a FROM sp1 ORDER BY b, a) s WHERE a = 3;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT b, count(*) AS n FROM sp1 GROUP BY b) s WHERE b < 3 AND n > 1;
SELECT * FROM (SELECT b, count(*) AS n FROM sp1 GROUP BY b) s WHERE b < 3 AND n > 1 ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT b, count(*) AS n FROM sp1 GROUP BY ROLLUP (b)) s WHERE b = 3;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT b, count(*) AS n FROM sp1 GROUP BY b UNION ALL SELECT b, count(*) FROM sp2 GROUP BY b) s WHERE b < 2;
SELECT * FROM (SELECT b, count(*) AS n FROM sp1 GROUP BY b UNION ALL SELECT b, count(*) FROM sp2 GROUP BY b) s WHERE b < 2 ORDER BY 1, 2;
-- LIMIT: not pushed
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a FROM sp1 ORDER BY a LIMIT 10) s WHERE a > 5;
-- a simple CASE comparing a DISTINCT column under another equality
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT DISTINCT a FROM sp1) s WHERE (CASE a::oid WHEN 1 THEN 1 ELSE 0 END) = 1;
-- EXPLAIN VERBOSE of an initplan reference under a Materialize
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 = ALL (SELECT (SELECT 1));
-- P1-189: arrays, composites and ranges are hashable when their element /
-- column / subtype types are (typcache.c TYPECACHE_HASH_PROC); RECORD
-- never: HashAggregate, HashSetOp, hashed SubPlans and hash joins.
SET enable_hashagg = on;
EXPLAIN (COSTS OFF) SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 3])) _(x) UNION SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 4])) _(x);
SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 3])) _(x) UNION SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 4])) _(x);
EXPLAIN (COSTS OFF) SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 3])) _(x) EXCEPT SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 4])) _(x);
SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 3])) _(x) EXCEPT SELECT x FROM (VALUES (ARRAY[1, 2]), (ARRAY[1, 4])) _(x);
CREATE TYPE sp_rec AS (a int, b text);
CREATE TABLE sp_ra (r sp_rec, ar sp_rec[], rr int4range, n int);
INSERT INTO sp_ra SELECT ROW(i % 3, 'x' || (i % 2))::sp_rec, ARRAY[ROW(i % 2, 'y')::sp_rec], int4range(i % 4, 10), i FROM generate_series(1, 20) i;
ANALYZE sp_ra;
SELECT hash_record(ROW(1, 'a')::sp_rec), hash_array(ARRAY[ROW(1, 'x')::sp_rec]);
EXPLAIN (COSTS OFF) SELECT r, count(*) FROM sp_ra GROUP BY r;
SELECT r, count(*) FROM sp_ra GROUP BY r;
SELECT ar, count(*) FROM sp_ra GROUP BY ar;
EXPLAIN (COSTS OFF) SELECT DISTINCT rr FROM sp_ra;
SELECT DISTINCT rr FROM sp_ra;
EXPLAIN (COSTS OFF) SELECT * FROM sp_ra WHERE r IN (SELECT r FROM sp_ra WHERE n < 5) AND n > 18;
SELECT * FROM sp_ra WHERE r IN (SELECT r FROM sp_ra WHERE n < 5) AND n > 18;
EXPLAIN (COSTS OFF) SELECT * FROM sp_ra a JOIN sp_ra b ON a.ar = b.ar AND a.rr = b.rr WHERE a.n < 3;
EXPLAIN (COSTS OFF) SELECT * FROM sp_ra WHERE r NOT IN (SELECT r FROM sp_ra WHERE n < 3);
SELECT n FROM sp_ra WHERE r NOT IN (SELECT r FROM sp_ra WHERE n < 3) ORDER BY 1;
EXPLAIN (COSTS OFF) SELECT ROW(n, 1) FROM sp_ra UNION SELECT ROW(1, 1);
RESET enable_hashagg;
-- a qual computing a PlaceHolderVar of its own relation is no index
-- condition (its right_relids include the relation); PHVs of partitioned
-- and inheritance parents are computed by each member's scan
CREATE TABLE sp_i4 (f1 int);
INSERT INTO sp_i4 VALUES (0), (1), (2);
CREATE TABLE sp_pt (a int PRIMARY KEY) PARTITION BY RANGE (a);
CREATE TABLE sp_pt1 PARTITION OF sp_pt FOR VALUES FROM (1) TO (100);
INSERT INTO sp_pt VALUES (11), (12);
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT *, 12 AS phv FROM sp_pt) AS ss RIGHT JOIN sp_i4 ON true WHERE ss.a = ss.phv AND f1 = 0;
SELECT * FROM (SELECT *, 12 AS phv FROM sp_pt) AS ss RIGHT JOIN sp_i4 ON true WHERE ss.a = ss.phv AND f1 = 0;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT *, 12 AS phv FROM sp_pt) AS ss RIGHT JOIN sp_i4 ON true WHERE f1 = 0;
SELECT * FROM (SELECT *, 12 AS phv FROM sp_pt) AS ss RIGHT JOIN sp_i4 ON true WHERE f1 = 0 ORDER BY 1;
CREATE TABLE sp_ip (a int PRIMARY KEY, b int);
EXPLAIN SELECT * FROM (SELECT *, 12 AS phv FROM sp_ip) AS ss RIGHT JOIN sp_i4 ON true WHERE ss.a = ss.phv AND f1 = 0;
-- boolean index / partition keys a qual fixes (`b`, `NOT b`) are skipped
-- in pathkeys only when the query doesn't sort on them (no EC)
CREATE TABLE sp_bx (b bool, a int);
CREATE INDEX ON sp_bx (b, a);
INSERT INTO sp_bx SELECT i % 2 = 0, i FROM generate_series(1, 2000) i;
ANALYZE sp_bx;
EXPLAIN SELECT * FROM sp_bx WHERE b = true ORDER BY b, a;
EXPLAIN SELECT * FROM sp_bx WHERE b ORDER BY a;
EXPLAIN SELECT * FROM sp_bx WHERE NOT b ORDER BY b DESC, a DESC LIMIT 1;
CREATE TABLE sp_brp (b bool, a int) PARTITION BY RANGE (b, a);
CREATE TABLE sp_brp_f1 PARTITION OF sp_brp FOR VALUES FROM (false, 0) TO (false, 1000);
CREATE TABLE sp_brp_t1 PARTITION OF sp_brp FOR VALUES FROM (true, 0) TO (true, 1000);
CREATE TABLE sp_brp_f2 PARTITION OF sp_brp FOR VALUES FROM (false, 1000) TO (false, 2000);
CREATE TABLE sp_brp_t2 PARTITION OF sp_brp FOR VALUES FROM (true, 1000) TO (true, 2000);
CREATE INDEX ON sp_brp (b, a);
EXPLAIN (COSTS OFF) SELECT * FROM sp_brp WHERE b = true ORDER BY b, a;
EXPLAIN (COSTS OFF) SELECT * FROM sp_brp WHERE b = false ORDER BY a;
EXPLAIN (COSTS OFF) SELECT * FROM sp_brp WHERE b ORDER BY b DESC, a DESC;
