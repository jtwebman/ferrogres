-- Plans and EXPLAIN of DML and whole-row references (P1-240): parts of
-- upstream returning.sql, merge.sql, rowsecurity.sql and rowtypes.sql.
CREATE TABLE tt (a int, b int);
INSERT INTO tt VALUES (1, 2), (NULL, NULL);

-- a WITH query's / subquery's whole row stays a whole-row Var
EXPLAIN (VERBOSE, COSTS OFF)
WITH r(a, b) AS MATERIALIZED (VALUES (1, ROW(1, 2)), (NULL, NULL))
SELECT r, r IS NULL AS isnull, r IS NOT NULL AS isnotnull FROM r;
WITH r(a, b) AS MATERIALIZED (VALUES (1, ROW(1, 2)), (NULL, NULL))
SELECT r, r IS NULL AS isnull, r IS NOT NULL AS isnotnull FROM r;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT s, s IS NULL FROM (SELECT a, b FROM tt OFFSET 0) s;
-- a pulled-up VALUES list's whole row is a ROW of its columns
EXPLAIN (VERBOSE, COSTS OFF)
SELECT r, r IS NULL AS isnull
FROM (VALUES (1, ROW(1, 2)), (1, ROW(NULL, NULL)), (NULL, NULL)) r(a, b);
SELECT r, r IS NULL AS isnull
FROM (VALUES (1, ROW(1, 2)), (1, ROW(NULL, NULL)), (NULL, NULL)) r(a, b);

-- a sole FROM-less subquery is pulled up; an InitPlan qual is one-time
EXPLAIN (VERBOSE, COSTS OFF) SELECT s.x FROM (SELECT 1 AS x) s;
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 WHERE (SELECT true);
EXPLAIN (VERBOSE, COSTS OFF)
SELECT (SELECT x FROM (SELECT t.a AS x) s WHERE (SELECT x > 0)) FROM tt t;
SELECT (SELECT x FROM (SELECT t.a AS x) s WHERE (SELECT x > 0)) FROM tt t;
EXPLAIN (VERBOSE, COSTS OFF)
WITH cte(c) AS MATERIALIZED (SELECT ROW(1, 2)),
     cte2(c) AS (SELECT * FROM cte)
SELECT * FROM cte2 AS t
WHERE (SELECT * FROM (SELECT c AS c1) s WHERE (SELECT (c1).f1 > 0)) IS NOT NULL;

-- whole rows of an inheritance tree are computed by its members
CREATE TABLE t1 (a int, b text);
CREATE TABLE t2 (c float) INHERITS (t1);
CREATE TABLE t3 (id serial, c text, b text, a int);
ALTER TABLE t3 INHERIT t1;
INSERT INTO t1 VALUES (1, 'one'), (2, 'two');
INSERT INTO t2 VALUES (3, 'three', 3.5);
INSERT INTO t3 (c, b, a) VALUES ('x', 'four', 4);
EXPLAIN (COSTS OFF) SELECT *, t1 FROM t1 WHERE a % 2 = 0;
EXPLAIN (VERBOSE, COSTS OFF) SELECT *, t1 FROM t1;
SELECT *, t1 FROM t1 ORDER BY a;
CREATE TABLE pt (a int, b text) PARTITION BY LIST (a);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES IN (1);
CREATE TABLE pt2 (b text, a int);
ALTER TABLE pt ATTACH PARTITION pt2 FOR VALUES IN (2);
INSERT INTO pt VALUES (1, 'a'), (2, 'b');
EXPLAIN (VERBOSE, COSTS OFF) SELECT *, pt FROM pt;
SELECT *, pt FROM pt ORDER BY a;

-- InitPlans of a removed relation's security quals stay, unused
CREATE TABLE ref_tbl (a int);
INSERT INTO ref_tbl VALUES (1);
CREATE TABLE rls_tbl (a int PRIMARY KEY);
INSERT INTO rls_tbl VALUES (10);
ALTER TABLE rls_tbl ENABLE ROW LEVEL SECURITY;
CREATE POLICY p1 ON rls_tbl USING (EXISTS (SELECT 1 FROM ref_tbl));
CREATE TABLE uaccount (pguser name PRIMARY KEY, seclv int);
CREATE TABLE category (cid int PRIMARY KEY, cname text);
CREATE TABLE document (did int PRIMARY KEY, cid int, dlevel int NOT NULL);
ALTER TABLE document ENABLE ROW LEVEL SECURITY;
CREATE POLICY p1 ON document
  USING (dlevel <= (SELECT seclv FROM uaccount WHERE pguser = current_user));
