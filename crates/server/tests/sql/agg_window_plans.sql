-- P1-153: aggregate and window planning (planagg.c MIN/MAX InitPlans,
-- WindowAgg run conditions, quals pushed into window subqueries,
-- redundant window keys, no re-sort between windows of one order).
CREATE TABLE mm (a int, b int, c text);
INSERT INTO mm SELECT g, g % 10, 'v' || (g % 7) FROM generate_series(1, 5000) g;
INSERT INTO mm VALUES (NULL, NULL, NULL);
CREATE INDEX mm_a ON mm (a);
CREATE INDEX mm_b_a ON mm (b, a);
ANALYZE mm;

-- MIN/MAX through an index
EXPLAIN (COSTS OFF) SELECT min(a) FROM mm;
SELECT min(a) FROM mm;
EXPLAIN (COSTS OFF) SELECT max(a) FROM mm;
SELECT max(a) FROM mm;
EXPLAIN (COSTS OFF) SELECT min(a), max(a) FROM mm;
SELECT min(a), max(a) FROM mm;
EXPLAIN (COSTS OFF) SELECT max(a) FROM mm WHERE a < 100;
SELECT max(a) FROM mm WHERE a < 100;
EXPLAIN (COSTS OFF) SELECT max(a) FROM mm WHERE b = 3;
SELECT max(a) FROM mm WHERE b = 3;
EXPLAIN (COSTS OFF) SELECT max(a) + 1 AS m FROM mm HAVING max(a) > 10;
SELECT max(a) + 1 AS m FROM mm HAVING max(a) > 10;
SELECT max(a) FROM mm HAVING max(a) < 10;
SELECT min(a) FROM mm WHERE a > 10000;
EXPLAIN (COSTS OFF) SELECT max(a), max(a) FROM mm WHERE a IS NOT NULL;
SELECT max(a), max(a) FROM mm WHERE a IS NOT NULL;
-- not MIN/MAX-able: count, GROUP BY, DISTINCT inputs, no index
EXPLAIN (COSTS OFF) SELECT max(a), count(*) FROM mm;
SELECT max(a), count(*) FROM mm;
EXPLAIN (COSTS OFF) SELECT b, max(a) FROM mm GROUP BY b ORDER BY b;
SELECT b, max(a) FROM mm GROUP BY b ORDER BY b;
EXPLAIN (COSTS OFF) SELECT max(c) FROM mm;
SELECT max(c) FROM mm;
SELECT min(a) FROM mm WHERE false;
PREPARE mmp(int) AS SELECT min(a) FROM mm WHERE a > $1;
EXECUTE mmp(4990);
EXECUTE mmp(6000);

-- run conditions
CREATE TABLE emp (dep text, id int, sal int);
INSERT INTO emp VALUES ('a', 1, 10), ('a', 2, 20), ('a', 3, 20), ('a', 4, 40),
  ('b', 5, 5), ('b', 6, 15), ('c', 7, 7), ('c', 8, 7), ('c', 9, 1), ('c', 10, NULL);
ANALYZE emp;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) rn FROM emp) s WHERE rn < 4;
SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) rn FROM emp) s WHERE rn < 4;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT dep, id, rank() OVER (PARTITION BY dep ORDER BY sal) r FROM emp) s
WHERE r <= 1;
SELECT * FROM (SELECT dep, id, rank() OVER (PARTITION BY dep ORDER BY sal) r FROM emp) s
WHERE r <= 1 ORDER BY dep, id;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT id, count(*) OVER (ORDER BY id) c FROM emp) s WHERE 3 >= c;
SELECT * FROM (SELECT id, count(*) OVER (ORDER BY id) c FROM emp) s WHERE 3 >= c;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT id, count(*) OVER (ORDER BY id DESC
  ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) c FROM emp) s WHERE c >= 8;
SELECT * FROM (SELECT id, count(*) OVER (ORDER BY id DESC
  ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) c FROM emp) s WHERE c >= 8;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT dep, count(*) OVER (PARTITION BY dep) c FROM emp) s WHERE c = 2;
SELECT * FROM (SELECT dep, count(*) OVER (PARTITION BY dep) c FROM emp) s WHERE c = 2;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT id, dense_rank() OVER (ORDER BY sal) d FROM emp) s WHERE d = 2;
SELECT * FROM (SELECT id, dense_rank() OVER (ORDER BY sal) d FROM emp) s WHERE d = 2 ORDER BY id;
-- a lower window's run condition: passes rows through, filtered on top
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT dep, id,
  row_number() OVER (PARTITION BY dep ORDER BY id) rn,
  sum(sal) OVER (ORDER BY id) s FROM emp) x WHERE rn <= 2;
SELECT * FROM (SELECT dep, id,
  row_number() OVER (PARTITION BY dep ORDER BY id) rn,
  sum(sal) OVER (ORDER BY id) s FROM emp) x WHERE rn <= 2 ORDER BY id;
-- not run conditions
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) rn FROM emp) s WHERE rn > 3;
SELECT * FROM (SELECT id, row_number() OVER (ORDER BY id) rn FROM emp) s WHERE rn > 3;
SELECT * FROM (SELECT id, count((SELECT 1)) OVER (ORDER BY id) c FROM emp) s WHERE c = 1;
SELECT * FROM (SELECT id, count(*) OVER (ORDER BY id
  ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW EXCLUDE CURRENT ROW) c FROM emp) s
WHERE c < 2;
SELECT * FROM (SELECT id, sum(sal) OVER (ORDER BY id) s FROM emp) x WHERE s < 30;

-- quals on PARTITION BY columns go into the subquery
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT dep, id, sum(sal) OVER (PARTITION BY dep) s FROM emp) x
WHERE dep = 'b';
SELECT * FROM (SELECT dep, id, sum(sal) OVER (PARTITION BY dep) s FROM emp) x
WHERE dep = 'b' ORDER BY id;
EXPLAIN (COSTS OFF)
SELECT * FROM (SELECT dep, id, sum(sal) OVER (PARTITION BY dep) s FROM emp) x
WHERE id = 2;
SELECT * FROM (SELECT dep, id, sum(sal) OVER (PARTITION BY dep) s FROM emp) x
WHERE id = 2;

-- redundant window keys, one sort for windows of one order
EXPLAIN (COSTS OFF)
SELECT dep, id, rank() OVER (PARTITION BY dep ORDER BY dep, id) FROM emp WHERE dep = 'a';
SELECT dep, id, rank() OVER (PARTITION BY dep ORDER BY dep, id) FROM emp WHERE dep = 'a';
EXPLAIN (COSTS OFF)
SELECT id, sum(sal) OVER (PARTITION BY dep ORDER BY id),
  count(*) OVER (PARTITION BY dep), row_number() OVER (ORDER BY id)
FROM emp ORDER BY id;
SELECT id, sum(sal) OVER (PARTITION BY dep ORDER BY id),
  count(*) OVER (PARTITION BY dep), row_number() OVER (ORDER BY id)
FROM emp ORDER BY id;
EXPLAIN (COSTS OFF, VERBOSE)
SELECT id, row_number() OVER w1, rank() OVER w1, count(*) OVER w2
FROM emp WINDOW w1 AS (PARTITION BY dep ORDER BY id), w2 AS (ORDER BY id);
-- grouping sets: WHERE a = b doesn't order the grouped rows
SELECT b, a, count(*) FROM mm WHERE a = b GROUP BY GROUPING SETS ((b), (a, b), ())
ORDER BY b, a;
