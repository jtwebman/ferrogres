-- RETURNING: upstream src/test/regress/sql/returning.sql without what needs
-- features outside RETURNING (UPDATE ... FROM with RETURNING of the other
-- tables' columns, data-modifying WITH, DROP COLUMN cascading to rules, the
-- regression tables), without the EXPLAINs of UPDATE and DELETE (plan shapes
-- differ), then ferrogres additions.
--
-- Test INSERT/UPDATE/DELETE RETURNING
--

-- Simple cases

CREATE TEMP TABLE foo (f1 serial, f2 text, f3 int default 42);

INSERT INTO foo (f2,f3)
  VALUES ('test', DEFAULT), ('More', 11), (upper('more'), 7+9)
  RETURNING *, f1+f3 AS sum;

SELECT * FROM foo;

UPDATE foo SET f2 = lower(f2), f3 = DEFAULT RETURNING foo.*, f1+f3 AS sum13;

SELECT * FROM foo;

DELETE FROM foo WHERE f1 > 2 RETURNING f3, f2, f1, least(f1,f3);

SELECT * FROM foo;

-- Subplans and initplans in the RETURNING list

INSERT INTO foo SELECT f1+10, f2, f3+99 FROM foo
  RETURNING *, f1+112 IN (SELECT q1 FROM int8_tbl) AS subplan,
    EXISTS(SELECT * FROM int4_tbl) AS initplan;

UPDATE foo SET f3 = f3 * 2
  WHERE f1 > 10
  RETURNING *, f1+112 IN (SELECT q1 FROM int8_tbl) AS subplan,
    EXISTS(SELECT * FROM int4_tbl) AS initplan;

DELETE FROM foo
  WHERE f1 > 10
  RETURNING *, f1+112 IN (SELECT q1 FROM int8_tbl) AS subplan,
    EXISTS(SELECT * FROM int4_tbl) AS initplan;

-- Joins

UPDATE foo SET f3 = f3*2
  FROM int4_tbl i
  WHERE foo.f1 + 123455 = i.f1
  RETURNING foo.*, i.f1 as "i.f1";

SELECT * FROM foo;

DELETE FROM foo
  USING int4_tbl i
  WHERE foo.f1 + 123455 = i.f1
  RETURNING foo.*, i.f1 as "i.f1";

SELECT * FROM foo;

-- Check inheritance cases

CREATE TEMP TABLE foochild (fc int) INHERITS (foo);

INSERT INTO foochild VALUES(123,'child',999,-123);

ALTER TABLE foo ADD COLUMN f4 int8 DEFAULT 99;

SELECT * FROM foo;
SELECT * FROM foochild;

UPDATE foo SET f4 = f4 + f3 WHERE f4 = 99 RETURNING *;

SELECT * FROM foo;
SELECT * FROM foochild;

UPDATE foo SET f3 = f3*2
  FROM int8_tbl i
  WHERE foo.f1 = i.q2
  RETURNING *;

SELECT * FROM foo;
SELECT * FROM foochild;

DELETE FROM foo
  USING int8_tbl i
  WHERE foo.f1 = i.q2
  RETURNING *;

SELECT * FROM foo;
SELECT * FROM foochild;

DROP TABLE foochild;

-- Rules and views

CREATE TEMP VIEW voo AS SELECT f1, f2 FROM foo;

CREATE RULE voo_i AS ON INSERT TO voo DO INSTEAD
  INSERT INTO foo VALUES(new.*, 57);

INSERT INTO voo VALUES(11,'zit');
-- fails:
INSERT INTO voo VALUES(12,'zoo') RETURNING *, f1*2;

-- fails, incompatible list:
CREATE OR REPLACE RULE voo_i AS ON INSERT TO voo DO INSTEAD
  INSERT INTO foo VALUES(new.*, 57) RETURNING *;

CREATE OR REPLACE RULE voo_i AS ON INSERT TO voo DO INSTEAD
  INSERT INTO foo VALUES(new.*, 57) RETURNING f1, f2;

-- should still work
INSERT INTO voo VALUES(13,'zit2');
-- works now
INSERT INTO voo VALUES(14,'zoo2') RETURNING *;

SELECT * FROM foo;
SELECT * FROM voo;

