-- P1-133: CONVERSION DDL, DISCARD/LOAD/LISTEN/NOTIFY, SET TRANSACTION
-- SNAPSHOT errors, relation size functions, utility statements in SQL
-- function bodies.
CREATE SCHEMA cs1;
CREATE SCHEMA cs2;
CREATE CONVERSION cs1.c1 FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE CONVERSION cs1.c1 FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE DEFAULT CONVERSION cs1.d1 FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE DEFAULT CONVERSION cs1.d2 FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE CONVERSION cs1.c3 FOR 'NOPE' TO 'UTF8' FROM iso8859_1_to_utf8;
CREATE CONVERSION cs1.c3 FOR 'LATIN1' TO 'NOPE' FROM iso8859_1_to_utf8;
CREATE CONVERSION cs1.c3 FOR 'LATIN1' TO 'SQL_ASCII' FROM iso8859_1_to_utf8;
CREATE CONVERSION cs1.c3 FOR 'LATIN1' TO 'UTF8' FROM nosuchfn;
ALTER CONVERSION cs1.c1 RENAME TO d1;
ALTER CONVERSION cs1.c1 RENAME TO c9;
ALTER CONVERSION cs1.c9 SET SCHEMA cs2;
ALTER CONVERSION cs2.c9 OWNER TO CURRENT_USER;
ALTER CONVERSION cs2.nonex RENAME TO x;
SELECT conname, connamespace::regnamespace, condefault, conforencoding, contoencoding, conproc
  FROM pg_conversion WHERE connamespace::regnamespace::text LIKE 'cs%' ORDER BY 1;
SELECT pg_describe_object(classid, objid, 0), refclassid::regclass FROM pg_depend
  WHERE classid = 'pg_conversion'::regclass AND objid IN (SELECT oid FROM pg_conversion WHERE conname = 'c9');
DROP CONVERSION cs1.d1, cs1.nonex;
DROP CONVERSION IF EXISTS cs1.nonex, nosch.x;
DROP SCHEMA cs2 CASCADE;
DROP SCHEMA cs1 CASCADE;
-- session commands
SET plpgsql.extra_foo_warnings = true;
LOAD 'plpgsql';
SET plpgsql.extra_foo_warnings = true;
SHOW plpgsql.extra_foo_warnings;
LOAD 'nosuchlib';
CREATE TEMP TABLE reset_test (data text) ON COMMIT DELETE ROWS;
SELECT relname FROM pg_class WHERE relname = 'reset_test';
DISCARD TEMP;
SELECT relname FROM pg_class WHERE relname = 'reset_test';
DISCARD PLANS;
DECLARE foo CURSOR WITH HOLD FOR SELECT 1;
PREPARE foo AS SELECT 1;
SET vacuum_cost_delay = 13;
CREATE TEMP TABLE tmp_foo (data text) ON COMMIT DELETE ROWS;
DISCARD ALL;
SELECT name FROM pg_prepared_statements;
SELECT count(*) FROM pg_cursors WHERE name = 'foo';
SHOW vacuum_cost_delay;
SELECT relname FROM pg_class WHERE relname = 'tmp_foo';
BEGIN;
DISCARD ALL;
ROLLBACK;
NOTIFY notify_a;
NOTIFY notify_a, 'payload';
LISTEN notify_a;
UNLISTEN notify_a;
UNLISTEN *;
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET TRANSACTION SNAPSHOT 'Incorrect Identifier';
ROLLBACK;
BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET TRANSACTION SNAPSHOT 'FFF-FFF-F';
ROLLBACK;
BEGIN;
SET TRANSACTION SNAPSHOT 'FFF-FFF-F';
ROLLBACK;
-- relation sizes
CREATE TABLE sz (a int, b text);
SELECT pg_relation_size('sz') = 0, pg_relation_size('sz', 'fsm'), pg_relation_size('sz', 'vm');
INSERT INTO sz SELECT i, repeat('x', 100) FROM generate_series(1, 1000) i;
SELECT pg_relation_size('sz') > 0, pg_relation_size('sz') % 8192, pg_relation_size('sz', 'main') = pg_relation_size('sz');
SELECT pg_table_size('sz') >= pg_relation_size('sz'), pg_indexes_size('sz'), pg_total_relation_size('sz') = pg_table_size('sz');
SELECT pg_relation_size('sz', 'bogus');
SELECT pg_relation_size(0), pg_table_size(0), pg_indexes_size(0), pg_total_relation_size(0), pg_relation_filenode(0), pg_relation_filepath(0);
SELECT pg_relation_filenode('sz') = relfilenode FROM pg_class WHERE relname = 'sz';
SELECT pg_relation_filepath('sz') ~ '^base/[0-9]+/[0-9]+$';
SELECT pg_relation_filepath('pg_class'), pg_relation_filenode('pg_class') = 1259;
SELECT pg_filenode_relation(0, pg_relation_filenode('sz'))::regclass, pg_filenode_relation(0, pg_relation_filenode('pg_class'))::regclass;
SELECT pg_filenode_relation(0, 0);
CREATE VIEW sz_v AS SELECT 1;
SELECT pg_relation_size('sz_v'), pg_relation_filenode('sz_v'), pg_relation_filepath('sz_v');
CREATE TEMP TABLE sz_t (a int);
INSERT INTO sz_t VALUES (1);
SELECT pg_relation_filepath('sz_t') ~ '^base/[0-9]+/t[0-9]+_[0-9]+$', pg_relation_size('sz_t');
-- utility statements in SQL functions
SET check_function_bodies TO off;
CREATE FUNCTION create_and_insert() RETURNS VOID LANGUAGE sql AS $$
  create table ddl_test (f1 int);
  insert into ddl_test values (1.2);
$$;
SELECT create_and_insert();
TABLE ddl_test;
CREATE FUNCTION alter_and_insert() RETURNS VOID LANGUAGE sql AS $$
  alter table ddl_test alter column f1 type numeric;
  insert into ddl_test values (1.2);
$$;
SELECT alter_and_insert();
TABLE ddl_test;
RESET check_function_bodies;
CREATE TABLE cp_test (a int, b text);
CREATE PROCEDURE ptest1(x text) LANGUAGE SQL AS $$ INSERT INTO cp_test VALUES (1, x) $$;
CREATE PROCEDURE ptest3(y text) LANGUAGE SQL AS $$ CALL ptest1(y); CALL ptest1($1); $$;
CALL ptest3('b');
SELECT * FROM cp_test;
CREATE FUNCTION make_table() RETURNS VOID AS $$ CREATE TABLE created_table AS SELECT * FROM cp_test; $$ LANGUAGE SQL;
SELECT make_table();
SELECT * FROM created_table;
CREATE FUNCTION do_analyze() RETURNS VOID VOLATILE LANGUAGE SQL AS 'ANALYZE pg_am';
SELECT do_analyze();
CREATE FUNCTION stable_ddl() RETURNS void STABLE LANGUAGE SQL AS 'CREATE TABLE zz(a int)';
SELECT stable_ddl();
CREATE FUNCTION decl() RETURNS void LANGUAGE SQL AS 'DECLARE c CURSOR WITH HOLD FOR SELECT 1; SELECT 1';
SELECT decl();
FETCH ALL FROM c;
CLOSE c;
CREATE TYPE rta_type AS (b bytea);
CREATE FUNCTION rta_func(x anyelement) RETURNS text LANGUAGE sql AS $$
  ALTER TYPE rta_type ALTER ATTRIBUTE b TYPE text;
  SELECT x::text;
$$;
SELECT rta_func('(\\x4649584d45)'::rta_type);
