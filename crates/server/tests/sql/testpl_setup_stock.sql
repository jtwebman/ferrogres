-- testpl_setup.sql's functions in PL/pgSQL, for stock (testpl.sql runs on
-- both): same names, signatures, results and notices.
CREATE TABLE users (fname text, lname text, username text, userid serial);
INSERT INTO users (fname, lname, username) VALUES ('jane', 'doe', 'j_doe'), ('john', 'doe', 'johnd'), ('willem', 'doe', 'w_doe'), ('rick', 'smith', 'slash');
CREATE TABLE subtransaction_tbl (i integer);
CREATE TYPE named_pair AS (i integer, j integer);
CREATE TABLE trigger_test (i int, v text);
CREATE VIEW trigger_test_view AS SELECT * FROM trigger_test;

CREATE FUNCTION test_param_names0(integer, integer) RETURNS int AS $$ BEGIN RETURN $1 + $2; END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_param_names1(a0 integer, a1 text) RETURNS boolean AS $$ BEGIN RETURN a0 > 0 AND a1 <> ''; END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_strict(a text) RETURNS text STRICT AS $$ BEGIN RETURN 'got ' || a; END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_void() RETURNS void AS $$ BEGIN RAISE NOTICE 'void'; END $$ LANGUAGE plpgsql;

CREATE PROCEDURE test_proc1() AS $$ BEGIN RAISE NOTICE 'proc1'; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE test_proc5(INOUT a text) AS $$ BEGIN a := a || '+' || a; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE test_proc6(a int, INOUT b int, INOUT c int) AS $$ BEGIN b := b * a; c := c * a; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE test_proc9(IN a int, OUT b int) AS $$ BEGIN b := a * 2; END $$ LANGUAGE plpgsql;

CREATE FUNCTION multiout_simple(OUT i integer, OUT j integer) AS $$ BEGIN i := 1; j := 2; END $$ LANGUAGE plpgsql;
CREATE FUNCTION multiout_inout(INOUT a int, OUT b text) AS $$ BEGIN b := 'x' || a; a := a * 2; END $$ LANGUAGE plpgsql;
CREATE FUNCTION multiout_composite(a int) RETURNS named_pair AS $$ BEGIN RETURN ROW(a, a * 10)::named_pair; END $$ LANGUAGE plpgsql;
CREATE FUNCTION make_pair(a int, b int) RETURNS named_pair AS $$ BEGIN RETURN ROW(a, b)::named_pair; END $$ LANGUAGE plpgsql;
CREATE FUNCTION pair_fields(p named_pair) RETURNS text AS $$ BEGIN RETURN format('i=%s j=%s', p.i, p.j); END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_variadic(VARIADIC a text[]) RETURNS text AS $$ BEGIN RETURN array_to_string(a, ','); END $$ LANGUAGE plpgsql;

CREATE FUNCTION test_setof_as_list(count integer, content text) RETURNS SETOF text AS $$ BEGIN RETURN QUERY SELECT content FROM generate_series(1, count); END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_setof_pairs(n int) RETURNS SETOF named_pair AS $$ BEGIN RETURN QUERY SELECT g, g * g FROM generate_series(1, n) g; END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_table(n int) RETURNS TABLE (k int, v text) AS $$ BEGIN RETURN QUERY SELECT g, 'v' || g FROM generate_series(1, n) g; END $$ LANGUAGE plpgsql;
CREATE FUNCTION test_setof_out(n int, OUT a int, OUT b int) RETURNS SETOF record AS $$ BEGIN RETURN QUERY SELECT g, -g FROM generate_series(1, n) g; END $$ LANGUAGE plpgsql;

