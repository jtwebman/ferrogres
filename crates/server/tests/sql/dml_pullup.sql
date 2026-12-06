-- P1-273: subqueries and sublinks pulled up under UPDATE/DELETE/MERGE
-- (prepjointree.c pull_up_subqueries, pull_up_sublinks): results, RETURNING,
-- triggers and INSTEAD OF views see the right rows; plans flatten.
CREATE SCHEMA s1; SET search_path = s1;
CREATE TABLE src (a int, b int, c int, d int);
CREATE TABLE tgt (a int, b int, c int, d int);
CREATE TABLE ref (ab int, cd int);
INSERT INTO src VALUES (1,2,5,3),(2,3,4,4),(3,1,1,1),(5,5,5,5);
INSERT INTO tgt VALUES (1,0,9,0),(2,0,0,0),(4,4,4,4);
INSERT INTO ref VALUES (3,2),(3,2),(5,0);
MERGE INTO tgt t
USING (SELECT *, (SELECT count(*) FROM ref r
                   WHERE r.ab = s.a + s.b
                     AND r.cd = s.c - s.d) cnt
         FROM src s) s
ON t.a = s.a AND t.b < s.cnt
WHEN MATCHED AND t.c > s.cnt THEN
  UPDATE SET (b, c) = (SELECT s.b, s.cnt);
SELECT * FROM tgt ORDER BY a;
DELETE FROM ref WHERE ctid = (SELECT min(ctid) FROM ref WHERE ab = 3);
MERGE INTO tgt t
USING (SELECT s.a, s.b + r.ab AS x FROM src s JOIN ref r ON r.ab = s.a + 2 WHERE s.c > 0) q
ON t.a = q.a
WHEN MATCHED THEN UPDATE SET d = q.x
WHEN NOT MATCHED THEN INSERT VALUES (q.a, q.x, -1, -1)
WHEN NOT MATCHED BY SOURCE THEN UPDATE SET d = 100
RETURNING merge_action(), t.*, q.*;
SELECT * FROM tgt ORDER BY a, b, c, d;
-- FROM-less sources
MERGE INTO tgt t USING (SELECT 1 AS k, 'x' AS v) o ON t.a = o.k
WHEN MATCHED THEN UPDATE SET b = 77 RETURNING t.*, o.*;
MERGE INTO tgt t USING (SELECT 1 AS k) o ON t.a = o.k
WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING t.*, o.*;
MERGE INTO tgt t USING (SELECT 42 AS k) o ON t.a = o.k
WHEN NOT MATCHED THEN INSERT VALUES (o.k, 0, 0, 0) RETURNING t.*, o.*;
SELECT * FROM tgt ORDER BY a, b, c, d;
-- non-strict source outputs under the outer join
MERGE INTO tgt t USING (SELECT a, coalesce(b, 0) + 1 AS bb, 5 AS five FROM src) s ON t.a = s.a
WHEN MATCHED THEN UPDATE SET c = s.five
WHEN NOT MATCHED THEN INSERT VALUES (s.a + 100, s.bb, s.five, 0)
WHEN NOT MATCHED BY SOURCE THEN UPDATE SET c = -5
RETURNING merge_action(), t.*, s.*;
SELECT * FROM tgt ORDER BY a, b, c, d;
-- non-strict join condition
MERGE INTO tgt t USING (SELECT a, NULL::int AS n FROM src WHERE a < 3) s ON t.a = s.a AND t.d IS NOT DISTINCT FROM s.n
WHEN MATCHED THEN UPDATE SET d = 1
WHEN NOT MATCHED BY SOURCE THEN UPDATE SET d = 2
RETURNING merge_action(), t.*, s.*;
-- UPDATE / DELETE with subqueries in FROM and EXISTS / IN
UPDATE tgt t SET b = s.x FROM (SELECT a, b * 10 AS x, 1 AS one FROM src) s WHERE s.a = t.a RETURNING t.*, s.*, s.x + s.one;
UPDATE tgt t SET c = 0 WHERE EXISTS (SELECT 1 FROM src s WHERE s.a = t.a AND s.b > 2) RETURNING *;
DELETE FROM tgt t USING (SELECT a, a AS a2, a + 1 AS a3 FROM src) s WHERE s.a = t.a RETURNING t.a, s.a2, s.a3, s.*;
DELETE FROM tgt t WHERE t.a IN (SELECT a + 100 FROM src) RETURNING *;
SELECT * FROM tgt ORDER BY a, b, c, d;
CREATE SCHEMA s2; SET search_path = s2;
CREATE TABLE src (a int, b int, c int, d int);
CREATE TABLE tgt (a int, b int, c int, d int);
INSERT INTO src VALUES (1,2,5,3),(2,3,4,4),(3,1,1,1),(5,5,5,5);
INSERT INTO tgt VALUES (1,0,9,0),(2,0,0,0),(4,4,4,4);
-- INSTEAD OF trigger views
CREATE TABLE base (id int, v text);
CREATE TABLE other (id int, w text);
INSERT INTO base VALUES (1,'a'),(2,'b'),(3,'c');
INSERT INTO other VALUES (1,'x'),(2,'y');
CREATE VIEW jv AS SELECT b.id, b.v, o.w, b.id * 10 AS ten FROM base b JOIN other o ON o.id = b.id;
CREATE FUNCTION jv_trig() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE NOTICE '% old=% new=%', TG_OP, OLD, NEW;
  IF TG_OP = 'UPDATE' THEN UPDATE base SET v = NEW.v WHERE id = OLD.id; RETURN NEW;
  ELSIF TG_OP = 'DELETE' THEN DELETE FROM base WHERE id = OLD.id; RETURN OLD;
  ELSE INSERT INTO base VALUES (NEW.id, NEW.v); RETURN NEW; END IF;
