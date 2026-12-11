-- testpl.sql's functions in testpl (crates/contrib/src/testpl.rs), the
-- test language on the extension API; testpl_setup_stock.sql has the same
-- in PL/pgSQL for stock. Ported from src/pl/plpython/sql and
-- src/pl/plperl/sql.
CREATE TABLE users (fname text, lname text, username text, userid serial);
INSERT INTO users (fname, lname, username) VALUES ('jane', 'doe', 'j_doe'), ('john', 'doe', 'johnd'), ('willem', 'doe', 'w_doe'), ('rick', 'smith', 'slash');
CREATE TABLE subtransaction_tbl (i integer);
CREATE TYPE named_pair AS (i integer, j integer);
CREATE TABLE trigger_test (i int, v text);
CREATE VIEW trigger_test_view AS SELECT * FROM trigger_test;

-- (after the tables and types: their OIDs are stock's)
CREATE FUNCTION testpl_call_handler() RETURNS language_handler AS '$libdir/testpl' LANGUAGE C;
CREATE FUNCTION testpl_inline_handler(internal) RETURNS void AS '$libdir/testpl' LANGUAGE C;
CREATE FUNCTION testpl_validator(oid) RETURNS void AS '$libdir/testpl' LANGUAGE C;
CREATE LANGUAGE testpl HANDLER testpl_call_handler INLINE testpl_inline_handler VALIDATOR testpl_validator;

-- plpython_test / plpython_params: IN arguments
CREATE FUNCTION test_param_names0(integer, integer) RETURNS int AS 'query SELECT $1 + $2' LANGUAGE testpl;
CREATE FUNCTION test_param_names1(a0 integer, a1 text) RETURNS boolean AS 'query SELECT $1 > 0 AND $2 <> ''''' LANGUAGE testpl;
CREATE FUNCTION test_strict(a text) RETURNS text STRICT AS 'query SELECT ''got '' || $1' LANGUAGE testpl;
CREATE FUNCTION test_void() RETURNS void AS 'notice void' LANGUAGE testpl;

-- plpython_call / plperl_call: procedures with INOUT
CREATE PROCEDURE test_proc1() AS 'notice proc1' LANGUAGE testpl;
CREATE PROCEDURE test_proc5(INOUT a text) AS 'query SELECT $1 || ''+'' || $1' LANGUAGE testpl;
CREATE PROCEDURE test_proc6(a int, INOUT b int, INOUT c int) AS 'query SELECT $2 * $1, $3 * $1' LANGUAGE testpl;
CREATE PROCEDURE test_proc9(IN a int, OUT b int) AS 'query SELECT $1 * 2' LANGUAGE testpl;

-- plpython_composite / plpython_record: OUT parameters, composites
CREATE FUNCTION multiout_simple(OUT i integer, OUT j integer) AS 'query SELECT 1, 2' LANGUAGE testpl;
CREATE FUNCTION multiout_inout(INOUT a int, OUT b text) AS 'query SELECT $1 * 2, ''x'' || $1' LANGUAGE testpl;
CREATE FUNCTION multiout_composite(a int) RETURNS named_pair AS 'query SELECT $1, $1 * 10' LANGUAGE testpl;
CREATE FUNCTION make_pair(a int, b int) RETURNS named_pair AS 'make_row' LANGUAGE testpl;
CREATE FUNCTION pair_fields(p named_pair) RETURNS text AS 'fields' LANGUAGE testpl;
CREATE FUNCTION test_variadic(VARIADIC a text[]) RETURNS text AS 'query SELECT array_to_string($1, '','')' LANGUAGE testpl;

-- plpython_setof: SETOF and RETURNS TABLE
CREATE FUNCTION test_setof_as_list(count integer, content text) RETURNS SETOF text AS 'query SELECT $2 FROM generate_series(1, $1)' LANGUAGE testpl;
CREATE FUNCTION test_setof_pairs(n int) RETURNS SETOF named_pair AS 'query SELECT g, g * g FROM generate_series(1, $1) g' LANGUAGE testpl;
CREATE FUNCTION test_table(n int) RETURNS TABLE (k int, v text) AS 'query SELECT g, ''v'' || g FROM generate_series(1, $1) g' LANGUAGE testpl;
CREATE FUNCTION test_setof_out(n int, OUT a int, OUT b int) RETURNS SETOF record AS 'query SELECT g, -g FROM generate_series(1, $1) g' LANGUAGE testpl;

-- plpython_trigger / plperl_trigger
CREATE FUNCTION trig_show() RETURNS trigger AS 'trig_show' LANGUAGE testpl;
CREATE FUNCTION trig_modify() RETURNS trigger AS 'trig_modify v modified' LANGUAGE testpl;
CREATE FUNCTION trig_skip() RETURNS trigger AS 'trig_skip' LANGUAGE testpl;
CREATE FUNCTION trig_instead() RETURNS trigger AS $$
trig_show
query INSERT INTO trigger_test VALUES (99, 'via view')
$$ LANGUAGE testpl;
CREATE FUNCTION trig_spi() RETURNS trigger AS 'query INSERT INTO subtransaction_tbl VALUES (7)' LANGUAGE testpl;

-- plperl_trigger: event triggers
CREATE FUNCTION snitch() RETURNS event_trigger AS 'snitch' LANGUAGE testpl;

-- plpython_spi: kept plans, cursors
CREATE FUNCTION spi_prepared_plan_test_one(a text) RETURNS text AS 'plan SELECT ''there are '' || count(*) || '' '' || $1 || ''s'' FROM users WHERE lname = $1' LANGUAGE testpl;
CREATE FUNCTION spi_prepared_plan_test_nested(a text) RETURNS text AS 'plan SELECT spi_prepared_plan_test_one(''doe'') || '' and '' || $1' LANGUAGE testpl;
CREATE FUNCTION spi_cursor_sum() RETURNS text AS 'cursor_sum SELECT userid FROM users ORDER BY userid' LANGUAGE testpl;
CREATE FUNCTION spi_cursor_insert() RETURNS text AS 'cursor_sum INSERT INTO users (fname) VALUES (''x'')' LANGUAGE testpl;
CREATE FUNCTION spi_cursor_open(l text) RETURNS text AS 'cursor_open SELECT fname FROM users WHERE lname = $1 ORDER BY fname' LANGUAGE testpl;

-- plpython_subtransaction
CREATE FUNCTION subtransaction_ctx_test(what_error text = NULL) RETURNS text AS 'subxact_ctx' LANGUAGE testpl;
CREATE FUNCTION subtransaction_nested_test(swallow boolean = 'f') RETURNS text AS 'subxact_nested' LANGUAGE testpl;
CREATE FUNCTION subtransaction_deeply_nested_test() RETURNS text AS $$
query INSERT INTO subtransaction_tbl VALUES (1)
query SELECT subtransaction_nested_test('t')
$$ LANGUAGE testpl;

-- plpython_error / plpython_ereport
CREATE FUNCTION raise_full(msg text, detail text = NULL, hint text = NULL, state text = NULL) RETURNS void AS 'raise_full' LANGUAGE testpl;
CREATE FUNCTION nested_error_raise() RETURNS text AS 'error boom' LANGUAGE testpl;
CREATE FUNCTION nested_error_2() RETURNS text AS 'query SELECT nested_error_raise()' LANGUAGE testpl;
CREATE FUNCTION nested_error_1() RETURNS text AS 'query SELECT nested_error_2()' LANGUAGE testpl;

-- plpython_transaction / plpgsql_transaction: COMMIT and ROLLBACK
CREATE TABLE test1 (a int, b text);
CREATE TABLE test2 (x int);
INSERT INTO test2 VALUES (0), (1), (2), (3), (4);
CREATE PROCEDURE transaction_test1() AS $$
query INSERT INTO test1 (a) VALUES (0)
commit
query INSERT INTO test1 (a) VALUES (1)
rollback
query INSERT INTO test1 (a) VALUES (2)
commit
query INSERT INTO test1 (a) VALUES (3)
rollback
$$ LANGUAGE testpl;
CREATE FUNCTION transaction_test2() RETURNS int AS $$
query INSERT INTO test1 (a) VALUES (0)
commit
$$ LANGUAGE testpl;
CREATE FUNCTION transaction_test3() RETURNS int AS 'plan CALL transaction_test1()' LANGUAGE testpl;
CREATE FUNCTION transaction_test4() RETURNS int AS 'query DO LANGUAGE testpl $x$ commit $x$' LANGUAGE testpl;
CREATE PROCEDURE transaction_test5() AS 'plan CALL transaction_test1()' LANGUAGE testpl;
CREATE PROCEDURE transaction_test6() AS 'query CALL transaction_test1()' LANGUAGE testpl;
CREATE PROCEDURE transaction_subxact() AS 'subxact_commit' LANGUAGE testpl;
CREATE PROCEDURE transaction_chain() AS $$
rollback
query SET TRANSACTION ISOLATION LEVEL REPEATABLE READ
query INSERT INTO test1 VALUES (1, current_setting('transaction_isolation'))
commit and chain
query INSERT INTO test1 VALUES (2, current_setting('transaction_isolation'))
rollback and chain
query INSERT INTO test1 VALUES (3, current_setting('transaction_isolation'))
commit
query INSERT INTO test1 VALUES (4, current_setting('transaction_isolation'))
$$ LANGUAGE testpl;
CREATE PROCEDURE cursor_loop_commit() AS 'cursor_loop commit SELECT * FROM test2 ORDER BY x ;; INSERT INTO test1 (a) VALUES ($1)' LANGUAGE testpl;
CREATE PROCEDURE cursor_loop_error() AS 'cursor_loop commit SELECT * FROM test2 ORDER BY x ;; INSERT INTO test1 (a) VALUES (12/($1-2))' LANGUAGE testpl;
CREATE PROCEDURE cursor_loop_rollback() AS 'cursor_loop rollback SELECT * FROM test2 ORDER BY x ;; INSERT INTO test1 (a) VALUES ($1)' LANGUAGE testpl;
CREATE PROCEDURE cursor_loop_alternate() AS 'cursor_loop alternate SELECT * FROM test2 ORDER BY x ;; INSERT INTO test1 (a) VALUES ($1)' LANGUAGE testpl;
CREATE PROCEDURE cursor_loop_dml() AS 'cursor_loop commit UPDATE test2 SET x = x RETURNING x ;; SELECT $1' LANGUAGE testpl;

-- transition tables
CREATE TABLE tt_test (i int, v text);
CREATE FUNCTION tt_new() RETURNS trigger AS $$
show SELECT count(*) AS n, sum(i) AS s FROM newtab
show SELECT * FROM newtab ORDER BY i
$$ LANGUAGE testpl;
CREATE FUNCTION tt_old() RETURNS trigger AS $$
show SELECT count(*) AS n FROM oldtab
$$ LANGUAGE testpl;
CREATE FUNCTION tt_both() RETURNS trigger AS $$
show SELECT o.i AS oi, o.v AS ov, n.v AS nv FROM oldtab o JOIN newtab n ON o.i = n.i ORDER BY o.i
$$ LANGUAGE testpl;
CREATE FUNCTION tt_plan() RETURNS trigger AS $$
show_plan SELECT count(*) AS n FROM newtab
$$ LANGUAGE testpl;
CREATE FUNCTION tt_missing() RETURNS trigger AS $$
show SELECT count(*) FROM nosuchtab
$$ LANGUAGE testpl;

-- error context (Cx::push_error_context): the CONTEXT lines of notices
-- and errors from nested queries, as PL/pgSQL's
CREATE FUNCTION ctx_inner() RETURNS int AS $$ BEGIN RAISE NOTICE 'inner notice'; RETURN 1; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_inner_err() RETURNS int AS $$ BEGIN RAISE EXCEPTION 'inner error'; END $$ LANGUAGE plpgsql;
CREATE FUNCTION ctx_query() RETURNS int AS 'query SELECT ctx_inner()' LANGUAGE testpl;
CREATE FUNCTION ctx_plan() RETURNS int AS 'plan SELECT ctx_inner()' LANGUAGE testpl;
CREATE FUNCTION ctx_simple() RETURNS int AS 'simple ctx_inner()' LANGUAGE testpl;
CREATE FUNCTION ctx_nested() RETURNS int AS 'query SELECT ctx_query()' LANGUAGE testpl;
CREATE FUNCTION ctx_query_err() RETURNS int AS 'query SELECT ctx_inner_err()' LANGUAGE testpl;
CREATE FUNCTION ctx_own() RETURNS void AS $$
notice own notice
error own error
$$ LANGUAGE testpl;
CREATE FUNCTION ctx_ddl() RETURNS void AS 'query DROP TABLE IF EXISTS ctx_nosuch' LANGUAGE testpl;

-- a kept plan revalidated under its locks (testpl_replan)
CREATE TABLE replan_t (a int);
INSERT INTO replan_t VALUES (1);
CREATE FUNCTION replan_show() RETURNS void AS 'show_plan SELECT * FROM replan_t' LANGUAGE testpl;