CREATE FUNCTION trig_show() RETURNS trigger AS $$
BEGIN
  RAISE NOTICE 'TD[name] => %', TG_NAME;
  RAISE NOTICE 'TD[when] => %', TG_WHEN;
  RAISE NOTICE 'TD[level] => %', TG_LEVEL;
  RAISE NOTICE 'TD[event] => %', TG_OP;
  RAISE NOTICE 'TD[table] => %.%', TG_TABLE_SCHEMA, TG_TABLE_NAME;
  RAISE NOTICE 'TD[args] => %', coalesce(array_to_string(TG_ARGV, ', '), '');
  IF TG_LEVEL = 'ROW' AND TG_OP IN ('UPDATE', 'DELETE') THEN
    RAISE NOTICE 'TD[old] => i=% v=%', OLD.i, OLD.v;
  END IF;
  IF TG_LEVEL = 'ROW' AND TG_OP IN ('INSERT', 'UPDATE') THEN
    RAISE NOTICE 'TD[new] => i=% v=%', NEW.i, NEW.v;
  END IF;
  IF TG_LEVEL = 'ROW' AND TG_WHEN <> 'AFTER' THEN
    IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
  END IF;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION trig_modify() RETURNS trigger AS $$ BEGIN NEW.v := 'modified'; RETURN NEW; END $$ LANGUAGE plpgsql;
CREATE FUNCTION trig_skip() RETURNS trigger AS $$ BEGIN RETURN NULL; END $$ LANGUAGE plpgsql;
CREATE FUNCTION trig_instead() RETURNS trigger AS $$
BEGIN
  RAISE NOTICE 'TD[name] => %', TG_NAME;
  RAISE NOTICE 'TD[when] => %', TG_WHEN;
  RAISE NOTICE 'TD[level] => %', TG_LEVEL;
  RAISE NOTICE 'TD[event] => %', TG_OP;
  RAISE NOTICE 'TD[table] => %.%', TG_TABLE_SCHEMA, TG_TABLE_NAME;
  RAISE NOTICE 'TD[args] => %', coalesce(array_to_string(TG_ARGV, ', '), '');
  RAISE NOTICE 'TD[new] => i=% v=%', NEW.i, NEW.v;
  INSERT INTO trigger_test VALUES (99, 'via view');
  RETURN NEW;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION trig_spi() RETURNS trigger AS $$ BEGIN INSERT INTO subtransaction_tbl VALUES (7); RETURN NULL; END $$ LANGUAGE plpgsql;

CREATE FUNCTION snitch() RETURNS event_trigger AS $$ BEGIN RAISE NOTICE 'testpl snitch: % %', TG_EVENT, TG_TAG; END $$ LANGUAGE plpgsql;

CREATE FUNCTION spi_prepared_plan_test_one(a text) RETURNS text AS $$
BEGIN RETURN (SELECT 'there are ' || count(*) || ' ' || a || 's' FROM users WHERE lname = a); END $$ LANGUAGE plpgsql;
CREATE FUNCTION spi_prepared_plan_test_nested(a text) RETURNS text AS $$
BEGIN RETURN spi_prepared_plan_test_one('doe') || ' and ' || a; END $$ LANGUAGE plpgsql;
CREATE FUNCTION spi_cursor_sum() RETURNS text AS $$
DECLARE c refcursor; r record; s bigint := 0; n int := 0;
BEGIN
  OPEN c FOR SELECT userid FROM users ORDER BY userid;
  LOOP
    FETCH c INTO r;
    EXIT WHEN NOT FOUND;
    s := s + r.userid;
    n := n + 1;
  END LOOP;
  CLOSE c;
  RETURN format('sum=%s batches=%s', s, (n + 1) / 2);
END $$ LANGUAGE plpgsql;
CREATE FUNCTION spi_cursor_insert() RETURNS text AS $$
DECLARE c refcursor;
BEGIN OPEN c FOR EXECUTE 'INSERT INTO users (fname) VALUES (''x'')'; RETURN 'opened'; END $$ LANGUAGE plpgsql;
CREATE FUNCTION spi_cursor_open(l text) RETURNS text AS $$
DECLARE c refcursor;
BEGIN OPEN c FOR EXECUTE 'SELECT fname FROM users WHERE lname = $1 ORDER BY fname' USING l; RETURN c; END $$ LANGUAGE plpgsql;