CREATE OR REPLACE RULE voo_u AS ON UPDATE TO voo DO INSTEAD
  UPDATE foo SET f1 = new.f1, f2 = new.f2 WHERE f1 = old.f1
  RETURNING f1, f2;

update voo set f1 = f1 + 1 where f2 = 'zoo2';
update voo set f1 = f1 + 1 where f2 = 'zoo2' RETURNING *, f1*2;

SELECT * FROM foo;
SELECT * FROM voo;

CREATE OR REPLACE RULE voo_d AS ON DELETE TO voo DO INSTEAD
  DELETE FROM foo WHERE f1 = old.f1
  RETURNING f1, f2;

DELETE FROM foo WHERE f1 = 13;
DELETE FROM foo WHERE f2 = 'zit' RETURNING *;

SELECT * FROM foo;
SELECT * FROM voo;

-- Check aliased target relation
INSERT INTO foo AS bar DEFAULT VALUES RETURNING *; -- ok
INSERT INTO foo AS bar DEFAULT VALUES RETURNING foo.*; -- fails, wrong name
INSERT INTO foo AS bar DEFAULT VALUES RETURNING bar.*; -- ok
INSERT INTO foo AS bar DEFAULT VALUES RETURNING bar.f3; -- ok

--
-- Test RETURNING OLD/NEW.
--
-- Start with new data, to ensure predictable TIDs.
--
TRUNCATE foo;
INSERT INTO foo VALUES (1, 'xxx', 10, 20), (2, 'more', 42, 141), (3, 'zoo2', 57, 99);

-- Error cases
INSERT INTO foo DEFAULT VALUES RETURNING WITH (nonsuch AS something) *;
INSERT INTO foo DEFAULT VALUES RETURNING WITH (new AS foo) *;
INSERT INTO foo DEFAULT VALUES RETURNING WITH (old AS o, new AS n, old AS o) *;
INSERT INTO foo DEFAULT VALUES RETURNING WITH (old AS o, new AS n, new AS n) *;
INSERT INTO foo DEFAULT VALUES RETURNING WITH (old AS x, new AS x) *;

-- INSERT has NEW, but not OLD
EXPLAIN (verbose, costs off)
INSERT INTO foo VALUES (4, 'explain', 1, 2)
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;
INSERT INTO foo VALUES (4)
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

-- INSERT ... ON CONFLICT ... UPDATE has OLD and NEW
CREATE UNIQUE INDEX foo_f1_idx ON foo (f1);
EXPLAIN (verbose, costs off)
INSERT INTO foo VALUES (4, 'conflict'), (5, 'ok')
  ON CONFLICT (f1) DO UPDATE SET f2 = excluded.f2||'ed', f3 = -1
  RETURNING WITH (OLD AS o, NEW AS n)
            o.tableoid::regclass, o.ctid, o.*,
            n.tableoid::regclass, n.ctid, n.*, *;
INSERT INTO foo VALUES (4, 'conflict'), (5, 'ok')
  ON CONFLICT (f1) DO UPDATE SET f2 = excluded.f2||'ed', f3 = -1
  RETURNING WITH (OLD AS o, NEW AS n)
            o.tableoid::regclass, o.ctid, o.*,
            n.tableoid::regclass, n.ctid, n.*, *;

-- UPDATE has OLD and NEW
UPDATE foo SET f4 = 100 WHERE f1 = 5
  RETURNING old.tableoid::regclass, old.ctid, old.*, old,
            new.tableoid::regclass, new.ctid, new.*, new,
            old.f4::text||'->'||new.f4::text AS change;

-- DELETE has OLD, but not NEW
DELETE FROM foo WHERE f1 = 5
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

-- Parenthesized OLD and NEW
INSERT INTO foo VALUES (6, 'paren-test', 60, 600)
  RETURNING old, (old).f4, (old).*,
            new, (new).f4, (new).*;
UPDATE foo SET f4 = 700 WHERE f1 = 6
  RETURNING old, (old).f4, (old).*,
            new, (new).f4, (new).*;
DELETE FROM foo WHERE f1 = 6
  RETURNING old, (old).f4, (old).*,
            new, (new).f4, (new).*;

