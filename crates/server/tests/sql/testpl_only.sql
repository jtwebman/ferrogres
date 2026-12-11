-- testpl cases with no stock counterpart (CONTEXT lines, DO, the
-- validator, transforms, session state), after testpl_setup.sql; the
-- expected replies are testpl_only.out. Ported from src/pl/plpython/sql
-- and src/pl/plperl/sql.
\set VERBOSITY verbose

-- plpython_do
DO $$ notice This is testpl. $$ LANGUAGE testpl;
DO $$
query CREATE TABLE do_tbl AS SELECT 1 AS a
notice made do_tbl
$$ LANGUAGE testpl;
SELECT * FROM do_tbl;
DO $$ error oops $$ LANGUAGE testpl;
DO $$ query SELECT nosuchcol $$ LANGUAGE testpl;

-- the validator (plpython_error's syntax errors at CREATE FUNCTION)
CREATE FUNCTION bad_body() RETURNS int AS 'nosuchcommand 1' LANGUAGE testpl;
SET check_function_bodies = off;
CREATE FUNCTION bad_body() RETURNS int AS 'nosuchcommand 1' LANGUAGE testpl;
RESET check_function_bodies;
SELECT bad_body();

-- plpython_error / plpython_ereport: CONTEXT lines, error fields
SELECT nested_error_1();
SELECT raise_full('stop on error', 'some detail', 'some hint', 'XX987');
SELECT raise_full('only a message');
CREATE FUNCTION elog_test() RETURNS void AS $$
elog info info message
elog notice notice message
elog warning warning message
elog error error message
$$ LANGUAGE testpl;
SELECT elog_test();
CREATE FUNCTION spi_syntax() RETURNS void AS 'query SELECT * FRO users' LANGUAGE testpl;
SELECT spi_syntax();
CREATE FUNCTION catch(q text) RETURNS text AS 'catch INSERT INTO subtransaction_tbl VALUES (1/0)' LANGUAGE testpl;
SELECT catch(NULL);
SELECT * FROM subtransaction_tbl;

-- plpython_subtransaction: misuse
CREATE FUNCTION subtransaction_enter_without_exit() RETURNS void AS 'subxact_unclosed' LANGUAGE testpl;
SELECT subtransaction_enter_without_exit();
SELECT * FROM subtransaction_tbl;
CREATE FUNCTION subtransaction_wrong_order() RETURNS void AS 'subxact_wrong_order' LANGUAGE testpl;
SELECT subtransaction_wrong_order();
SELECT 1 AS test;

-- plpython_spi: result metadata
CREATE FUNCTION result_meta() RETURNS int AS 'result_meta SELECT fname, userid, userid::numeric(5,2) AS n FROM users WHERE lname = ''doe''' LANGUAGE testpl;
SELECT result_meta();
CREATE FUNCTION result_meta_dml() RETURNS int AS 'result_meta UPDATE users SET username = username WHERE lname = ''doe''' LANGUAGE testpl;
SELECT result_meta_dml();
-- a stable function's queries are read-only
CREATE FUNCTION stable_write() RETURNS void STABLE AS 'query INSERT INTO subtransaction_tbl VALUES (1)' LANGUAGE testpl;
SELECT stable_write();
-- plans are kept for the session: prepared once per function and line
CREATE FUNCTION prepares() RETURNS int AS 'prepares' LANGUAGE testpl;
SELECT spi_prepared_plan_test_one('doe'), spi_prepared_plan_test_one('smith');
SELECT prepares();
SELECT spi_prepared_plan_test_one('doe');
SELECT prepares();

-- plpython_global: per-session state
CREATE FUNCTION gd_set(k text, v text) RETURNS void AS 'gd_set' LANGUAGE testpl;
CREATE FUNCTION gd_get(k text) RETURNS text AS 'gd_get' LANGUAGE testpl;
CREATE FUNCTION sd_calls() RETURNS int AS 'sd_calls' LANGUAGE testpl;
CREATE FUNCTION sd_calls2() RETURNS int AS 'sd_calls' LANGUAGE testpl;
SELECT gd_set('a', 'one'), gd_get('a'), gd_get('b');
SELECT sd_calls(), sd_calls(), sd_calls2();
\c
SELECT gd_get('a'), sd_calls();

-- bool_plperl: TRANSFORM FOR TYPE bool
CREATE FUNCTION testpl_from_bool(internal) RETURNS internal IMMUTABLE STRICT AS '$libdir/testpl' LANGUAGE C;
CREATE FUNCTION testpl_to_bool(internal) RETURNS bool IMMUTABLE STRICT AS '$libdir/testpl' LANGUAGE C;
CREATE TRANSFORM FOR bool LANGUAGE testpl (FROM SQL WITH FUNCTION testpl_from_bool(internal), TO SQL WITH FUNCTION testpl_to_bool(internal));
CREATE FUNCTION show_args(a bool, b bool, c int) RETURNS void TRANSFORM FOR TYPE bool AS 'show_args' LANGUAGE testpl;
CREATE FUNCTION show_args_plain(a bool, c int) RETURNS void AS 'show_args' LANGUAGE testpl;
SELECT show_args(true, NULL, 3);
SELECT show_args_plain(true, 3);
CREATE FUNCTION ret_bool() RETURNS bool TRANSFORM FOR TYPE bool AS 'ret_bool' LANGUAGE testpl;
CREATE FUNCTION ret_bool_plain() RETURNS bool AS 'ret_bool' LANGUAGE testpl;
SELECT ret_bool(), ret_bool_plain();
CREATE FUNCTION missing_transform(a int) RETURNS void TRANSFORM FOR TYPE int AS 'show_args' LANGUAGE testpl;
SELECT show_args(true, false, 1);
DROP TRANSFORM FOR bool LANGUAGE testpl;
DROP TRANSFORM FOR bool LANGUAGE testpl CASCADE;
SELECT show_args_plain(false, 1);

-- a language without INLINE: no DO
CREATE LANGUAGE testpl2 HANDLER testpl_call_handler;
DO $$ notice x $$ LANGUAGE testpl2;
CREATE FUNCTION no_validator() RETURNS int AS 'nosuchcommand' LANGUAGE testpl2;
SELECT no_validator();

-- ext Cx::prepare_with: a resolver's variables (testpl's Args) and what
-- the plan is
CREATE TABLE rsv (x int, y text);
INSERT INTO rsv VALUES (1, 'one'), (2, 'two'), (3, 'three');
CREATE FUNCTION rsv_get(y text, n int) RETURNS SETOF int
AS 'resolve SELECT x FROM rsv WHERE rsv.y = arg.y OR x = $2' LANGUAGE testpl;
SELECT * FROM rsv_get('one', 3);
CREATE FUNCTION rsv_pre(y text) RETURNS text
AS 'resolve SELECT arg.y FROM rsv AS arg LIMIT 1' LANGUAGE testpl;
SELECT rsv_pre('the variable');
SELECT * FROM rsv_get('two', 0);
-- the kept plan is planned again (with the resolver) on the new table
DROP TABLE rsv;
CREATE TABLE rsv (y text, x int);
INSERT INTO rsv VALUES ('two', 20);
SELECT * FROM rsv_get('two', 0);
CREATE FUNCTION rsv_post(n int) RETURNS int AS 'resolve SELECT n + 1' LANGUAGE testpl;
SELECT rsv_post(41);
CREATE FUNCTION rsv_ambiguous(y text) RETURNS text
AS 'resolve SELECT y FROM rsv' LANGUAGE testpl;
SELECT rsv_ambiguous('a');
CREATE FUNCTION rsv_noparam(n int) RETURNS int AS 'resolve SELECT $2' LANGUAGE testpl;
SELECT rsv_noparam(1);
CREATE FUNCTION rsv_expr(n int) RETURNS int AS 'resolve_expr n * 10' LANGUAGE testpl;
SELECT rsv_expr(4);
CREATE FUNCTION rsv_expr_err(n int) RETURNS int AS 'resolve_expr n / 0' LANGUAGE testpl;
SELECT rsv_expr_err(4);
CREATE PROCEDURE rsv_proc(INOUT a int, b int, OUT c text)
LANGUAGE sql AS $$ SELECT a + b, 'x' $$;
CREATE FUNCTION rsv_describe(y text, n int) RETURNS void AS $$
describe SELECT n + 1 AS v
describe SELECT x FROM rsv WHERE x = n
describe SELECT * FROM tt
describe INSERT INTO rsv VALUES (n, y) RETURNING x, rsv.y
describe UPDATE rsv SET x = n
describe COMMIT
describe CREATE TABLE rsv2 (a int)
describe EXPLAIN SELECT 1
describe CALL rsv_proc(n, 1, NULL)
$$ LANGUAGE testpl;
SELECT rsv_describe('a', 1);

