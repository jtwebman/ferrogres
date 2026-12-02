-- P1-116: MERGE on views (auto-updatable, INSTEAD OF triggers, rules)
CREATE TABLE base_tbl (a int PRIMARY KEY, b text DEFAULT 'Unspecified', c float DEFAULT 1.5);
INSERT INTO base_tbl SELECT i, 'Row ' || i, i FROM generate_series(-2, 4) g(i);

-- plain auto-updatable view, all actions
CREATE VIEW v1 AS SELECT a, b, 'Const' AS k FROM base_tbl WHERE a > 0;
MERGE INTO v1 t USING (VALUES (0, 'z0'), (1, 'z1'), (2, 'z2'), (7, 'z7')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED AND t.a = 1 THEN DELETE
  WHEN MATCHED THEN UPDATE SET b = s.b
  WHEN NOT MATCHED THEN INSERT (a, b) VALUES (s.a, s.b)
  RETURNING merge_action(), s.*, old, new, t.*;
SELECT * FROM base_tbl ORDER BY a;
-- NOT MATCHED BY SOURCE only sees view rows
MERGE INTO v1 t USING (VALUES (2, 'q')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED BY SOURCE THEN UPDATE SET b = 'orphan'
  RETURNING merge_action(), old.*, new.*;
SELECT * FROM base_tbl ORDER BY a;
-- defaults of the base table
MERGE INTO v1 t USING (VALUES (20)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT (a) VALUES (s.a);
MERGE INTO v1 t USING (VALUES (21)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, DEFAULT);
MERGE INTO v1 t USING (VALUES (22)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT DEFAULT VALUES;
SELECT * FROM base_tbl WHERE a > 19 ORDER BY a;
-- non-updatable column
MERGE INTO v1 t USING (VALUES (2)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET k = 'x';
MERGE INTO v1 t USING (VALUES (30)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT (a, k) VALUES (s.a, 'x');
-- DELETE does not need updatable columns
CREATE VIEW v_ro AS SELECT 1 AS one, a FROM base_tbl;
MERGE INTO v_ro t USING (VALUES (-2)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN DELETE;
SELECT count(*) FROM base_tbl;
-- duplicate assignment through two view columns of one base column
CREATE VIEW v_dup AS SELECT a, b, b AS b2 FROM base_tbl;
MERGE INTO v_dup t USING (VALUES (2)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = 'x', b2 = 'y';
MERGE INTO v_dup t USING (VALUES (2)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b2 = 'y';
SELECT a, b FROM base_tbl WHERE a = 2;

-- not updatable views
CREATE VIEW v_join AS SELECT x.a, y.b FROM base_tbl x JOIN base_tbl y ON x.a = y.a;
MERGE INTO v_join t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN DELETE;
MERGE INTO v_join t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN UPDATE SET b = 'x';
MERGE INTO v_join t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN NOT MATCHED THEN INSERT VALUES (1, 'x');
MERGE INTO v_join t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN DO NOTHING;
MERGE INTO v_join t USING (VALUES (1)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT VALUES (1, 'x');
CREATE VIEW v_agg AS SELECT b, count(*) AS n FROM base_tbl GROUP BY b;
MERGE INTO v_agg t USING (VALUES ('x')) AS s(b) ON t.b = s.b WHEN MATCHED THEN DELETE;
CREATE VIEW v_noupd AS SELECT a + 1 AS a1 FROM base_tbl;
MERGE INTO v_noupd t USING (VALUES (1)) AS s(a) ON t.a1 = s.a WHEN MATCHED THEN UPDATE SET a1 = 3;
MERGE INTO v_noupd t USING (VALUES (1)) AS s(a) ON t.a1 = s.a WHEN NOT MATCHED THEN INSERT VALUES (3);
MERGE INTO v_noupd t USING (VALUES (1)) AS s(a) ON t.a1 = s.a WHEN MATCHED THEN DELETE;

-- WITH CHECK OPTION
CREATE VIEW v_lo AS SELECT a, b FROM base_tbl WHERE a < 50;
CREATE VIEW v_loc AS SELECT * FROM v_lo WHERE a > 0 WITH LOCAL CHECK OPTION;
CREATE VIEW v_cas AS SELECT * FROM v_lo WHERE a > 0 WITH CASCADED CHECK OPTION;
MERGE INTO v_loc t USING (VALUES (60, 'x'), (5, 'y')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
MERGE INTO v_loc t USING (VALUES (-3, 'x')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
MERGE INTO v_cas t USING (VALUES (61, 'x')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
MERGE INTO v_cas t USING (VALUES (6, 'y')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b) RETURNING *;
MERGE INTO v_loc t USING (VALUES (5)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET a = -5;
MERGE INTO v_loc t USING (VALUES (5)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET a = 70;
MERGE INTO v_cas t USING (VALUES (6)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET a = 71;
MERGE INTO v_cas t USING (VALUES (6)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET a = 7 RETURNING old.a, new.a;
MERGE INTO v_cas t USING (VALUES (7)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN DELETE RETURNING old.*, new.*;
-- rows the view hides are not matched
MERGE INTO v_cas t USING (VALUES (-1)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING;
SELECT * FROM base_tbl ORDER BY a;

-- security barrier views and leakproofness
CREATE FUNCTION snoop(anyelement) RETURNS boolean AS $$ BEGIN RAISE NOTICE 'snoop: %', $1; RETURN true; END $$ LANGUAGE plpgsql COST 0.0000001;
CREATE VIEW v_sb WITH (security_barrier) AS SELECT a, b FROM base_tbl WHERE a > 2;
MERGE INTO v_sb t USING (VALUES (3, 'sb'), (-2, 'sb')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED AND snoop(t.b) THEN UPDATE SET b = s.b
  WHEN NOT MATCHED AND snoop(s.b) THEN DO NOTHING;
MERGE INTO v_sb t USING (VALUES (3, 'sb'), (-9, 'sb')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED AND snoop(t.a) THEN DELETE RETURNING old.a;
EXPLAIN (costs off) MERGE INTO v_sb t USING base_tbl s ON t.a = s.a
  WHEN MATCHED AND snoop(t.b) THEN UPDATE SET b = s.b;
-- nested
CREATE VIEW v_sb2 AS SELECT a, b FROM v_sb WHERE a < 100;
MERGE INTO v_sb2 t USING (VALUES (4), (-4)) AS s(a) ON t.a = s.a
  WHEN MATCHED AND snoop(t.b) THEN DO NOTHING;
SELECT * FROM base_tbl ORDER BY a;

-- EXPLAIN names the base relation
EXPLAIN (costs off) MERGE INTO v1 t USING base_tbl s ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = s.b WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
EXPLAIN (costs off) MERGE INTO v_cas t USING base_tbl s ON t.a = s.a
  WHEN MATCHED THEN DELETE;

-- row-level security on the base table
CREATE TABLE rls_tbl (a int, b text, owner text);
INSERT INTO rls_tbl VALUES (1, 'one', 'regress_mvu'), (2, 'two', 'other'), (3, 'three', 'regress_mvu');
CREATE VIEW rls_v AS SELECT a, b FROM rls_tbl;
CREATE VIEW rls_vsb WITH (security_barrier) AS SELECT a, b FROM rls_tbl WHERE a < 10;
CREATE ROLE regress_mvu;
GRANT ALL ON rls_tbl, rls_v, rls_vsb TO regress_mvu;
CREATE POLICY p1 ON rls_tbl USING (owner = current_user) WITH CHECK (owner = current_user);
ALTER TABLE rls_tbl ENABLE ROW LEVEL SECURITY;
ALTER TABLE rls_tbl FORCE ROW LEVEL SECURITY;
-- views run as their owner (who owns the table, FORCE applies to the owner)
MERGE INTO rls_v t USING (VALUES (1), (2), (4)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = 'seen' WHEN NOT MATCHED THEN INSERT (a, b) VALUES (s.a, 'new');
SELECT * FROM rls_tbl ORDER BY a;
SET ROLE regress_mvu;
SELECT * FROM rls_v ORDER BY a;
MERGE INTO rls_v t USING (VALUES (1), (2), (3)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = 'mine' RETURNING merge_action(), t.*;
RESET ROLE;
-- security_invoker view
CREATE VIEW rls_inv WITH (security_invoker) AS SELECT a, b FROM rls_tbl;
GRANT ALL ON rls_inv TO regress_mvu;
SET ROLE regress_mvu;
MERGE INTO rls_inv t USING (VALUES (1), (2), (3)) AS s(a) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = 'inv' RETURNING merge_action(), t.*;
MERGE INTO rls_inv t USING (VALUES (9)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT (a, b) VALUES (s.a, 'z');
RESET ROLE;
SELECT * FROM rls_tbl ORDER BY a;

-- views with rules
CREATE VIEW v_rule AS SELECT a, b FROM base_tbl;
CREATE RULE v_rule_ins AS ON INSERT TO v_rule DO INSTEAD INSERT INTO base_tbl VALUES (NEW.a, NEW.b);
MERGE INTO v_rule t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN DELETE;
CREATE TABLE log_tbl (n serial, what text);
CREATE TABLE rule_tbl (a int);
CREATE RULE rule_tbl_del AS ON DELETE TO rule_tbl DO ALSO INSERT INTO log_tbl (what) VALUES ('deleted');
MERGE INTO rule_tbl t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN DELETE;

-- INSTEAD OF triggers on a view
CREATE VIEW v_tr AS SELECT a, b FROM base_tbl WHERE a > 0 OFFSET 0;
CREATE FUNCTION v_tr_fn() RETURNS trigger AS $$
BEGIN
  IF TG_LEVEL = 'STATEMENT' THEN
    RAISE NOTICE '% % % statement', TG_WHEN, TG_OP, TG_TABLE_NAME;
    RETURN NULL;
  END IF;
  IF TG_OP = 'INSERT' THEN
    INSERT INTO log_tbl (what) VALUES (format('insert %s', NEW));
    INSERT INTO base_tbl (a, b) VALUES (NEW.a, NEW.b);
    NEW.b := NEW.b || '!';
    RETURN NEW;
  ELSIF TG_OP = 'UPDATE' THEN
    INSERT INTO log_tbl (what) VALUES (format('update %s -> %s', OLD, NEW));
    IF NEW.a = 4 THEN RETURN NULL; END IF;
    UPDATE base_tbl SET b = NEW.b WHERE a = OLD.a;
    RETURN NEW;
  ELSE
    INSERT INTO log_tbl (what) VALUES (format('delete %s', OLD));
    DELETE FROM base_tbl WHERE a = OLD.a;
    RETURN OLD;
  END IF;
END $$ LANGUAGE plpgsql;
-- partial set of triggers
TRUNCATE log_tbl;
CREATE TRIGGER v_tr_ins INSTEAD OF INSERT ON v_tr FOR EACH ROW EXECUTE FUNCTION v_tr_fn();
MERGE INTO v_tr t USING (VALUES (100, 'n')) AS s(a, b) ON t.a = s.a
  WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
MERGE INTO v_tr t USING (VALUES (100, 'n')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN UPDATE SET b = s.b WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
MERGE INTO v_tr t USING (VALUES (100, 'n')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN DO NOTHING;
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
CREATE TRIGGER v_tr_upd INSTEAD OF UPDATE ON v_tr FOR EACH ROW EXECUTE FUNCTION v_tr_fn();
CREATE TRIGGER v_tr_del INSTEAD OF DELETE ON v_tr FOR EACH ROW EXECUTE FUNCTION v_tr_fn();
CREATE TRIGGER v_tr_bs BEFORE INSERT OR UPDATE OR DELETE ON v_tr FOR EACH STATEMENT EXECUTE FUNCTION v_tr_fn();
CREATE TRIGGER v_tr_as AFTER INSERT OR UPDATE OR DELETE ON v_tr FOR EACH STATEMENT EXECUTE FUNCTION v_tr_fn();
SELECT * FROM base_tbl ORDER BY a;
MERGE INTO v_tr t USING (VALUES (1, 'one'), (2, 'two'), (3, 'three'), (4, 'four'), (100, 'hundred')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED AND t.a = 1 THEN DELETE
  WHEN MATCHED THEN UPDATE SET b = s.b
  WHEN NOT MATCHED THEN INSERT (a, b) VALUES (s.a, s.b)
  RETURNING merge_action(), s.a, old, new, t.*;
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
SELECT * FROM base_tbl ORDER BY a;
-- only some kinds of actions: only their statement triggers fire
MERGE INTO v_tr t USING (VALUES (2, 'x')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DELETE;
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
MERGE INTO v_tr t USING (VALUES (2, 'x')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN DO NOTHING;
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
-- NOT MATCHED BY SOURCE, merge_action, conditions on the view row
MERGE INTO v_tr t USING (VALUES (3)) AS s(a) ON t.a = s.a
  WHEN NOT MATCHED BY SOURCE AND t.a > 20 THEN DELETE
  WHEN NOT MATCHED BY SOURCE THEN UPDATE SET b = 'unmatched'
  RETURNING merge_action(), old.a, new.b;
SELECT what FROM log_tbl ORDER BY what; TRUNCATE log_tbl;
SELECT * FROM base_tbl ORDER BY a;
-- an INSTEAD OF view with no triggers for an action that's only DO NOTHING
CREATE TABLE tr_base (a int, b text);
CREATE VIEW v_tr2 AS SELECT * FROM tr_base;
CREATE TRIGGER v_tr2_ins INSTEAD OF INSERT ON v_tr2 FOR EACH ROW EXECUTE FUNCTION v_tr_fn();
MERGE INTO v_tr2 t USING (VALUES (1, 'x')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DO NOTHING WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b) RETURNING t.*;
-- auto-updatable view with a trigger for a different action than used: auto path, partial set is an error
CREATE TRIGGER v_tr2_upd INSTEAD OF UPDATE ON v_tr2 FOR EACH ROW EXECUTE FUNCTION v_tr_fn();
MERGE INTO v_tr2 t USING (VALUES (1, 'x')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (s.a, s.b);
MERGE INTO v_tr2 t USING (VALUES (1, 'x')) AS s(a, b) ON t.a = s.a
  WHEN MATCHED THEN DELETE;
SELECT * FROM tr_base;

-- permissions on the view (no denials here: stock raises them at Bind for views,
-- ours at Execute)
CREATE ROLE regress_mvu2;
CREATE TABLE perm_tbl (a int, b text);
INSERT INTO perm_tbl VALUES (1, 'x');
CREATE VIEW perm_v AS SELECT * FROM perm_tbl;
GRANT SELECT, UPDATE ON perm_v TO regress_mvu2;
SET ROLE regress_mvu2;
MERGE INTO perm_v t USING (VALUES (1)) AS s(a) ON t.a = s.a WHEN MATCHED THEN UPDATE SET b = 'y';
RESET ROLE;
SELECT * FROM perm_tbl;