-- RETURNING OLD and NEW from subquery
EXPLAIN (verbose, costs off)
INSERT INTO foo VALUES (5, 'subquery test')
  RETURNING (SELECT max(old.f4 + x) FROM generate_series(1, 10) x) old_max,
            (SELECT max(new.f4 + x) FROM generate_series(1, 10) x) new_max;
INSERT INTO foo VALUES (5, 'subquery test')
  RETURNING (SELECT max(old.f4 + x) FROM generate_series(1, 10) x) old_max,
            (SELECT max(new.f4 + x) FROM generate_series(1, 10) x) new_max;

UPDATE foo SET f4 = 100 WHERE f1 = 5
  RETURNING (SELECT old.f4 = new.f4),
            (SELECT max(old.f4 + x) FROM generate_series(1, 10) x) old_max,
            (SELECT max(new.f4 + x) FROM generate_series(1, 10) x) new_max;

DELETE FROM foo WHERE f1 = 5
  RETURNING (SELECT max(old.f4 + x) FROM generate_series(1, 10) x) old_max,
            (SELECT max(new.f4 + x) FROM generate_series(1, 10) x) new_max;

-- DELETE turned into UPDATE by a rule has OLD and NEW
CREATE RULE foo_del_rule AS ON DELETE TO foo DO INSTEAD
  UPDATE foo SET f2 = f2||' (deleted)', f3 = -1, f4 = -1 WHERE f1 = OLD.f1
  RETURNING *;
DELETE FROM foo WHERE f1 = 4 RETURNING old.*,new.*, *;
DROP RULE foo_del_rule ON foo;

-- UPDATE on view with rule
CREATE TEMP VIEW foo_v AS SELECT f1, f2, f3 + 1 AS f3x, f4 FROM foo;
CREATE RULE foo_v_u AS ON UPDATE TO foo_v DO INSTEAD
  UPDATE foo SET f1 = new.f1, f4 = new.f4
    WHERE f1 = old.f1
    RETURNING foo.f1, foo.f2, foo.f3 + 1, foo.f4;
UPDATE foo_v SET f4 = f4 + 1 WHERE f1 = 1
  RETURNING old.*, new.*, *, new.f3x - old.f3x AS delta_f3, old, new;
DROP RULE foo_v_u ON foo_v;

-- UPDATE on auto-updatable view: expressions are NULL for an absent row
UPDATE foo_v SET f4 = 7 WHERE f1 = 1
  RETURNING old.*, new.*, *, new.f3x - old.f3x AS delta_f3, old, new;
INSERT INTO foo_v (f1, f2, f4) VALUES (20, 'view', 1)
  RETURNING old.*, new.*, old, new;
DELETE FROM foo_v WHERE f1 = 20 RETURNING old.*, new.*, old, new;
DELETE FROM foo_v WHERE f1 = 20 RETURNING old.f3x IS NULL, new.f3x IS NULL;
INSERT INTO foo_v (f1, f2, f4) VALUES (20, 'view', 1)
  ON CONFLICT (f1) DO UPDATE SET f2 = 'changed'
  RETURNING old.*, new.*, old, new;
DELETE FROM foo WHERE f1 = 20;

-- UPDATE on view with INSTEAD OF trigger
CREATE FUNCTION foo_v_upd_trig_fn() RETURNS trigger
LANGUAGE plpgsql AS
$$
BEGIN
  RAISE NOTICE 'UPDATE: % -> %', old, new;
  UPDATE foo SET f1 = new.f1, f4 = new.f4 * 10 WHERE f1 = old.f1;
  new.f4 = new.f4 * 10;
  RETURN NEW;
END;
$$;
CREATE TRIGGER foo_v_upd_trig INSTEAD OF UPDATE ON foo_v
  FOR EACH ROW EXECUTE FUNCTION foo_v_upd_trig_fn();
UPDATE foo_v SET f4 = 7 WHERE f1 = 1
  RETURNING old.*, new.*, *, new.f4 - old.f4 AS delta_f4;
DROP VIEW foo_v;
DROP FUNCTION foo_v_upd_trig_fn();

-- Test wholerow & dropped column handling
DROP VIEW voo;
ALTER TABLE foo DROP COLUMN f3;
UPDATE foo SET f4 = f4 + 1 RETURNING old.f3;  -- should fail
UPDATE foo SET f4 = f4 + 1 RETURNING old, new;

