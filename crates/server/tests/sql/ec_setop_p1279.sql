-- P1-279: zero-column set ops (no Sort), hashed nodes Disabled, broken
-- cross-type equivalence classes (equivclass.c
-- generate_base_implied_equalities_broken), no-commutator EC join clauses,
-- leaky quals kept out of classes under RLS, one-row VALUES set-op leaves,
-- UNION ALL leaves planned for the LIMIT.
CREATE TABLE z1 (a int);
INSERT INTO z1 SELECT generate_series(1, 5);
SELECT FROM z1 UNION SELECT FROM z1;
SELECT FROM z1 INTERSECT ALL SELECT FROM generate_series(1, 3);
SELECT FROM z1 EXCEPT ALL SELECT FROM generate_series(1, 3);
SET enable_hashagg = off;
EXPLAIN (COSTS OFF) SELECT FROM z1 UNION SELECT FROM z1;
EXPLAIN (COSTS OFF) SELECT FROM z1 INTERSECT SELECT FROM z1;
EXPLAIN (COSTS OFF) SELECT '123'::xid UNION SELECT '123'::xid;
RESET enable_hashagg;
SET enable_sort = off;
EXPLAIN (COSTS OFF) SELECT FROM z1 INTERSECT SELECT FROM z1;
RESET enable_sort;

CREATE TYPE ia1;
CREATE FUNCTION ia1in(cstring) RETURNS ia1 STRICT IMMUTABLE LANGUAGE internal AS 'int8in';
CREATE FUNCTION ia1out(ia1) RETURNS cstring STRICT IMMUTABLE LANGUAGE internal AS 'int8out';
CREATE TYPE ia1 (input = ia1in, output = ia1out, like = int8);
CREATE CAST (int8 AS ia1) WITHOUT FUNCTION;
CREATE CAST (ia1 AS int8) WITHOUT FUNCTION;
CREATE FUNCTION ia1eq(ia1, ia1) RETURNS bool STRICT IMMUTABLE LANGUAGE internal AS 'int8eq';
CREATE OPERATOR = (procedure = ia1eq, leftarg = ia1, rightarg = ia1, commutator = =,
  restrict = eqsel, join = eqjoinsel, merges);
ALTER OPERATOR FAMILY integer_ops USING btree ADD OPERATOR 3 = (ia1, ia1);
CREATE FUNCTION ia1eq(int8, ia1) RETURNS bool STRICT IMMUTABLE LANGUAGE internal AS 'int8eq';
CREATE OPERATOR = (procedure = ia1eq, leftarg = int8, rightarg = ia1,
  restrict = eqsel, join = eqjoinsel, merges);
ALTER OPERATOR FAMILY integer_ops USING btree ADD OPERATOR 3 = (int8, ia1);
CREATE TABLE e1 (ff int8 PRIMARY KEY, f1 ia1);
CREATE TABLE e2 (xf int8 PRIMARY KEY, x1 ia1);
INSERT INTO e1 SELECT g, (g % 7)::int8::ia1 FROM generate_series(1, 50) g;
INSERT INTO e2 SELECT g, (g % 45)::int8::ia1 FROM generate_series(1, 50) g;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT * FROM e1, e2 WHERE ff = x1 AND ff = '42'::int8;
SELECT * FROM e1, e2 WHERE ff = x1 AND ff = '42'::int8 ORDER BY xf;
EXPLAIN (COSTS OFF) SELECT * FROM e1, e2 WHERE ff = x1 AND '42'::int8 = x1;
SELECT * FROM e1, e2 WHERE ff = x1 AND '42'::int8 = x1 ORDER BY xf;
EXPLAIN (COSTS OFF) SELECT * FROM e2 n JOIN e1 p ON p.f1::int8 = (n.xf + n.xf)::ia1;
SELECT * FROM e2 n JOIN e1 p ON p.f1::int8 = (n.xf + n.xf)::ia1 ORDER BY 1, 3;
ALTER TABLE e1 ENABLE ROW LEVEL SECURITY;
CREATE POLICY p1 ON e1 USING (f1 < '5'::ia1);
CREATE ROLE regress_p1279;
GRANT SELECT ON e1, e2 TO regress_p1279;
SET SESSION AUTHORIZATION regress_p1279;
EXPLAIN (COSTS OFF) SELECT * FROM e2 a, e1 b WHERE a.xf = b.ff AND a.xf = 43::bigint::ia1;
SELECT * FROM e2 a, e1 b WHERE a.xf = b.ff AND a.xf = 3::bigint::ia1;
RESET SESSION AUTHORIZATION;
RESET enable_hashjoin;
RESET enable_mergejoin;

EXPLAIN (COSTS OFF) SELECT * FROM (VALUES (1)) v;
SELECT * FROM (VALUES (1, 'a')) v(a, b) UNION ALL (VALUES (2, 'b'));
CREATE TABLE k1 (u int, th int, tt int);
CREATE TABLE k2 (u int, th int, tt int);
INSERT INTO k1 SELECT g, g % 1000, g FROM generate_series(1, 10000) g;
INSERT INTO k2 SELECT g, g % 1000, g FROM generate_series(1, 10000) g;
CREATE INDEX ON k1 (tt);
ANALYZE k1, k2;
EXPLAIN (COSTS OFF)
SELECT t1.u FROM k1 t1 JOIN k2 t2 ON t1.tt = t2.tt AND t2.th = 0
UNION ALL (VALUES (1)) LIMIT 1;
SELECT t1.u FROM k1 t1 JOIN k2 t2 ON t1.tt = t2.tt AND t2.th = 0
UNION ALL (VALUES (1)) LIMIT 1;
EXPLAIN (COSTS OFF, VERBOSE) SELECT th + 1 FROM k1 t1 EXCEPT SELECT u FROM k2 t2;
