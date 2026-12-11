-- Calls, triggers, event triggers, SPI and subtransactions of functions in
-- testpl (ours, testpl_setup.sql) and the same functions in PL/pgSQL
-- (stock, testpl_setup_stock.sql): the replies must match, CONTEXT and
-- error positions aside. Ported from src/pl/plpython/sql and
-- src/pl/plperl/sql.

-- plpython_test / plpython_params
SELECT test_param_names0(2, 7), test_param_names1(1, 'x'), test_strict(NULL), test_strict('a');
SELECT test_param_names1(0, 'x');
SELECT test_void();
SELECT test_void() IS NULL;

-- plpython_call / plperl_call
CALL test_proc1();
CALL test_proc5('abc');
CALL test_proc6(2, 3, 4);
CALL test_proc9(5, NULL);
DO $$ DECLARE a int; BEGIN CALL test_proc9(7, a); RAISE NOTICE 'a = %', a; END $$;

-- plpython_composite / plpython_record
SELECT multiout_simple();
SELECT * FROM multiout_simple();
SELECT i, j + 2 FROM multiout_simple();
SELECT * FROM multiout_inout(3);
SELECT (multiout_inout(4)).*;
SELECT multiout_composite(4), (multiout_composite(4)).j;
SELECT * FROM multiout_composite(5);
SELECT make_pair(1, 2);
SELECT * FROM make_pair(3, 4);
SELECT (make_pair(5, NULL)).*;
SELECT pair_fields(ROW(1, 2)::named_pair);
SELECT test_variadic('a', 'b', 'c');
SELECT test_variadic(VARIADIC ARRAY['x', 'y']);

-- plpython_setof
SELECT test_setof_as_list(3, 'x');
SELECT test_setof_as_list(0, 'x');
SELECT * FROM test_setof_as_list(2, 'y') WITH ORDINALITY;
SELECT * FROM test_setof_pairs(3);
SELECT test_setof_pairs(2);
SELECT * FROM test_table(2);
SELECT * FROM test_setof_out(2);
SELECT u.fname, t.* FROM users u, LATERAL test_table(2) t WHERE u.lname = 'smith';

-- plpython_trigger / plperl_trigger
CREATE TRIGGER show_trigger_data_trig BEFORE INSERT OR UPDATE OR DELETE ON trigger_test FOR EACH ROW EXECUTE PROCEDURE trig_show(23, 'skidoo');
INSERT INTO trigger_test VALUES (1, 'insert');
UPDATE trigger_test SET v = 'update' WHERE i = 1;
DELETE FROM trigger_test;
DROP TRIGGER show_trigger_data_trig ON trigger_test;
CREATE TRIGGER show_stmt AFTER INSERT ON trigger_test FOR EACH STATEMENT EXECUTE PROCEDURE trig_show();
INSERT INTO trigger_test VALUES (2, 'x');
DROP TRIGGER show_stmt ON trigger_test;
CREATE TRIGGER modify BEFORE INSERT OR UPDATE ON trigger_test FOR EACH ROW EXECUTE PROCEDURE trig_modify();
INSERT INTO trigger_test VALUES (3, 'y');
UPDATE trigger_test SET v = 'changed' WHERE i = 2;
SELECT * FROM trigger_test ORDER BY i;
DROP TRIGGER modify ON trigger_test;
CREATE TRIGGER skip BEFORE DELETE ON trigger_test FOR EACH ROW EXECUTE PROCEDURE trig_skip();
DELETE FROM trigger_test;
SELECT count(*) FROM trigger_test;
DROP TRIGGER skip ON trigger_test;
CREATE TRIGGER instead INSTEAD OF INSERT ON trigger_test_view FOR EACH ROW EXECUTE PROCEDURE trig_instead();
INSERT INTO trigger_test_view VALUES (5, 'v');
SELECT * FROM trigger_test ORDER BY i;
CREATE TRIGGER spi_after AFTER INSERT ON trigger_test FOR EACH ROW EXECUTE PROCEDURE trig_spi();
INSERT INTO trigger_test VALUES (6, 'z');
SELECT * FROM subtransaction_tbl;
DROP TRIGGER spi_after ON trigger_test;
TRUNCATE subtransaction_tbl;

-- plperl_trigger: event triggers
CREATE EVENT TRIGGER snitch_start ON ddl_command_start EXECUTE PROCEDURE snitch();
CREATE EVENT TRIGGER snitch_end ON ddl_command_end EXECUTE PROCEDURE snitch();
CREATE TABLE foo ();
DROP TABLE foo;
DROP EVENT TRIGGER snitch_start;
DROP EVENT TRIGGER snitch_end;

-- plpython_spi
SELECT spi_prepared_plan_test_one('doe'), spi_prepared_plan_test_one('smith');
SELECT spi_prepared_plan_test_nested('smith');
ALTER TABLE users ADD COLUMN extra int;
SELECT spi_prepared_plan_test_one('doe');
SELECT spi_cursor_sum();
SELECT spi_cursor_insert();
BEGIN;
SELECT spi_cursor_open('doe');
SELECT name, statement FROM pg_cursors WHERE name <> '';
FETCH ALL FROM "<unnamed portal 1>";
COMMIT;