-- INSERT/DELETE on zero column table
CREATE TABLE zerocol();
INSERT INTO zerocol SELECT RETURNING old.*, new.*, *;
INSERT INTO zerocol SELECT
  RETURNING old.tableoid::regclass, old.ctid,
            new.tableoid::regclass, new.ctid, ctid, *;
DELETE FROM zerocol
  RETURNING old.tableoid::regclass, old.ctid,
            new.tableoid::regclass, new.ctid, ctid, *;
DROP TABLE zerocol;

-- Test schema-qualified table name in RETURNING list
CREATE TABLE public.tt(a int, b int);
INSERT INTO public.tt VALUES (1, 10);
UPDATE public.tt SET b = b * 2 RETURNING a, b, old.b, new.b, tt.b, public.tt.b;
DROP TABLE public.tt;

-- Test cross-partition updates and attribute mapping
CREATE TABLE foo_parted (a int, b float8, c text) PARTITION BY LIST (a);
CREATE TABLE foo_part_s1 PARTITION OF foo_parted FOR VALUES IN (1);
CREATE TABLE foo_part_s2 PARTITION OF foo_parted FOR VALUES IN (2);
CREATE TABLE foo_part_d1 (c text, a int, b float8);
ALTER TABLE foo_parted ATTACH PARTITION foo_part_d1 FOR VALUES IN (3);
CREATE TABLE foo_part_d2 (b float8, c text, a int);
ALTER TABLE foo_parted ATTACH PARTITION foo_part_d2 FOR VALUES IN (4);

INSERT INTO foo_parted
  VALUES (1, 17.1, 'P1'), (2, 17.2, 'P2'), (3, 17.3, 'P3'), (4, 17.4, 'P4')
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

UPDATE foo_parted SET a = 2, b = b + 1, c = c || '->P2' WHERE a = 1
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

UPDATE foo_parted SET a = 1, b = b + 1, c = c || '->P1' WHERE a = 3
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

UPDATE foo_parted SET a = 3, b = b + 1, c = c || '->P3' WHERE a = 1
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

UPDATE foo_parted SET a = 4, b = b + 1, c = c || '->P4' WHERE a = 3
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

-- cross-partition update that uses ReturningExpr nodes, without returning
-- old/new table values
CREATE VIEW foo_parted_v AS SELECT *, 'xxx' AS dummy FROM foo_parted;
UPDATE foo_parted_v SET a = 1, c = c || '->P1' WHERE a = 2 AND c = 'P2'
  RETURNING 'P2:'||old.dummy, 'P1:'||new.dummy;

DELETE FROM foo_parted
  RETURNING old.tableoid::regclass, old.ctid, old.*,
            new.tableoid::regclass, new.ctid, new.*, *;

DROP TABLE foo_parted CASCADE;

-- Test deparsing
CREATE TEMP VIEW foo_dv AS SELECT true AS a, false AS b, true AS c;
CREATE RULE foo_dv_i AS ON INSERT TO foo_dv DO INSTEAD
  UPDATE foo SET f1 = f1 + 1 WHERE f1 = (SELECT max(f1) FROM foo)
    RETURNING WITH (OLD AS o, NEW AS n)
              o.f1 = n.f1,
              (SELECT o.f2 = n.f2),
              (SELECT count(*) FROM foo WHERE foo.f4 = n.f4) > 0;
SELECT pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename = 'foo_dv_i';
INSERT INTO foo_dv VALUES (true, false, true) RETURNING *;
DROP VIEW foo_dv;

-- Test that the planner does not fold OLD/NEW IS NULL tests to constants
-- based on NOT NULL constraints, since OLD is NULL for INSERT and NEW is
-- NULL for DELETE.
CREATE TEMP TABLE ret_nn (a int NOT NULL);

-- INSERT has no OLD row, should return true
INSERT INTO ret_nn VALUES (1) RETURNING old.a IS NULL;

-- DELETE has no NEW row, should return true
DELETE FROM ret_nn WHERE a = 1 RETURNING new.a IS NULL;

-- MERGE: DELETE should have new.a IS NULL, INSERT should have old.a IS NULL
INSERT INTO ret_nn VALUES (2);
MERGE INTO ret_nn USING (VALUES (2), (3)) AS src(a) ON ret_nn.a = src.a
  WHEN MATCHED THEN DELETE
  WHEN NOT MATCHED THEN INSERT VALUES (src.a)
  RETURNING merge_action(), old.a IS NULL, new.a IS NULL;

