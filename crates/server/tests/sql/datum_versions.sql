-- P1-231: composite datums formed before an ALTER of their row type, read
-- after it (attribute versions, README.attver.md).
CREATE FUNCTION dv_exec(cmd text) RETURNS void LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE cmd;
END;
$$;

-- A cached plan survives an ALTER of a type it doesn't scan
CREATE TABLE dv_tab (a int, b bytea);
-- (read by the cast to text: stock reports output errors after RowDescription)
PREPARE dv_const AS SELECT ('(1,\\x4649584d45)'::dv_tab)::text;
PREPARE dv_field AS
  SELECT (r).b FROM (VALUES ('(1,\\x4649584d45)'::dv_tab),
                            ('(2,\\x464958544f4f)'::dv_tab)) v(r);
EXECUTE dv_const;
EXECUTE dv_field;
ALTER TABLE dv_tab ALTER COLUMN b TYPE bytea;
EXECUTE dv_const;
EXECUTE dv_field;
ALTER TABLE dv_tab ALTER COLUMN b TYPE text;
EXECUTE dv_const;
EXECUTE dv_field;
-- composite_type_mismatch
SET composite_type_mismatch = warn;
EXECUTE dv_const;
SET composite_type_mismatch = disabled;
EXECUTE dv_const;
RESET composite_type_mismatch;
DEALLOCATE dv_const;
DEALLOCATE dv_field;
-- a plan over the table itself is made again
INSERT INTO dv_tab VALUES (7, 'x');
PREPARE dv_scan AS SELECT a FROM dv_tab;
EXECUTE dv_scan;
ALTER TABLE dv_tab DROP COLUMN b;
EXECUTE dv_scan;
DEALLOCATE dv_scan;
DROP TABLE dv_tab;

-- ALTER by a function while the query calling it runs
CREATE TABLE dv_tab (a int, b bytea);
SELECT '(1,\\x4649584d45)'::dv_tab,
       dv_exec('ALTER TABLE dv_tab ALTER COLUMN b TYPE text'),
       '(2,\\x464958544f4f)'::dv_tab;
DROP TABLE dv_tab;

-- P1-374: json_populate_record keeps the row type of its first call (fn_extra),
-- so an ALTER by a later row's argument makes record_out fail; an ALTER
-- before the first call is seen
CREATE TYPE dv_type AS (b bytea);
CREATE FUNCTION dv_json(n int, alter_at int) RETURNS json LANGUAGE plpgsql AS $$
BEGIN
  IF n = alter_at THEN
    ALTER TYPE dv_type ALTER ATTRIBUTE b TYPE text;
  END IF;
  RETURN '{"b": "\\x4649584d45"}'::json;
END;
$$;
BEGIN;
SELECT n, json_populate_record(NULL::dv_type, dv_json(n, 2))::text FROM generate_series(1, 2) g(n);
ROLLBACK;
BEGIN;
SELECT n, json_populate_record(NULL::dv_type, dv_json(n, 1))::text FROM generate_series(1, 2) g(n);
ROLLBACK;
DROP FUNCTION dv_json(int, int);
DROP TYPE dv_type;

-- PL/pgSQL variables keep the descriptor of their first value
CREATE TYPE dv_type AS (a bytea, b bytea);
DO $$
DECLARE
  r dv_type;
BEGIN
  r := ROW('\x4649584d45', '\x464958544f4f');
  RAISE NOTICE 'before alter: %', r;
  ALTER TYPE dv_type ALTER ATTRIBUTE a TYPE text;
  RAISE NOTICE 'after alter: %', r;
END;
$$;
DROP TYPE dv_type;

CREATE TABLE dv_tab (a int, b bytea);
INSERT INTO dv_tab VALUES (1, '\x4649584d45');
DO $$
DECLARE
  r dv_tab;
BEGIN
  r := dv_tab FROM dv_tab;
  RAISE NOTICE 'r before: %', r;
  ALTER TABLE dv_tab ALTER COLUMN b TYPE text;
  r := dv_tab FROM dv_tab;
  RAISE NOTICE 'r after: %', r;
END;
$$;
DROP TABLE dv_tab;