-- plpython_subtransaction
SELECT subtransaction_ctx_test();
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
SELECT subtransaction_ctx_test('SPI');
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
SELECT subtransaction_ctx_test('language');
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
SELECT subtransaction_nested_test();
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
SELECT subtransaction_nested_test('t');
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
SELECT subtransaction_deeply_nested_test();
SELECT * FROM subtransaction_tbl;
TRUNCATE subtransaction_tbl;
BEGIN;
INSERT INTO subtransaction_tbl VALUES (10);
SELECT subtransaction_nested_test('t');
ROLLBACK;
SELECT * FROM subtransaction_tbl;

-- plpython_error / plpython_ereport
SELECT raise_full('stop on error', 'some detail', 'some hint', 'XX987');
SELECT raise_full('only a message');
SELECT nested_error_1();

-- plpython_transaction / plpgsql_transaction
CALL transaction_test1();
SELECT * FROM test1;
TRUNCATE test1;
-- not in a transaction block, a function, or a function's CALL or DO
BEGIN;
CALL transaction_test1();
ROLLBACK;
SELECT transaction_test2();
SELECT transaction_test3();
SELECT transaction_test4();
SELECT * FROM test1;
-- a procedure's CALL statement may (5); a query running CALL may not (6)
CALL transaction_test5();
SELECT * FROM test1;
TRUNCATE test1;
CALL transaction_test6();
CALL transaction_subxact();
-- AND CHAIN keeps the isolation level
CALL transaction_chain();
SELECT * FROM test1 ORDER BY a;
TRUNCATE test1;
-- cursor loops go on after COMMIT and ROLLBACK (the cursor is held)
CALL cursor_loop_commit();
SELECT * FROM test1;
SELECT name FROM pg_cursors WHERE name <> '';
TRUNCATE test1;
CALL cursor_loop_error();
SELECT * FROM test1;
SELECT name FROM pg_cursors WHERE name <> '';
TRUNCATE test1;
CALL cursor_loop_rollback();
SELECT * FROM test1;
SELECT name FROM pg_cursors WHERE name <> '';
TRUNCATE test1;
CALL cursor_loop_alternate();
SELECT * FROM test1;
SELECT name FROM pg_cursors WHERE name <> '';
CALL cursor_loop_dml();
SELECT * FROM test2;

-- transition tables (pl_exec.c plpgsql_exec_trigger / SPI_register_trigger_data)
CREATE TRIGGER tt_ins AFTER INSERT ON tt_test REFERENCING NEW TABLE AS newtab FOR EACH STATEMENT EXECUTE PROCEDURE tt_new();
INSERT INTO tt_test VALUES (1, 'a'), (2, 'b'), (3, 'c');
INSERT INTO tt_test SELECT 10, 'd' WHERE false;
DROP TRIGGER tt_ins ON tt_test;
CREATE TRIGGER tt_upd AFTER UPDATE ON tt_test REFERENCING OLD TABLE AS oldtab NEW TABLE AS newtab FOR EACH STATEMENT EXECUTE PROCEDURE tt_both();
UPDATE tt_test SET v = v || '!' WHERE i < 3;
DROP TRIGGER tt_upd ON tt_test;
CREATE TRIGGER tt_del AFTER DELETE ON tt_test REFERENCING OLD TABLE AS oldtab FOR EACH STATEMENT EXECUTE PROCEDURE tt_old();
DELETE FROM tt_test WHERE i > 1;
DROP TRIGGER tt_del ON tt_test;
CREATE TRIGGER tt_row AFTER INSERT ON tt_test REFERENCING NEW TABLE AS newtab FOR EACH ROW EXECUTE PROCEDURE tt_new();
INSERT INTO tt_test VALUES (20, 'x'), (21, 'y');
DROP TRIGGER tt_row ON tt_test;
CREATE TRIGGER tt_pl AFTER INSERT ON tt_test REFERENCING NEW TABLE AS newtab FOR EACH STATEMENT EXECUTE PROCEDURE tt_plan();
INSERT INTO tt_test VALUES (30, 'p');
INSERT INTO tt_test VALUES (31, 'q'), (32, 'r');
INSERT INTO tt_test VALUES (33, 's');
DROP TRIGGER tt_pl ON tt_test;
CREATE TRIGGER tt_bad AFTER INSERT ON tt_test REFERENCING NEW TABLE AS newtab FOR EACH STATEMENT EXECUTE PROCEDURE tt_missing();
INSERT INTO tt_test VALUES (40, 'z');
DROP TRIGGER tt_bad ON tt_test;

-- CONTEXT lines of notices and errors from nested queries (compared for
-- /* ctx */ statements; each function's own line as <fn name>)
SELECT /* ctx */ ctx_query();
SELECT /* ctx */ ctx_plan();
SELECT /* ctx */ ctx_plan();
SELECT /* ctx */ ctx_simple();
SELECT /* ctx */ ctx_nested();
SELECT /* ctx */ ctx_query_err();
SELECT /* ctx */ ctx_own();
SELECT /* ctx */ ctx_ddl();