-- ext::lang execution: parameters fetched by id (only those used)
CREATE FUNCTION fetch3(a int, b int, c int) RETURNS int
AS 'resolve_fetch SELECT c * 10 + a' LANGUAGE testpl;
SELECT fetch3(1, 2, 3);
-- a simple expression (Cx::eval_simple), cast to the result type
CREATE FUNCTION simple_add(n int, m int) RETURNS bigint AS 'simple n + m' LANGUAGE testpl;
SELECT simple_add(40, 2), simple_add(NULL, 1);
CREATE FUNCTION simple_div(n int) RETURNS int AS 'simple 10 / n' LANGUAGE testpl;
SELECT simple_div(0);
CREATE FUNCTION simple_const() RETURNS int AS 'simple 1 / 0' LANGUAGE testpl;
SELECT simple_const();
CREATE FUNCTION simple_not(n int) RETURNS int AS 'simple n FROM rsv' LANGUAGE testpl;
SELECT simple_not(1);
SELECT count(simple_add(i, 1)) FROM generate_series(1, 1000) i;
-- Cx::cast: assignment rules, typmods, errors as stock's
CREATE FUNCTION cast_int(v text) RETURNS int AS 'cast' LANGUAGE testpl;
SELECT cast_int('42'), cast_int(NULL);
SELECT cast_int('4x2');
CREATE FUNCTION cast_num(v text, typmod int) RETURNS numeric AS 'cast' LANGUAGE testpl;
SELECT cast_num('3.14159', ((5 << 16) | 2) + 4);
SELECT cast_num('12345.6', ((5 << 16) | 2) + 4);
CREATE FUNCTION cast_vc(v text, typmod int) RETURNS varchar AS 'cast' LANGUAGE testpl;
SELECT cast_vc('abc', 7), cast_vc('abc   ', 7);
SELECT cast_vc('abcdef', 7);
CREATE DOMAIN nn_int AS int NOT NULL;
CREATE FUNCTION cast_nn(v text) RETURNS nn_int AS 'cast' LANGUAGE testpl;
SELECT cast_nn('7');
SELECT cast_nn(NULL);
-- Cx::execute_oneshot: each statement planned after the one before ran
CREATE FUNCTION exec_dyn(v int) RETURNS bigint AS $$
execute CREATE TABLE os (a int); INSERT INTO os VALUES ($1), ($1 + 1); SELECT sum(a) FROM os
$$ LANGUAGE testpl;
SELECT exec_dyn(20);
DROP TABLE os;
DO $$ execute SELECT 1; COMMIT $$ LANGUAGE testpl;
DO $$ execute SELECT nosuch $$ LANGUAGE testpl;
-- cursors: named, scrollable, each direction, MOVE, exists, close
DO $$
cursor_named c1 scroll SELECT * FROM generate_series(1, 10)
cursor_exists c1
cursor_fetch c1 next
cursor_fetch c1 next
cursor_fetch c1 prior
cursor_fetch c1 first
cursor_fetch c1 last
cursor_fetch c1 absolute 3
cursor_fetch c1 absolute -2
cursor_fetch c1 relative -3
cursor_fetch c1 relative 0
cursor_fetch c1 forward 2
cursor_fetch c1 backward 2
cursor_fetch c1 forward all
cursor_fetch c1 backward all
cursor_move c1 forward 4
cursor_move c1 forward all
cursor_move c1 backward 3
cursor_fetch c1 next
cursor_close c1
cursor_exists c1
$$ LANGUAGE testpl;
-- NO SCROLL: forward only; a name in use
DO $$
cursor_named c2 noscroll SELECT * FROM generate_series(1, 3)
cursor_fetch c2 next
cursor_fetch c2 prior
$$ LANGUAGE testpl;
DO $$
cursor_named c3 default SELECT 1
cursor_named c3 default SELECT 2
$$ LANGUAGE testpl;
-- an unnamed one (a refcursor's portal), read from SQL
BEGIN;
CREATE FUNCTION cursor_auto(n int) RETURNS text AS 'cursor_named - default SELECT g FROM generate_series(1, $1) g' LANGUAGE testpl;
SELECT cursor_auto(3) ~ '^<unnamed portal \d+>$' AS auto_named;
SELECT name, is_scrollable FROM pg_cursors WHERE name LIKE '<unnamed%';
ROLLBACK;

-- compile-time lookups: type names, %TYPE, %ROWTYPE, a composite's
-- columns (a dropped one too), format_procedure
CREATE TYPE lookup_row AS (a int, b text COLLATE "C", c varchar(5));
ALTER TYPE lookup_row DROP ATTRIBUTE a;
CREATE TYPE lookup_shell;
DO $$
type varchar(10)
type int4[]
type double precision
type lookup_row
type public.named_pair[]
coltype users.fname
coltype public.users.userid
rowtype users
rowtype public.named_pair
$$ LANGUAGE testpl;
CREATE FUNCTION lookup_sig(a int, b text[]) RETURNS void AS 'signature' LANGUAGE testpl;
SELECT lookup_sig(1, NULL);
-- lookups, records and output see the DDL the call ran before them (the
-- validator, with check_function_bodies, the catalogs it was called with)
SET check_function_bodies = off;
CREATE FUNCTION ddl_then_use() RETURNS text AS $$
query CREATE TYPE ddl_pair AS (x int, y text)
type ddl_pair
query CREATE TABLE ddl_tab (p ddl_pair, n int)
rowtype ddl_tab
coltype ddl_tab.p
query ALTER TYPE ddl_pair ADD ATTRIBUTE z numeric(4,1)
record SELECT ROW(1, 'one', 2.5)::ddl_pair
$$ LANGUAGE testpl;
RESET check_function_bodies;
SELECT ddl_then_use();
-- in a DO block too
DO $$
query CREATE TYPE ddl_pair2 AS (x int)
record SELECT ROW(5)::ddl_pair2
$$ LANGUAGE testpl;
-- a statement it ran rolled back with a subtransaction: no longer seen
CREATE FUNCTION ddl_rolled_back() RETURNS void AS 'subxact_ddl' LANGUAGE testpl;
SELECT ddl_rolled_back();
-- errors at CREATE FUNCTION and DO point into the statement, as stock's
-- PL/pgSQL errors do (CREATE FUNCTION f() RETURNS int AS $$declare x
-- nosuchtype; ...: "nosuchtype" is where the caret is here)
CREATE FUNCTION bad_type() RETURNS int AS $$type      nosuchtype$$ LANGUAGE testpl;
CREATE FUNCTION bad_type() RETURNS int AS $$
notice ok
type varchar(
$$ LANGUAGE testpl;
CREATE FUNCTION bad_type() RETURNS int AS 'notice ''quoted''
  type nosuchtype' LANGUAGE testpl;
DO $$ type lookup_shell $$ LANGUAGE testpl;
DO $$ coltype users.nosuchcol $$ LANGUAGE testpl;
DO $$ rowtype nosuchtable $$ LANGUAGE testpl;
DO $$ rowtype nosuchschema.t $$ LANGUAGE testpl;
DO $$ rowtype a.b.c.d $$ LANGUAGE testpl;
DO $$
notice ok
nosuchcommand
$$ LANGUAGE testpl;

-- transaction control in DO: outside a transaction block only
TRUNCATE test1;
DO $$
query INSERT INTO test1 (a) VALUES (10)
commit
query INSERT INTO test1 (a) VALUES (11)
rollback
$$ LANGUAGE testpl;
SELECT * FROM test1;
BEGIN;
DO $$ commit $$ LANGUAGE testpl;
ROLLBACK;
-- records keep the descriptor they were made with (expanded records):
-- anonymous_record, records_compatible, deform_like
CREATE TYPE kept_pair AS (x int, y text);
DO $$ kept_record kept_pair $$ LANGUAGE testpl;