END $$;
CREATE TRIGGER jv_t INSTEAD OF INSERT OR UPDATE OR DELETE ON jv FOR EACH ROW EXECUTE FUNCTION jv_trig();
UPDATE jv SET v = v || '!' WHERE id = 1 RETURNING *, old.*, new.*;
UPDATE jv SET v = s.n FROM (SELECT 2 AS i, 'q' || 'r' AS n) s WHERE jv.id = s.i RETURNING jv.*, s.*;
UPDATE jv SET v = 'z' WHERE EXISTS (SELECT 1 FROM other o2 WHERE o2.id = jv.id AND o2.w = 'x') RETURNING *;
UPDATE jv SET (v, w) = (SELECT 'mx', 'my') WHERE id = 1 RETURNING *;
DELETE FROM jv WHERE id = 2 RETURNING *;
MERGE INTO jv USING (SELECT 1 AS id, 'm' AS v UNION ALL SELECT 9, 'n') s ON jv.id = s.id
WHEN MATCHED THEN UPDATE SET v = s.v
WHEN NOT MATCHED THEN INSERT VALUES (s.id, s.v) RETURNING merge_action(), jv.*, s.*;
SELECT * FROM base ORDER BY id;
-- rule on a join view
CREATE VIEW rv AS SELECT b.id, b.v, o.w FROM base b JOIN other o ON o.id = b.id;
CREATE RULE rv_u AS ON UPDATE TO rv DO INSTEAD UPDATE base SET v = new.v FROM other WHERE base.id = other.id AND base.id = old.id RETURNING base.id, base.v, other.w;
UPDATE rv SET v = 'rule' WHERE w = 'x' RETURNING *;
SELECT * FROM base ORDER BY id;
-- auto-updatable view with a subquery in FROM and EXISTS
CREATE VIEW av AS SELECT * FROM base WHERE id IN (SELECT id FROM other);
UPDATE av SET v = 'auto' FROM (SELECT 1 AS k) s WHERE av.id = s.k RETURNING *;
UPDATE av SET v = 'auto2' FROM other o WHERE av.id = o.id RETURNING *;
DELETE FROM av USING other o WHERE av.id = o.id AND o.w = 'none' RETURNING av.v, o.w;
DELETE FROM av WHERE EXISTS (SELECT 1 FROM other WHERE other.id = av.id AND w = 'zzz') RETURNING *;
SELECT * FROM base ORDER BY id;
-- inheritance target and subquery source
CREATE TABLE par (a int, b text);
CREATE TABLE chi (c int) INHERITS (par);
INSERT INTO par VALUES (1,'p1'),(2,'p2');
INSERT INTO chi VALUES (1,'c1',10),(3,'c3',30);
UPDATE par SET b = b || s.t FROM (SELECT a, '+' || a AS t FROM only par) s WHERE s.a = par.a RETURNING par.*, s.*;
MERGE INTO par p USING (SELECT a, b FROM chi WHERE c > 0) s ON p.a = s.a
WHEN MATCHED THEN UPDATE SET b = p.b || '#'
WHEN NOT MATCHED BY SOURCE THEN DELETE RETURNING merge_action(), p.*, s.*;
SELECT tableoid::regclass, * FROM par ORDER BY a, b;
EXPLAIN (verbose, costs off) UPDATE tgt t SET b = s.x FROM (SELECT a, b * 10 AS x, 1 AS one FROM src) s WHERE s.a = t.a RETURNING t.*, s.*, s.x + s.one;
CREATE VIEW bv AS SELECT id, v, id * 2 AS two FROM base;
CREATE TRIGGER bv_t INSTEAD OF INSERT OR UPDATE OR DELETE ON bv FOR EACH ROW EXECUTE FUNCTION jv_trig();
EXPLAIN (verbose, costs off) UPDATE bv SET v = v || '!' WHERE id = 1 RETURNING *, old.*, new.*;
UPDATE bv SET v = v || '!' WHERE id = 1 RETURNING *, old.*, new.*;
EXPLAIN (verbose, costs off) DELETE FROM bv WHERE id = 3 RETURNING *;
DELETE FROM bv WHERE id = 3 RETURNING *;
EXPLAIN (verbose, costs off) UPDATE bv SET (v, two) = (SELECT 'mx', 7) WHERE id = 1 RETURNING *;
UPDATE bv SET (v, two) = (SELECT 'mx', 7) WHERE id = 1 RETURNING *;
SELECT * FROM base ORDER BY id;
CREATE SCHEMA s3; SET search_path = s3;
CREATE TABLE par (a int, b text);
CREATE TABLE chi (c int) INHERITS (par);
INSERT INTO par VALUES (1,'p1'),(2,'p2'),(5,'p5');
INSERT INTO chi VALUES (1,'c1',10),(3,'c3',30);
CREATE TABLE pt (a int, b text) PARTITION BY RANGE (a);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (3);
CREATE TABLE pt2 PARTITION OF pt FOR VALUES FROM (3) TO (10);
INSERT INTO pt VALUES (1,'x'),(2,'y'),(3,'z'),(4,'w');
CREATE TABLE k (a int, w text);
INSERT INTO k VALUES (1,'k1'),(3,'k3'),(4,'k4');
UPDATE par SET b = b || '!' WHERE EXISTS (SELECT 1 FROM k WHERE k.a = par.a) RETURNING tableoid::regclass, *;
UPDATE par SET b = b || '?' WHERE a IN (SELECT a + 1 FROM k) RETURNING tableoid::regclass, *;
DELETE FROM par WHERE NOT EXISTS (SELECT 1 FROM k WHERE k.a = par.a) RETURNING tableoid::regclass, *;
UPDATE pt SET a = a + 4 WHERE a IN (SELECT a FROM k) RETURNING tableoid::regclass, *;
UPDATE pt SET b = s.w FROM (SELECT a - 4 AS a, w || '+' AS w FROM k) s WHERE pt.a - 4 = s.a + 4 RETURNING tableoid::regclass, pt.*, s.*;
DELETE FROM pt USING (SELECT a FROM k WHERE w <> 'k1') s WHERE pt.a = s.a + 4 RETURNING pt.*, s.a;
SELECT tableoid::regclass, * FROM par ORDER BY 1, 2;
SELECT tableoid::regclass, * FROM pt ORDER BY 1, 2;
MERGE INTO pt USING (SELECT a, w FROM k) s ON pt.a = s.a
WHEN MATCHED THEN UPDATE SET b = s.w
WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.w)
RETURNING merge_action(), pt.*, s.*;
SELECT tableoid::regclass, * FROM pt ORDER BY 1, 2;
-- outer joins in FROM with subqueries
CREATE TABLE u (a int, b int);
INSERT INTO u VALUES (1,1),(2,2),(3,3);
UPDATE u SET b = coalesce(s.x, -1) FROM u u2 LEFT JOIN (SELECT a, a * 100 AS x FROM k) s ON s.a = u2.a WHERE u2.a = u.a RETURNING u.*, s.*;
UPDATE u SET b = s.c FROM u u2 LEFT JOIN (SELECT a, 7 AS c FROM k) s ON s.a = u2.a WHERE u2.a = u.a RETURNING u.*, s.*;
-- RLS
CREATE TABLE r (a int, owner text);
INSERT INTO r VALUES (1,'me'),(2,'you'),(3,'me');
CREATE ROLE p1273u;
GRANT ALL ON r, k TO p1273u;
ALTER TABLE r ENABLE ROW LEVEL SECURITY;
CREATE POLICY rp ON r USING (owner = 'me' AND a IN (SELECT a FROM k));
SET ROLE p1273u;
UPDATE r SET owner = owner || '2' FROM (SELECT a FROM k) s WHERE s.a = r.a RETURNING *;
DELETE FROM r WHERE EXISTS (SELECT 1 FROM k WHERE k.a = r.a) RETURNING *;
RESET ROLE;
SELECT * FROM r ORDER BY a;
-- WITH and data-modifying CTEs
WITH s AS (SELECT a, w FROM k) UPDATE u SET b = 0 FROM s WHERE s.a = u.a RETURNING u.*, s.w;
WITH d AS (DELETE FROM u WHERE a IN (SELECT a FROM k) RETURNING *) SELECT * FROM d;
SELECT * FROM u ORDER BY a;
-- triggers seeing the right OLD/NEW
CREATE TABLE tt (a int, b text);
INSERT INTO tt VALUES (1,'a'),(2,'b');
CREATE FUNCTION tt_trig() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN RAISE NOTICE '% % old=% new=%', TG_WHEN, TG_OP, OLD, NEW; RETURN COALESCE(NEW, OLD); END $$;
CREATE TRIGGER tt_b BEFORE UPDATE OR DELETE ON tt FOR EACH ROW EXECUTE FUNCTION tt_trig();
CREATE TRIGGER tt_a AFTER UPDATE OR DELETE ON tt FOR EACH ROW EXECUTE FUNCTION tt_trig();
UPDATE tt SET b = s.v FROM (SELECT 1 AS i, 'one' AS v UNION ALL SELECT 2, 'two') s WHERE s.i = tt.a RETURNING *;
UPDATE tt SET b = s.v FROM (SELECT a AS i, b || b AS v FROM tt) s WHERE s.i = tt.a AND EXISTS (SELECT 1 FROM k WHERE k.a = tt.a) RETURNING *;
DELETE FROM tt WHERE a IN (SELECT a FROM k) RETURNING *;
EXPLAIN (costs off) UPDATE par SET b = b || '!' WHERE EXISTS (SELECT 1 FROM k WHERE k.a = par.a);
EXPLAIN (costs off) DELETE FROM pt USING (SELECT a FROM k WHERE w <> 'k1') s WHERE pt.a = s.a + 4;
EXPLAIN (costs off) UPDATE pt SET a = a + 4 WHERE a IN (SELECT a FROM k);
DROP OWNED BY p1273u; DROP ROLE p1273u;