DROP TABLE ret_nn;

--
-- ferrogres additions
--

-- "old" and "new" as ordinary table names or aliases mask the OLD/NEW names
CREATE TABLE old (a int, b text);
INSERT INTO old VALUES (1, 'x') RETURNING old.*, new.*;
UPDATE old SET b = 'y' RETURNING old.a, old.b, new.b, b;
UPDATE old SET b = 'z' RETURNING WITH (OLD AS o, NEW AS n) old.b, o.b, n.b;
UPDATE old AS new SET b = 'w' RETURNING new.b, old.b, old;
DELETE FROM old RETURNING old.*, new.*, old.a;
DROP TABLE old;
CREATE TABLE tt2 (a int, b int);
INSERT INTO tt2 VALUES (1, 10);
UPDATE tt2 AS t SET b = b + 1 RETURNING t.b, old.b, new.b, tt2.b;
UPDATE tt2 AS t SET b = b + 1 RETURNING WITH (OLD AS t) *;
UPDATE tt2 SET b = b + 1 RETURNING WITH (OLD AS tt2) *;
UPDATE tt2 SET b = b + 1 RETURNING WITH (OLD AS n, NEW AS n) *;
UPDATE tt2 SET b = b + 1 RETURNING WITH (OLD AS o) o.b, old.b, new.b;
UPDATE tt2 SET b = b + 1 RETURNING WITH (NEW AS o) o.b, old.b, new.b;
UPDATE tt2 SET b = b + 1 RETURNING old.nosuch;
UPDATE tt2 SET b = b + 1 RETURNING old.ctid, new.ctid, ctid;

-- which side is NULL: INSERT ... ON CONFLICT DO NOTHING / DO SELECT / DO UPDATE
CREATE TABLE oc (a int PRIMARY KEY, b text);
INSERT INTO oc VALUES (1, 'one') RETURNING old.*, new.*, old IS NULL, new IS NULL;
INSERT INTO oc VALUES (1, 'uno') ON CONFLICT DO NOTHING RETURNING old.*, new.*;
INSERT INTO oc VALUES (1, 'uno'), (2, 'two') ON CONFLICT DO NOTHING RETURNING old.*, new.*;
INSERT INTO oc VALUES (1, 'uno'), (3, 'three') ON CONFLICT (a) DO SELECT RETURNING old.*, new.*;
INSERT INTO oc VALUES (1, 'uno'), (4, 'four')
  ON CONFLICT (a) DO UPDATE SET b = oc.b || '+' || excluded.b
  RETURNING old.*, new.*, old.b IS NULL AS old_null, new.b = 'uno+uno' AS same;
INSERT INTO oc VALUES (1, 'x') ON CONFLICT (a) DO UPDATE SET b = 'y' WHERE false
  RETURNING old.*, new.*;
SELECT * FROM oc ORDER BY a;

-- MERGE: OLD and NEW per action
MERGE INTO oc USING (VALUES (1, 'u'), (2, 'd'), (5, 'i')) AS s(a, b) ON oc.a = s.a
  WHEN MATCHED AND s.b = 'u' THEN UPDATE SET b = s.b
  WHEN MATCHED THEN DELETE
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b)
  RETURNING merge_action(), old.*, new.*, oc.*, s.b, old IS NULL AS old_null, new IS NULL AS new_null;
MERGE INTO oc USING (VALUES (1), (9)) AS s(a) ON oc.a = s.a
  WHEN MATCHED THEN UPDATE SET b = oc.b || '!'
  RETURNING merge_action(), old.b, new.b;
MERGE INTO oc USING (VALUES (3)) AS s(a) ON oc.a = s.a
  WHEN NOT MATCHED BY SOURCE AND oc.a = 4 THEN UPDATE SET b = 'orphan'
  WHEN NOT MATCHED BY SOURCE AND oc.a = 5 THEN DELETE
  RETURNING merge_action(), old.*, new.*;
DROP TABLE oc;

