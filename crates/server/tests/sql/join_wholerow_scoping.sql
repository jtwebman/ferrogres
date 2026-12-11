-- P1-220: whole-row references nulled by outer joins (join.sql, bug
-- #5025), UPDATE FROM / DELETE USING items that can't see the target, and
-- FOR UPDATE of a join alias.
CREATE TABLE wr_i4 (f1 int4);
INSERT INTO wr_i4 VALUES (0), (123456), (-123456), (2147483647), (-2147483647);
CREATE TABLE wr_i8 (q1 int8, q2 int8);
INSERT INTO wr_i8 VALUES (123, 456), (123, 4567890123456789),
  (4567890123456789, 123), (4567890123456789, 4567890123456789),
  (4567890123456789, -4567890123456789);

-- a table's, a pulled-up subquery's, a subquery scan's whole row
SELECT t1.q2, count(t2.*) FROM wr_i8 t1 LEFT JOIN wr_i8 t2 ON (t1.q2 = t2.q1)
GROUP BY t1.q2 ORDER BY 1;
SELECT t1.q2, count(t2.*) FROM wr_i8 t1
  LEFT JOIN (SELECT * FROM wr_i8) t2 ON (t1.q2 = t2.q1)
GROUP BY t1.q2 ORDER BY 1;
SELECT t1.q2, count(t2.*) FROM wr_i8 t1
  LEFT JOIN (SELECT * FROM wr_i8 OFFSET 0) t2 ON (t1.q2 = t2.q1)
GROUP BY t1.q2 ORDER BY 1;
SELECT t1.q2, count(t2.*) FROM wr_i8 t1
  LEFT JOIN (SELECT q1, CASE WHEN q2 = 1 THEN 1 ELSE q2 END AS q2 FROM wr_i8) t2
  ON (t1.q2 = t2.q1)
GROUP BY t1.q2 ORDER BY 1;
SELECT t1.q1, t2, t2 IS NULL FROM wr_i8 t1 LEFT JOIN wr_i8 t2 ON t1.q2 = t2.q1
ORDER BY 1, 2;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT t1.q2, count(t2.*) FROM wr_i8 t1 LEFT JOIN wr_i8 t2 ON (t1.q2 = t2.q1)
GROUP BY t1.q2;

-- a join alias's
SELECT t1.q2, count(t23) FROM wr_i8 t1
  LEFT JOIN (wr_i8 t2 JOIN wr_i4 t3 ON t3.f1 = 0) t23 ON (t1.q2 = t23.q1)
GROUP BY t1.q2 ORDER BY 1;
SELECT t23, count(*) FROM wr_i8 t1
  LEFT JOIN (wr_i8 t2 JOIN wr_i4 t3 ON t3.f1 = 0) t23 ON (t1.q2 = t23.q1)
GROUP BY t23 ORDER BY 1;

-- a zero-column join's, from a subquery and a lateral function
SELECT t1.q1, t1.q2, (SELECT t23::text) FROM wr_i8 t1
  LEFT JOIN ((SELECT FROM wr_i4 WHERE f1 = 0) t2
             CROSS JOIN (SELECT FROM wr_i4 WHERE f1 = 0) t3) t23
  ON (t1.q1 = 123)
ORDER BY 1, 2;
SELECT t1.q1, t1.q2, f FROM wr_i8 t1
  LEFT JOIN ((SELECT FROM wr_i4 WHERE f1 = 0) t2
             LEFT JOIN (SELECT FROM wr_i4 WHERE f1 = 0) t3 ON true) t23
  ON (t1.q1 = 123),
  length(t23::text) f
ORDER BY 1, 2;

-- with lateral references
SELECT j FROM wr_i4 i4
  LEFT JOIN (LATERAL (VALUES (i4.f1)) AS v(a) CROSS JOIN wr_i8 i8) AS j
  ON (j.q1 = 123 AND j.q2 = 456),
  wr_i4 i4b
WHERE i4.f1 = 0
ORDER BY 1;
SELECT i4.f1, (SELECT j::text) FROM wr_i4 i4
  LEFT JOIN (LATERAL (SELECT i4.f1) ss(x) CROSS JOIN (SELECT 1) s2(y)) j
  ON (i4.f1 = 0)
ORDER BY 1;
SELECT ss.x, count(*) FROM wr_i8 a
  LEFT JOIN (wr_i4 b CROSS JOIN (SELECT 1 AS c) s) j ON a.q1 = j.f1
  CROSS JOIN LATERAL (SELECT j AS x) ss
WHERE ss.x::text IS NOT NULL
GROUP BY ROLLUP (ss.x);

-- UPDATE FROM / DELETE USING can't read the target
CREATE TEMP TABLE xx1 AS SELECT f1 AS x1, -f1 AS x2 FROM wr_i4;
UPDATE xx1 SET x2 = f1 FROM (SELECT * FROM wr_i4 WHERE f1 = x1) ss;
UPDATE xx1 SET x2 = f1 FROM (SELECT * FROM wr_i4 WHERE f1 = xx1.x1) ss;
UPDATE xx1 SET x2 = f1 FROM LATERAL (SELECT * FROM wr_i4 WHERE f1 = x1) ss;
UPDATE xx1 SET x2 = f1 FROM xx1, LATERAL (SELECT * FROM wr_i4 WHERE f1 = x1) ss;
DELETE FROM xx1 USING (SELECT * FROM wr_i4 WHERE f1 = x1) ss;
DELETE FROM xx1 USING (SELECT * FROM wr_i4 WHERE f1 = xx1.x1) ss;
DELETE FROM xx1 USING LATERAL (SELECT * FROM wr_i4 WHERE f1 = x1) ss;
UPDATE xx1 SET x2 = f1 FROM wr_i4 WHERE f1 = x1 RETURNING *;

-- FOR UPDATE of a join
CREATE TABLE wr_t1 (a int, b int);
CREATE TABLE wr_t2 (a int, b int);
CREATE TABLE wr_t3 (x int, y int);
SELECT foo.*, unnamed_join.* FROM
  wr_t1 JOIN wr_t2 USING (a) AS foo, wr_t3 AS unnamed_join
  FOR UPDATE OF foo;
SELECT bar.*, unnamed_join.* FROM
  (wr_t1 JOIN wr_t2 USING (a) AS foo) AS bar, wr_t3 AS unnamed_join
  FOR UPDATE OF bar;
SELECT * FROM wr_t1 JOIN wr_t2 USING (a) AS foo FOR UPDATE OF wr_t1;

-- P1-225: PlaceHolderVars computed at joins: a join alias's whole row
-- (EXPLAIN shows ROW(...) / '()'::record at the join)
ANALYZE wr_i4;
ANALYZE wr_i8;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT t1.q2, count(t23) FROM wr_i8 t1
  LEFT JOIN (wr_i8 t2 JOIN wr_i4 t3 ON t3.f1 = 0) t23 ON (t1.q2 = t23.q1)
GROUP BY t1.q2 ORDER BY 1;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT t1.q1, t1.q2, (SELECT t23::text) FROM wr_i8 t1
  LEFT JOIN ((SELECT FROM wr_i4 WHERE f1 = 0) t2
             CROSS JOIN (SELECT FROM wr_i4 WHERE f1 = 0) t3) t23
  ON (t1.q1 = 123)
ORDER BY 1, 2;
-- passed to a LATERAL subquery as a parameter
EXPLAIN (VERBOSE, COSTS OFF)
SELECT ss.j FROM
  wr_i4 a LEFT JOIN (wr_i4 b CROSS JOIN wr_i4 c) j ON true,
  LATERAL ((SELECT j OFFSET 0) UNION ALL SELECT null) ss;
SELECT ss.j FROM
  wr_i4 a LEFT JOIN (wr_i4 b CROSS JOIN wr_i4 c) j ON true,
  LATERAL ((SELECT j OFFSET 0) UNION ALL SELECT null) ss
ORDER BY 1 LIMIT 5;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT ss.x FROM wr_i4 a, LATERAL (SELECT a.f1 UNION ALL SELECT null) ss(x);

-- a pulled-up subquery's variable-free output needing a join (the outer
-- join above can't commute below where it is computed)
SELECT foo1.join_key AS foo1_id, foo3.join_key AS foo3_id, bug_field FROM
  (VALUES (0), (1)) foo1(join_key)
LEFT JOIN
  (SELECT join_key, bug_field FROM
    (SELECT ss1.join_key, ss1.bug_field FROM
      (SELECT f1 AS join_key, 666 AS bug_field FROM wr_i4 i1) ss1
    ) foo2
   LEFT JOIN
    (SELECT q1 AS join_key FROM wr_i8 i2) ss2
   USING (join_key)
  ) foo3
USING (join_key);
SELECT count(*) FROM wr_i4 t1 LEFT JOIN
  (SELECT b.q1 AS bx, 1 AS one FROM wr_i4 a LEFT JOIN wr_i8 b ON a.f1 = b.q2) t2
    ON true
  LEFT JOIN LATERAL
    (SELECT c.f1 AS cnt FROM wr_i4 c WHERE c.f1 = t2.one OFFSET 0) t3
    ON t2.bx = t3.cnt;

-- P1-380: a whole row inside a pulled-up subquery's placeholder is the
-- scan's whole-row value, passed down as a nestloop param
CREATE TABLE wr_i2 (f1 int2);
INSERT INTO wr_i2 VALUES (0), (1234), (-1234), (32767), (-32767);
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM wr_i4 i LEFT JOIN
  LATERAL (SELECT coalesce(i, i) FROM wr_i2 j WHERE i.f1 = j.f1) k ON true;
SELECT * FROM wr_i4 i LEFT JOIN
  LATERAL (SELECT coalesce(i, i) FROM wr_i2 j WHERE i.f1 = j.f1) k ON true
ORDER BY 1;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM wr_i4 i JOIN
  LATERAL (SELECT coalesce(i, i) FROM wr_i2 j WHERE i.f1 = j.f1) k ON true;
SELECT * FROM wr_i4 i JOIN
  LATERAL (SELECT coalesce(i, i) FROM wr_i2 j WHERE i.f1 = j.f1) k ON true
ORDER BY 1;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM wr_i4 i LEFT JOIN
  (SELECT coalesce(j, j) c, f1 FROM wr_i2 j) k ON i.f1 = k.f1;
SELECT * FROM wr_i4 i LEFT JOIN
  (SELECT coalesce(j, j) c, f1 FROM wr_i2 j) k ON i.f1 = k.f1 ORDER BY 1;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM wr_i4 i LEFT JOIN
  LATERAL (SELECT coalesce(i, i), coalesce(j, j) FROM wr_i2 j, wr_i8 t
           WHERE i.f1 = j.f1 AND t.q1 = j.f1) k ON true;
SELECT * FROM wr_i4 i LEFT JOIN
  LATERAL (SELECT coalesce(i, i), coalesce(j, j) FROM wr_i2 j, wr_i8 t
           WHERE i.f1 = j.f1 AND t.q1 = j.f1) k ON true ORDER BY 1;
