-- P1-388: the whole row of a relation on the nullable side of an outer join
-- is NULL for a null-extended row, not ROW(NULL, ...): UNION ALL subqueries,
-- partitioned and inheritance parents, subqueries that stay subqueries.
CREATE TABLE wa (a int PRIMARY KEY, b int);
CREATE TABLE wb (a int PRIMARY KEY, b int);
CREATE TABLE wt (k int PRIMARY KEY, v int);
INSERT INTO wa SELECT g, g * 10 FROM generate_series(1, 10) g;
INSERT INTO wb SELECT g * 3, g * 100 FROM generate_series(1, 4) g;
INSERT INTO wt SELECT g, g FROM generate_series(1, 14) g;
CREATE TABLE wp (a int, b int) PARTITION BY RANGE (a);
CREATE TABLE wp1 PARTITION OF wp FOR VALUES FROM (0) TO (5);
CREATE TABLE wp2 (b int, a int);
ALTER TABLE wp ATTACH PARTITION wp2 FOR VALUES FROM (5) TO (100);
INSERT INTO wp SELECT g, -g FROM generate_series(2, 12, 2) g;
CREATE TABLE wi (a int, b int);
CREATE TABLE wi1 (c int, b int, a int);
ALTER TABLE wi1 INHERIT wi;
INSERT INTO wi VALUES (1, 1), (4, 4);
INSERT INTO wi1 VALUES (0, -7, 7);
ANALYZE wa, wb, wt, wp, wi, wi1;
-- UNION ALL subquery
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss.* FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, row_to_json(ss), ss IS NULL AS n, ss IS NOT NULL AS nn FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT count(ss), count(*), count(ss.a) FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a;
SELECT wt.k, ss FROM (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss RIGHT JOIN wt ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss, wt FROM wt FULL JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a + 4 ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b + 1 FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 8 UNION ALL SELECT a, b FROM wb UNION ALL SELECT 13, 0) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a WHERE ss IS NULL ORDER BY 1;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a LEFT JOIN wa ON wa.a = ss.b ORDER BY 1, 2;
-- partitioned and inheritance parents
SELECT wt.k, p FROM wt LEFT JOIN wp p ON wt.k = p.a ORDER BY 1, 2;
SELECT wt.k, p.*, p IS NULL AS n, row_to_json(p) FROM wt LEFT JOIN wp p ON wt.k = p.a ORDER BY 1;
SELECT count(p), count(*) FROM wt LEFT JOIN wp p ON wt.k = p.a;
SELECT wt.k, p FROM wp p RIGHT JOIN wt ON wt.k = p.a ORDER BY 1, 2;
SELECT wt.k, p FROM wt FULL JOIN wp p ON wt.k = p.a - 6 ORDER BY 1, 2;
SELECT wt.k, i FROM wt LEFT JOIN wi i ON wt.k = i.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wp UNION ALL SELECT a, b FROM wi) ss ON wt.k = ss.a ORDER BY 1, 2;
-- subqueries that aren't pulled up
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 LIMIT 10) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss, ss IS NULL AS n FROM wt LEFT JOIN (SELECT DISTINCT a, b FROM wa WHERE a > 5) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, sum(b) AS b FROM wa WHERE a > 5 GROUP BY a) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 AND random() >= 0) ss ON wt.k = ss.a ORDER BY 1, 2;
-- LATERAL
SELECT wt.k, ss FROM wt LEFT JOIN LATERAL (SELECT a, b FROM wa WHERE a = wt.k AND a > 5 UNION ALL SELECT a, b FROM wb WHERE a = wt.k) ss ON true ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN LATERAL (SELECT a, b FROM wa WHERE a = wt.k AND a > 5 LIMIT 1) ss ON true ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN LATERAL (SELECT wt.v, a FROM wb WHERE a = wt.k) ss ON true ORDER BY 1, 2;
SELECT wt.k, p FROM wt LEFT JOIN LATERAL (SELECT * FROM wp WHERE wp.a = wt.k) p ON true ORDER BY 1, 2;
-- VALUES, functions, CTEs, join aliases
SELECT wt.k, v FROM wt LEFT JOIN (VALUES (3, 30), (5, 50)) v(a, b) ON wt.k = v.a ORDER BY 1, 2;
SELECT wt.k, v FROM wt LEFT JOIN (VALUES (3, 30), (5, 50)) v(a, b) ON wt.k = v.a WHERE wt.k < 4 ORDER BY 1, 2;
SELECT wt.k, u FROM wt LEFT JOIN unnest(ARRAY[2, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a ORDER BY 1, 2;
SELECT wt.k, u FROM wt LEFT JOIN LATERAL unnest(ARRAY[wt.k, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a + 1 ORDER BY 1, 2;
SELECT wt.k, r FROM wt LEFT JOIN ROWS FROM (generate_series(1, 3), generate_series(10, 11)) r(a, b) ON wt.k = r.a ORDER BY 1, 2;
WITH c AS (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) SELECT wt.k, c FROM wt LEFT JOIN c ON wt.k = c.a ORDER BY 1, 2;
WITH c AS MATERIALIZED (SELECT a, b FROM wa WHERE a > 5) SELECT wt.k, c FROM wt LEFT JOIN c ON wt.k = c.a ORDER BY 1, 2;
SELECT wt.k, j FROM wt LEFT JOIN (wa JOIN wb USING (a)) j ON wt.k = j.a ORDER BY 1, 2;
SELECT wt.k, j FROM wt LEFT JOIN ((SELECT a, b FROM wa UNION ALL SELECT a, b FROM wb) s1 JOIN wb USING (a)) j ON wt.k = j.a ORDER BY 1, 2;
-- the row passed through further joins and an aggregate
SELECT wt.k, x.ss FROM wt LEFT JOIN (SELECT ss FROM wb JOIN (SELECT a, b FROM wa UNION ALL SELECT a, b FROM wb) ss ON wb.a = ss.a) x ON wt.k = (x.ss).a ORDER BY 1, 2;
SELECT array_agg(ss ORDER BY wt.k) FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a;
-- plans
EXPLAIN (COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT DISTINCT a, b FROM wa WHERE a > 5) ss ON wt.k = ss.a;
EXPLAIN (COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN LATERAL (SELECT a, b FROM wa WHERE a = wt.k AND a > 5 UNION ALL SELECT a, b FROM wb WHERE a = wt.k) ss ON true;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN (SELECT DISTINCT a, b FROM wa WHERE a > 5) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt LEFT JOIN LATERAL (SELECT a, b FROM wa WHERE a = wt.k AND a > 5 UNION ALL SELECT a, b FROM wb WHERE a = wt.k) ss ON true;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, p FROM wt LEFT JOIN wp p ON wt.k = p.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, u FROM wt LEFT JOIN unnest(ARRAY[2, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, u FROM wt LEFT JOIN LATERAL unnest(ARRAY[wt.k, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a + 1;
-- inner joins: the members compute the parent's whole row
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, p FROM wt JOIN wp p ON wt.k = p.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT p FROM wp p WHERE a > 3;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, ss FROM wt JOIN (SELECT DISTINCT a, b FROM wa WHERE a > 5) ss ON wt.k = ss.a;
EXPLAIN (VERBOSE, COSTS OFF) SELECT wt.k, u FROM wt JOIN unnest(ARRAY[2, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a;
SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, u FROM wt JOIN unnest(ARRAY[2, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a ORDER BY 1, 2;
SELECT ss FROM (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ORDER BY 1;
-- the row read by a sublink, a LATERAL item, a GROUP BY
SELECT wt.k, (SELECT ss IS NULL), (SELECT row_to_json(ss)) FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2, 3;
SELECT wt.k, x FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION ALL SELECT a, b FROM wb) ss ON wt.k = ss.a LEFT JOIN LATERAL (SELECT ss AS r, ss.a AS a) x ON true ORDER BY 1, 2;
SELECT ss, count(*) FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 UNION SELECT a, b FROM wb) ss ON wt.k = ss.a GROUP BY ss ORDER BY 1;
SELECT wt.k, u, (SELECT u IS NULL) FROM wt LEFT JOIN unnest(ARRAY[2, 4], ARRAY['x', 'y']) u(a, b) ON wt.k = u.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa WHERE a > 5 INTERSECT SELECT a, b FROM wb) ss ON wt.k = ss.a ORDER BY 1, 2;
SELECT wt.k, ss FROM wt LEFT JOIN (SELECT a, b FROM wa EXCEPT SELECT a, b FROM wb) ss ON wt.k = ss.a WHERE wt.k > 8 ORDER BY 1, 2;