-- BEFORE and AFTER triggers: NEW is the row as written
CREATE TABLE trg (a int, b text);
CREATE FUNCTION trg_before() RETURNS trigger LANGUAGE plpgsql AS
$$ BEGIN NEW.b := coalesce(NEW.b, '-') || ' (before)'; NEW.a := NEW.a + 100; RETURN NEW; END $$;
CREATE TRIGGER trg_b BEFORE INSERT OR UPDATE ON trg
  FOR EACH ROW EXECUTE FUNCTION trg_before();
CREATE FUNCTION trg_after() RETURNS trigger LANGUAGE plpgsql AS
$$ BEGIN UPDATE trg SET b = b || ' (touched)' WHERE false; RETURN NULL; END $$;
CREATE TRIGGER trg_a AFTER INSERT OR UPDATE OR DELETE ON trg
  FOR EACH ROW EXECUTE FUNCTION trg_after();
INSERT INTO trg VALUES (1, 'one') RETURNING old.*, new.*, trg.*;
UPDATE trg SET b = 'uno' RETURNING old.*, new.*, trg.*;
DELETE FROM trg RETURNING old.*, new.*, trg.*;
-- a BEFORE trigger that skips the row
CREATE FUNCTION trg_skip() RETURNS trigger LANGUAGE plpgsql AS
$$ BEGIN RETURN NULL; END $$;
DROP TRIGGER trg_b ON trg;
CREATE TRIGGER trg_s BEFORE INSERT OR UPDATE OR DELETE ON trg
  FOR EACH ROW EXECUTE FUNCTION trg_skip();
INSERT INTO trg VALUES (1, 'one') RETURNING old.*, new.*;
DROP TABLE trg;
DROP FUNCTION trg_before(), trg_after(), trg_skip();

-- generated columns
CREATE TABLE gen (a int, s int GENERATED ALWAYS AS (a * 2) STORED,
                  v int GENERATED ALWAYS AS (a * 3) VIRTUAL);
INSERT INTO gen (a) VALUES (1) RETURNING old.*, new.*, old.s, new.v, *;
UPDATE gen SET a = 5 RETURNING old.*, new.*, old.s + old.v AS old_sum, new.s + new.v AS new_sum;
DELETE FROM gen RETURNING old.*, new.*, old.v, new.v, new.s IS NULL;
INSERT INTO gen (a) VALUES (2), (3);
UPDATE gen SET a = a + 1 RETURNING old, new, old.v * new.v;
DROP TABLE gen;

-- inheritance and partitions
CREATE TABLE par (a int, b text);
CREATE TABLE par_c1 (c int) INHERITS (par);
CREATE TABLE par_c2 (b text, a int, d int) INHERITS (par);
INSERT INTO par VALUES (1, 'p');
INSERT INTO par_c1 VALUES (2, 'c1', 20);
INSERT INTO par_c2 VALUES (3, 'c2', 30);
UPDATE par SET b = b || '!' RETURNING old.tableoid::regclass, old.*, new.tableoid::regclass, new.*, tableoid::regclass;
DELETE FROM par WHERE a > 1 RETURNING old.tableoid::regclass, old.*, new.*;
DROP TABLE par CASCADE;

CREATE TABLE pt (a int, b text) PARTITION BY RANGE (a);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (10);
CREATE TABLE pt2 (b text, a int);
ALTER TABLE pt ATTACH PARTITION pt2 FOR VALUES FROM (10) TO (20);
INSERT INTO pt VALUES (1, 'one'), (11, 'eleven')
  RETURNING old.tableoid::regclass, old.*, new.tableoid::regclass, new.*;
UPDATE pt SET a = a + 10, b = b || '>' WHERE a = 1
  RETURNING old.tableoid::regclass, old.*, new.tableoid::regclass, new.*, tableoid::regclass;
UPDATE pt SET b = b || '.' RETURNING old.tableoid::regclass, old.*, new.tableoid::regclass, new.*;
DELETE FROM pt WHERE a = 11 RETURNING old.tableoid::regclass, old.*, new.*;
DROP TABLE pt;

-- PL/pgSQL
DO $$
DECLARE
  o text; n text; x int;
BEGIN
  CREATE TEMP TABLE pl (a int, b text);
  INSERT INTO pl VALUES (1, 'one') RETURNING new.b INTO n;
  UPDATE pl SET b = 'uno' RETURNING old.b, new.b INTO o, n;
  RAISE NOTICE 'o=% n=%', o, n;
  DELETE FROM pl RETURNING old.a INTO x;
  RAISE NOTICE 'x=%', x;