CREATE FUNCTION subtransaction_ctx_test(what_error text = NULL) RETURNS text AS $$
BEGIN
  BEGIN
    INSERT INTO subtransaction_tbl VALUES (1);
    INSERT INTO subtransaction_tbl VALUES (2);
    IF what_error = 'SPI' THEN
      INSERT INTO subtransaction_tbl VALUES ('oops');
    ELSIF what_error = 'language' THEN
      RAISE EXCEPTION 'language exception';
    END IF;
  EXCEPTION WHEN OTHERS THEN RAISE;
  END;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION subtransaction_nested_test(swallow boolean = 'f') RETURNS text AS $$
BEGIN
  INSERT INTO subtransaction_tbl VALUES (1);
  BEGIN
    INSERT INTO subtransaction_tbl VALUES (2);
    BEGIN
      INSERT INTO subtransaction_tbl VALUES (3);
      EXECUTE 'error';
    EXCEPTION WHEN OTHERS THEN
      IF NOT swallow THEN RAISE; END IF;
      RAISE NOTICE 'Swallowed %', SQLERRM;
    END;
  END;
  RETURN 'ok';
END $$ LANGUAGE plpgsql;
CREATE FUNCTION subtransaction_deeply_nested_test() RETURNS text AS $$
BEGIN
  INSERT INTO subtransaction_tbl VALUES (1);
  RETURN subtransaction_nested_test('t');
END $$ LANGUAGE plpgsql;

CREATE FUNCTION raise_full(msg text, detail text = NULL, hint text = NULL, state text = NULL) RETURNS void AS $$
BEGIN
  IF state IS NOT NULL THEN
    RAISE EXCEPTION USING MESSAGE = msg, DETAIL = detail, HINT = hint, ERRCODE = state;
  END IF;
  RAISE EXCEPTION '%', msg;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION nested_error_raise() RETURNS text AS $$ BEGIN RAISE EXCEPTION 'boom'; END $$ LANGUAGE plpgsql;
CREATE FUNCTION nested_error_2() RETURNS text AS $$ BEGIN RETURN nested_error_raise(); END $$ LANGUAGE plpgsql;
CREATE FUNCTION nested_error_1() RETURNS text AS $$ BEGIN RETURN nested_error_2(); END $$ LANGUAGE plpgsql;

CREATE TABLE test1 (a int, b text);
CREATE TABLE test2 (x int);
INSERT INTO test2 VALUES (0), (1), (2), (3), (4);
CREATE PROCEDURE transaction_test1() AS $$
BEGIN
  INSERT INTO test1 (a) VALUES (0);
  COMMIT;
  INSERT INTO test1 (a) VALUES (1);
  ROLLBACK;
  INSERT INTO test1 (a) VALUES (2);
  COMMIT;
  INSERT INTO test1 (a) VALUES (3);
  ROLLBACK;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION transaction_test2() RETURNS int AS $$ BEGIN INSERT INTO test1 (a) VALUES (0); COMMIT; RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION transaction_test3() RETURNS int AS $$ BEGIN CALL transaction_test1(); RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION transaction_test4() RETURNS int AS $$ BEGIN EXECUTE 'DO LANGUAGE plpgsql $x$ BEGIN COMMIT; END $x$'; RETURN 1; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE transaction_test5() AS $$ BEGIN CALL transaction_test1(); END $$ LANGUAGE plpgsql;
CREATE PROCEDURE transaction_test6() AS $$ BEGIN EXECUTE 'CALL transaction_test1()'; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE transaction_subxact() AS $$ BEGIN BEGIN COMMIT; EXCEPTION WHEN division_by_zero THEN NULL; END; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE transaction_chain() AS $$
BEGIN
  ROLLBACK;
  SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
  INSERT INTO test1 VALUES (1, current_setting('transaction_isolation'));
  COMMIT AND CHAIN;
  INSERT INTO test1 VALUES (2, current_setting('transaction_isolation'));
  ROLLBACK AND CHAIN;
  INSERT INTO test1 VALUES (3, current_setting('transaction_isolation'));
  COMMIT;
  INSERT INTO test1 VALUES (4, current_setting('transaction_isolation'));