CREATE TYPE dv_type AS (b text);
DO $$
DECLARE
  r1 dv_type;
  r2 dv_type;
BEGIN
  r2 := ROW('old')::dv_type;
  ALTER TYPE dv_type ALTER ATTRIBUTE b TYPE bytea;
  r1 := ROW('\x4649584d45')::dv_type;
  r2 := r1;
  RAISE NOTICE 'r2.b: %', r2.b;
END;
$$;
-- unchanged layouts assign fine
DO $$
DECLARE
  r1 dv_type;
  r2 dv_type;
BEGIN
  r2 := ROW('\x00')::dv_type;
  r1 := ROW('\x4649584d45')::dv_type;
  r2 := r1;
  RAISE NOTICE 'r2.b: %', r2.b;
END;
$$;
DROP TYPE dv_type;

-- A variable returned after the ALTER
CREATE TYPE dv_type AS (b bytea);
CREATE FUNCTION dv_func() RETURNS dv_type LANGUAGE plpgsql AS $$
DECLARE
  r dv_type;
BEGIN
  SELECT '\x4649584d45'::bytea INTO r.b;
  ALTER TYPE dv_type ALTER ATTRIBUTE b TYPE text;
  RETURN r;
END;
$$;
SELECT r FROM (SELECT dv_func() AS r OFFSET 0) s;
DROP FUNCTION dv_func();
DROP TYPE dv_type;

-- RETURN of a row expression is read at function exit
CREATE TYPE dv_src AS (a int, b bytea);
CREATE TYPE dv_dst AS (a int, b bytea);
CREATE FUNCTION dv_func() RETURNS dv_dst LANGUAGE plpgsql AS $$
BEGIN
  RETURN ROW(1, '\x4649584d45'::bytea)::dv_src;
END;
$$;
SELECT dv_func();
ALTER TYPE dv_src ALTER ATTRIBUTE b TYPE text;
ALTER TYPE dv_dst ALTER ATTRIBUTE b TYPE text;
SELECT dv_func();
DROP FUNCTION dv_func();
DROP TYPE dv_src, dv_dst;

-- A trigger assigning NEW's char(n) fields and returning NEW (P1-237)
CREATE TABLE dv_slot (slotname char(20), slotno int);
CREATE FUNCTION dv_slot_biu() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  new.slotname := 'HS.' || new.slotno::text;
  RETURN new;
END;
$$;
CREATE TRIGGER dv_slot_biu BEFORE INSERT ON dv_slot
  FOR EACH ROW EXECUTE FUNCTION dv_slot_biu();
INSERT INTO dv_slot VALUES ('x', 7);
SELECT * FROM dv_slot;
DROP TABLE dv_slot;
DROP FUNCTION dv_slot_biu();

-- A field of a polymorphic SQL function's result row (P1-237)
CREATE FUNCTION dv_poly(a int, b int DEFAULT 1, c text DEFAULT 'foo') RETURNS int
  LANGUAGE SQL AS 'SELECT $1';
SELECT routine_name, ordinal_position, parameter_name, parameter_default
  FROM information_schema.parameters
  JOIN information_schema.routines USING (specific_schema, specific_name)
  WHERE routine_name = 'dv_poly'
  ORDER BY 1, 2;
DROP FUNCTION dv_poly(int, int, text);
DROP FUNCTION dv_exec(text);
-- P1-238: polymorphic OUT columns of a SQL SRF resolve from the arguments
CREATE FUNCTION dv_pf(anyelement, OUT a anyelement, OUT b int) RETURNS SETOF record
  LANGUAGE sql AS 'select $1, 1 union all select $1, 2';
SELECT dv_pf(5);
SELECT (dv_pf('x'::text)).a, (dv_pf('x'::text)).b;
SELECT pg_typeof((dv_pf(5::int8)).a);
SELECT * FROM dv_pf(1.5::numeric);
SELECT information_schema._pg_expandarray(ARRAY[5::oid,6]);
SELECT (information_schema._pg_expandarray(ARRAY[5::oid,6])).x;
SELECT * FROM information_schema._pg_expandarray(ARRAY['a','b']);
DROP FUNCTION dv_pf(anyelement);