END $$;

-- prepared statements and views over OLD/NEW expressions
CREATE TABLE prep (a int, b text);
INSERT INTO prep VALUES (1, 'one');
PREPARE pu(text) AS UPDATE prep SET b = $1 RETURNING old.b AS before, new.b AS after, old, new;
EXECUTE pu('uno');
EXECUTE pu('eins');
DEALLOCATE pu;
CREATE VIEW prep_v AS SELECT a, b, upper(b) AS ub, a + 1 AS a1 FROM prep;
UPDATE prep_v SET b = 'v' WHERE a = 1 RETURNING old.ub, new.ub, old.a1, new.a1, old, new;
INSERT INTO prep_v (a, b) VALUES (2, 'two') RETURNING old.ub, new.ub, old, new, old.*;
DELETE FROM prep_v WHERE a = 2 RETURNING old.ub, new.ub, old.a1, new.a1, new;
CREATE VIEW prep_v2 AS SELECT * FROM prep_v WHERE a > 0;
UPDATE prep_v2 SET b = 'w' RETURNING old.ub, new.ub, old.*, new.*;
DROP VIEW prep_v2;
DROP VIEW prep_v;
DROP TABLE prep;

-- rules and views stacked: OLD and NEW through each level
CREATE TABLE rb (a int PRIMARY KEY, b text);
CREATE VIEW rb1 AS SELECT b AS bb, a AS aa FROM rb;
CREATE VIEW rb2 AS SELECT aa AS aaa, bb AS bbb, upper(bb) AS ub FROM rb1;
CREATE RULE rb1_ins AS ON INSERT TO rb1
  DO INSTEAD INSERT INTO rb VALUES (NEW.aa, NEW.bb) RETURNING b, a;
CREATE RULE rb1_upd AS ON UPDATE TO rb1
  DO INSTEAD UPDATE rb SET b = NEW.bb WHERE a = OLD.aa RETURNING b, a;
CREATE RULE rb1_del AS ON DELETE TO rb1
  DO INSTEAD DELETE FROM rb WHERE a = OLD.aa RETURNING b, a;
INSERT INTO rb2 (aaa, bbb) VALUES (3, 'Row 3') RETURNING old.*, new.*, old, new;
UPDATE rb2 SET bbb = 'R3' WHERE aaa = 3 RETURNING old.*, new.*;
UPDATE rb2 SET bbb = 'Row three' WHERE aaa = 3 RETURNING old.*, new.*, old.ub, new.bbb;
DELETE FROM rb2 WHERE aaa = 3 RETURNING old.*, new.*, old.ub IS NULL, new IS NULL;
SELECT * FROM rb2;
DROP RULE rb1_upd ON rb1;
CREATE RULE rb1_upd AS ON UPDATE TO rb1
  DO INSTEAD UPDATE rb SET b = NEW.bb WHERE a = OLD.aa RETURNING b || '!', a;
INSERT INTO rb VALUES (4, 'four');
UPDATE rb1 SET bb = 'IV' WHERE aa = 4 RETURNING old.*, new.*, old.bb || new.bb;
DROP VIEW rb2;
DROP VIEW rb1;
DROP TABLE rb;

-- rule actions' own NEW in RETURNING (ON UPDATE/DELETE rules returning NEW or
-- OLD columns they don't write need RETURNING of other tables' columns)
CREATE TABLE rr (a int PRIMARY KEY, b text);
CREATE VIEW rrv AS SELECT a, b FROM rr;
CREATE RULE rrv_i AS ON INSERT TO rrv DO INSTEAD
  INSERT INTO rr VALUES (NEW.a, NEW.b) RETURNING NEW.*;
INSERT INTO rrv VALUES (1, 'x') RETURNING *;
INSERT INTO rrv VALUES (2, 'y') RETURNING old.*, new.*;
UPDATE rrv SET b = 'z' WHERE a = 1 RETURNING old.*, new.*;
SELECT pg_get_ruledef(oid) FROM pg_rewrite WHERE rulename LIKE 'rrv_%' ORDER BY rulename;
DROP VIEW rrv;
DROP TABLE rr;