CREATE ROLE regress_dml_plans;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO regress_dml_plans;
SET ROLE regress_dml_plans;
SET enable_self_join_elimination = on;
EXPLAIN (COSTS OFF) SELECT * FROM rls_tbl r1, rls_tbl r2 WHERE r1.a = r2.a;
SELECT * FROM rls_tbl r1, rls_tbl r2 WHERE r1.a = r2.a;
EXPLAIN (COSTS OFF) SELECT c.cid FROM category c LEFT JOIN document d ON c.cid = d.did;
RESET enable_self_join_elimination;
RESET ROLE;

-- MERGE's hash full join returns unmatched target rows in bucket order
CREATE TABLE target (tid int, balance int);
CREATE TABLE source (sid int, delta int);
INSERT INTO target VALUES (1, 10), (2, 20), (3, 30);
INSERT INTO source VALUES (3, 30), (4, 40);
ANALYZE target;
EXPLAIN (COSTS OFF)
MERGE INTO target t USING source s ON t.tid = s.sid
WHEN MATCHED THEN UPDATE SET balance = 0
WHEN NOT MATCHED THEN INSERT VALUES (s.sid, s.delta)
WHEN NOT MATCHED BY SOURCE THEN DELETE;
BEGIN;
MERGE INTO target t USING source s ON t.tid = s.sid
WHEN MATCHED THEN UPDATE SET balance = 0
WHEN NOT MATCHED THEN INSERT VALUES (s.sid, s.delta)
WHEN NOT MATCHED BY SOURCE THEN DELETE
RETURNING merge_action(), old, new;
ROLLBACK;
SELECT * FROM source s FULL JOIN target t ON s.sid = t.tid;

-- UPDATE/DELETE row marks of the other relations
CREATE TABLE foo (f1 int, f2 text, f3 int, f4 int8);
CREATE TABLE foochild (fc int) INHERITS (foo);
CREATE TABLE bar (b1 int);
CREATE TABLE plain (p1 int);
INSERT INTO foo VALUES (1, 'a', 1, 1);
INSERT INTO foochild VALUES (2, 'b', 2, 2, 2);
INSERT INTO bar VALUES (1), (2);
INSERT INTO plain VALUES (1), (2), (3);
EXPLAIN (VERBOSE, COSTS OFF) UPDATE plain SET p1 = p1 FROM foo WHERE foo.f1 = plain.p1;
EXPLAIN (VERBOSE, COSTS OFF) DELETE FROM plain USING foo WHERE foo.f1 = plain.p1;
EXPLAIN (VERBOSE, COSTS OFF)
UPDATE foo SET f1 = f1 FROM bar WHERE foo.f1 = bar.b1 RETURNING foo.*, bar.b1;
UPDATE foo SET f1 = f1 FROM bar WHERE foo.f1 = bar.b1 RETURNING foo.*, bar.b1;
DELETE FROM plain USING foo WHERE foo.f1 = plain.p1 RETURNING *;
WITH w AS MATERIALIZED (SELECT * FROM bar)
UPDATE plain SET p1 = p1 FROM w WHERE w.b1 = plain.p1 RETURNING plain.*, w;

-- a WITH query's ModifyTable uses its own OLD/NEW aliases
EXPLAIN (VERBOSE, COSTS OFF)
WITH x AS (UPDATE bar SET b1 = b1 RETURNING WITH (OLD AS o, NEW AS n) o.b1)
UPDATE plain SET p1 = p1 RETURNING WITH (OLD AS p, NEW AS q) p.p1, q.p1;

-- whole-row target list entries deparse with their type; stored UPDATEs
-- show only their SET columns
CREATE VIEW wv AS SELECT t1, t1.* FROM t1;
SELECT pg_get_viewdef('wv');
ALTER TABLE foo DROP COLUMN f3;
CREATE FUNCTION foo_upd() RETURNS TABLE (a int, o foo, n foo) LANGUAGE sql
BEGIN ATOMIC
  UPDATE foo SET f1 = f1 + 1 RETURNING WITH (OLD AS o, NEW AS n) o.f1, o, n;
END;
SELECT pg_get_functiondef('foo_upd'::regproc);
