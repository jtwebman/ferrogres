SELECT gist_translate_cmptype_common(7);
SELECT gist_translate_cmptype_common(3);
CREATE FUNCTION e_rows(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN FOR r IN EXECUTE 'explain ' || q LOOP RETURN regexp_replace(r, 'cost=[0-9.]+\.\.[0-9.]+', 'cost=N..N'); END LOOP; END $$;
SELECT e_rows('SELECT * FROM generate_series(1.0, 25.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(1.0, 25.0, 2.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, 1.0, -1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, 1.0, 1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(25.0, NULL, 1.0) g(s)');
SELECT e_rows('SELECT * FROM generate_series(1.0, ''NaN''::numeric) g(s)');
CREATE TABLE rule_merge1 (a int, b text);
-- test deparsing
CREATE TABLE sf_target(id int, data text, filling int[]);

CREATE FUNCTION merge_sf_test()
 RETURNS TABLE(action text, a int, b text,
               id int, data text, filling int[],
               old_id int, old_data text, old_filling int[],
               new_id int, new_data text, new_filling int[])
 LANGUAGE sql
BEGIN ATOMIC
 MERGE INTO sf_target t
   USING rule_merge1 s
   ON (s.a = t.id)
WHEN MATCHED
   AND (s.a + t.id) = 42
   THEN UPDATE SET data = repeat(t.data, s.a) || s.b, id = length(s.b)
WHEN NOT MATCHED
   AND (s.b IS NOT NULL)
   THEN INSERT (data, id)
   VALUES (s.b, s.a)
WHEN MATCHED
   AND length(s.b || t.data) > 10
   THEN UPDATE SET data = s.b
WHEN MATCHED
   AND s.a > 200
   THEN UPDATE SET filling[s.a] = t.id
WHEN MATCHED
   AND s.a > 100
   THEN DELETE
WHEN MATCHED
   THEN DO NOTHING
WHEN NOT MATCHED
   AND s.a > 200
   THEN INSERT DEFAULT VALUES
WHEN NOT MATCHED
   AND s.a > 100
   THEN INSERT (id, data) OVERRIDING USER VALUE
   VALUES (s.a, DEFAULT)
WHEN NOT MATCHED
   AND s.a > 0
   THEN INSERT
   VALUES (s.a, s.b, DEFAULT)
WHEN NOT MATCHED
   THEN INSERT (filling[1], id)
   VALUES (s.a, s.a)
RETURNING
   WITH (OLD AS o, NEW AS n)
   merge_action() AS action, *, o.*, n.*;
END;

\sf merge_sf_test

CREATE FUNCTION merge_sf_test2()
 RETURNS void
 LANGUAGE sql
BEGIN ATOMIC
 MERGE INTO sf_target t
   USING rule_merge1 s
   ON (s.a = t.id)
WHEN NOT MATCHED
   THEN INSERT (data, id)
   VALUES (s.a, s.a)
WHEN MATCHED
   THEN UPDATE SET data = s.b
WHEN NOT MATCHED BY SOURCE
CREATE TABLE ruletest1 (a int);
CREATE TABLE ruletest2 (b int);

CREATE RULE rule1 AS ON INSERT TO ruletest1
    DO INSTEAD INSERT INTO ruletest2 VALUES (NEW.*);

INSERT INTO ruletest1 VALUES (1);
ALTER TABLE ruletest1 DISABLE RULE rule1;
INSERT INTO ruletest1 VALUES (2);
ALTER TABLE ruletest1 ENABLE RULE rule1;
SET session_replication_role = replica;
INSERT INTO ruletest1 VALUES (3);
ALTER TABLE ruletest1 ENABLE REPLICA RULE rule1;
INSERT INTO ruletest1 VALUES (4);
RESET session_replication_role;
INSERT INTO ruletest1 VALUES (5);

SELECT * FROM ruletest1;
SELECT * FROM ruletest2;
CREATE TABLE ins_ord (id int, data text DEFAULT 'x', f int[]);
CREATE FUNCTION ins_ord_f() RETURNS void LANGUAGE sql BEGIN ATOMIC
 MERGE INTO ins_ord t USING (SELECT 1 a, 'x' b) s ON s.a = t.id
 WHEN NOT MATCHED AND s.a > 5 THEN INSERT (data, id) VALUES (s.b, s.a)
 WHEN NOT MATCHED THEN INSERT (f[1], id, data) VALUES (1, s.a, DEFAULT); END;
\sf ins_ord_f
SELECT ins_ord_f();
SELECT * FROM ins_ord;

-- P1-251: a column default naming the table's own rowtype
CREATE TABLE rowself_def251 (a int, b int DEFAULT ('(5,6)'::rowself_def251).a);
INSERT INTO rowself_def251 (a) VALUES (1);
SELECT * FROM rowself_def251;
\d rowself_def251
DROP TABLE rowself_def251;
CREATE TABLE rowself_def251 (a int, b int DEFAULT ('(5,6)'::nosuch251).a);

-- P1-251: a dead subquery's RTEs are not in the flat range table (no
-- prefix), and an unresolvable record field is f<N>
EXPLAIN (VERBOSE, COSTS OFF)
SELECT (ss.a).x, (ss.a).n FROM
  (SELECT information_schema._pg_expandarray(array[1,2]) AS a) ss
WHERE false;

-- notices raised inside a function obey its own SET client_min_messages
CREATE FUNCTION f_quiet() RETURNS int LANGUAGE plpgsql SET client_min_messages = error AS $$ BEGIN RAISE WARNING 'hidden'; RAISE NOTICE 'hidden too'; RETURN 1; END $$;
CREATE FUNCTION f_loud() RETURNS int LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'shown'; RETURN 2; END $$;
SELECT f_quiet(), f_loud();
SELECT pg_terminate_backend(999999);
CREATE FUNCTION f_t(int) RETURNS bool LANGUAGE plpgsql SET client_min_messages = error AS $$ BEGIN RETURN pg_terminate_backend($1); END $$;
SELECT f_t(999999);
