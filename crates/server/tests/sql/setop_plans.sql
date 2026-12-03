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