END $$ LANGUAGE plpgsql;
CREATE PROCEDURE cursor_loop_commit() AS $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM test2 ORDER BY x LOOP INSERT INTO test1 (a) VALUES (r.x); COMMIT; END LOOP; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE cursor_loop_error() AS $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM test2 ORDER BY x LOOP INSERT INTO test1 (a) VALUES (12/(r.x-2)); COMMIT; END LOOP; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE cursor_loop_rollback() AS $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM test2 ORDER BY x LOOP INSERT INTO test1 (a) VALUES (r.x); ROLLBACK; END LOOP; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE cursor_loop_alternate() AS $$ DECLARE r record; BEGIN FOR r IN SELECT * FROM test2 ORDER BY x LOOP INSERT INTO test1 (a) VALUES (r.x); IF r.x % 2 = 0 THEN COMMIT; ELSE ROLLBACK; END IF; END LOOP; END $$ LANGUAGE plpgsql;
CREATE PROCEDURE cursor_loop_dml() AS $$ DECLARE r record; BEGIN FOR r IN UPDATE test2 SET x = x RETURNING x LOOP COMMIT; END LOOP; END $$ LANGUAGE plpgsql;

-- transition tables
CREATE TABLE tt_test (i int, v text);
CREATE FUNCTION tt_new() RETURNS trigger AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT count(*) AS n, sum(i) AS s FROM newtab LOOP RAISE NOTICE 'n=% s=%', r.n, coalesce(r.s::text, 'NULL'); END LOOP;
  FOR r IN SELECT * FROM newtab ORDER BY i LOOP RAISE NOTICE 'i=% v=%', r.i, r.v; END LOOP;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION tt_old() RETURNS trigger AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT count(*) AS n FROM oldtab LOOP RAISE NOTICE 'n=%', r.n; END LOOP;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION tt_both() RETURNS trigger AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT o.i AS oi, o.v AS ov, n.v AS nv FROM oldtab o JOIN newtab n ON o.i = n.i ORDER BY o.i LOOP RAISE NOTICE 'oi=% ov=% nv=%', r.oi, r.ov, r.nv; END LOOP;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION tt_plan() RETURNS trigger AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT count(*) AS n FROM newtab LOOP RAISE NOTICE 'n=%', r.n; END LOOP;
  RETURN NULL;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION tt_missing() RETURNS trigger AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT count(*) FROM nosuchtab LOOP END LOOP;
  RETURN NULL;
END $$ LANGUAGE plpgsql;

-- error context
CREATE FUNCTION ctx_inner() RETURNS int AS $$ BEGIN RAISE NOTICE 'inner notice'; RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_inner_err() RETURNS int AS $$ BEGIN RAISE EXCEPTION 'inner error'; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_query() RETURNS int AS $$ BEGIN PERFORM ctx_inner(); RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_plan() RETURNS int AS $$ BEGIN PERFORM ctx_inner(); RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_simple() RETURNS int AS $$ BEGIN RETURN ctx_inner(); END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_nested() RETURNS int AS $$ BEGIN PERFORM ctx_query(); RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_query_err() RETURNS int AS $$ BEGIN PERFORM ctx_inner_err(); RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_own() RETURNS void AS $$ BEGIN RAISE NOTICE 'own notice'; RAISE EXCEPTION 'own error'; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_ddl() RETURNS void AS $$ BEGIN DROP TABLE IF EXISTS ctx_nosuch; END $$ LANGUAGE plpgsql;

-- a kept plan revalidated under its locks (testpl_replan)
CREATE TABLE replan_t (a int);
INSERT INTO replan_t VALUES (1);
CREATE FUNCTION replan_show() RETURNS void AS $$
DECLARE r record;
BEGIN
  FOR r IN SELECT * FROM replan_t LOOP
    RAISE NOTICE '%', (SELECT string_agg(key || '=' || coalesce(value, 'NULL'), ' ') FROM json_each_text(row_to_json(r)));
  END LOOP;
END $$ LANGUAGE plpgsql;
