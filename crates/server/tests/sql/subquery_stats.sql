-- P1-159: column statistics through subqueries and CTEs (selfuncs.c
-- examine_simple_variable, RTE_SUBQUERY / RTE_CTE): a subquery column that
-- is a plain column of a table below has that column's statistics; DISTINCT
-- and GROUP BY stop there (the only such column is unique); set operations
-- and grouping sets punt. Widths of subquery columns are their Vars'.
CREATE TABLE ss (a int, b int, c text);
INSERT INTO ss SELECT g % 50, g % 7, 'v' || g % 3 FROM generate_series(1, 2000) g;
INSERT INTO ss SELECT NULL, g, NULL FROM generate_series(1, 40) g;
CREATE TABLE st (x int, y text);
INSERT INTO st SELECT g % 120, repeat('y', g % 5) FROM generate_series(1, 600) g;
CREATE TABLE su (k int, v int);
INSERT INTO su SELECT g % 500, g % 3 FROM generate_series(1, 3000) g;
ANALYZE ss, st, su;

-- quals on subquery columns: MCVs, histogram, NULL fraction
EXPLAIN SELECT * FROM (SELECT * FROM ss ORDER BY a) s WHERE a = 3;
EXPLAIN SELECT * FROM (SELECT * FROM ss ORDER BY a) s WHERE b < 3;
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s WHERE a > 40;
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s WHERE a IS NULL;
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s WHERE c = 'v1';
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s WHERE c LIKE 'v%';
EXPLAIN SELECT * FROM (SELECT * FROM ss LIMIT 1000) s WHERE a = 3;
-- nested subqueries
EXPLAIN SELECT * FROM (SELECT * FROM (SELECT * FROM ss OFFSET 0) s1 OFFSET 0) s2 WHERE a = 3;

-- joins on subquery columns
EXPLAIN SELECT * FROM (SELECT * FROM ss ORDER BY a) s JOIN st ON s.a = st.x;
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s JOIN (SELECT * FROM st OFFSET 0) t ON s.a = t.x;
EXPLAIN SELECT * FROM (SELECT * FROM ss ORDER BY a) s JOIN ss t ON s.a = t.a AND s.b = t.b;
EXPLAIN SELECT * FROM (SELECT * FROM ss OFFSET 0) s LEFT JOIN st ON s.a = st.x;
SET enable_hashjoin = off;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT * FROM ss ORDER BY a) s JOIN st ON s.a = st.x;
RESET enable_hashjoin;

-- group estimates over subquery columns
EXPLAIN SELECT a, count(*) FROM (SELECT a FROM ss OFFSET 0) s GROUP BY a;
EXPLAIN SELECT a, b FROM (SELECT a, b FROM ss OFFSET 0) s GROUP BY a, b;
EXPLAIN SELECT a, count(*) FROM (SELECT a FROM ss LIMIT 1000) s GROUP BY a;

-- DISTINCT and GROUP BY: no statistics, but the only key is unique
EXPLAIN SELECT * FROM (SELECT DISTINCT a, b FROM ss) s LEFT JOIN st ON s.a = st.x;
EXPLAIN SELECT a FROM (SELECT DISTINCT a FROM ss) s GROUP BY a;
EXPLAIN SELECT a, b FROM (SELECT DISTINCT a, b FROM ss) s GROUP BY a, b;
EXPLAIN SELECT k FROM (SELECT DISTINCT k FROM su) s GROUP BY k;
EXPLAIN SELECT k, max(v) FROM (SELECT DISTINCT k, v FROM su) s GROUP BY k;
EXPLAIN SELECT k, count(*) FROM (SELECT k FROM su GROUP BY k) s GROUP BY k;
EXPLAIN SELECT k, max(v + n) FROM (SELECT k, v, count(*) AS n FROM su GROUP BY k, v) s GROUP BY k;

-- set operations and grouping sets punt
EXPLAIN SELECT a, count(*) FROM (SELECT a FROM ss UNION SELECT x FROM st) s GROUP BY a;
EXPLAIN SELECT a, count(*) FROM (SELECT a FROM ss UNION ALL SELECT x FROM st) s GROUP BY a;
EXPLAIN SELECT a, count(*) FROM (SELECT a FROM ss INTERSECT SELECT x FROM st) s GROUP BY a;
EXPLAIN SELECT a, b, count(*) FROM (SELECT a, b FROM ss GROUP BY GROUPING SETS ((a), (b))) s GROUP BY a, b;
-- set operation inputs: their own columns' statistics
EXPLAIN SELECT a FROM ss INTERSECT SELECT x FROM st;
EXPLAIN SELECT b FROM ss EXCEPT SELECT x FROM st;

-- materialized CTEs: statistics, but their types' widths
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM ss) SELECT * FROM w WHERE a = 3;
EXPLAIN WITH w AS MATERIALIZED (SELECT * FROM ss) SELECT a, count(*) FROM w GROUP BY a;
EXPLAIN WITH w AS MATERIALIZED (SELECT DISTINCT a FROM ss) SELECT * FROM w WHERE a = 3;
EXPLAIN WITH w AS MATERIALIZED (SELECT a FROM ss UNION SELECT x FROM st) SELECT * FROM w WHERE a = 3;

-- a subquery column's width is its Var's
EXPLAIN SELECT * FROM (SELECT a, c || 'x' AS cx FROM ss ORDER BY a) s JOIN st ON s.a = st.x;

-- results
SELECT count(*) FROM (SELECT * FROM ss ORDER BY a) s JOIN st ON s.a = st.x;
SELECT count(*) FROM (SELECT DISTINCT a FROM ss) s WHERE a = 3;
