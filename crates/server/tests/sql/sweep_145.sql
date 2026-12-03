-- generic ALTER FUNCTION/AGGREGATE OWNER TO / RENAME / SET SCHEMA (alter.c)
CREATE USER sw145_u3;
CREATE USER sw145_u2;
CREATE USER sw145_u1 IN ROLE sw145_u3;
CREATE SCHEMA sw145_n1;
CREATE SCHEMA sw145_n2;
GRANT ALL ON SCHEMA sw145_n1, sw145_n2 TO public;
SET search_path = sw145_n1, public;
SET SESSION AUTHORIZATION sw145_u1;
CREATE FUNCTION f1(int) RETURNS int LANGUAGE sql AS 'SELECT $1 + 1';
CREATE FUNCTION f2(int) RETURNS int LANGUAGE sql AS 'SELECT $1 - 1';
CREATE AGGREGATE a1 (sfunc1 = int4pl, basetype = int4, stype1 = int4, initcond = 0);
ALTER FUNCTION f1(int) RENAME TO f2;
ALTER FUNCTION f2(int) OWNER TO sw145_u2;
ALTER FUNCTION f2(int) OWNER TO sw145_u3;
ALTER FUNCTION f2(int) SET SCHEMA sw145_n1;
ALTER FUNCTION f2(int) SET SCHEMA sw145_n2;
ALTER AGGREGATE a1(int) OWNER TO sw145_u2;
SET SESSION AUTHORIZATION sw145_u2;
CREATE FUNCTION f2(int) RETURNS int LANGUAGE sql AS 'SELECT $1 - 2';
ALTER FUNCTION f1(int) RENAME TO f9;
ALTER FUNCTION f1(int) OWNER TO sw145_u2;
ALTER FUNCTION f1(int) SET SCHEMA sw145_n2;
ALTER AGGREGATE a1(int) RENAME TO a9;
ALTER FUNCTION f2(int) OWNER TO sw145_u3;
ALTER FUNCTION f2(int) SET SCHEMA sw145_n2;
RESET SESSION AUTHORIZATION;
DROP SCHEMA sw145_n1 CASCADE;
DROP SCHEMA sw145_n2 CASCADE;
RESET search_path;
DROP USER sw145_u1, sw145_u2, sw145_u3;

-- COPY FREEZE after TRUNCATE in a subtransaction; whole-row CHECK name
CREATE TABLE sw145_vis (a text);
BEGIN;
TRUNCATE sw145_vis;
COPY sw145_vis FROM stdin CSV FREEZE;
a2
\.
SAVEPOINT s1;
TRUNCATE sw145_vis;
COPY sw145_vis FROM stdin CSV FREEZE;
d2
e
\.
SELECT * FROM sw145_vis;
COMMIT;
BEGIN;
SAVEPOINT s1;
COPY sw145_vis FROM stdin CSV FREEZE;
z
\.
ROLLBACK;
DROP TABLE sw145_vis;
CREATE TABLE sw145_chk (f1 int);
CREATE FUNCTION sw145_chkf(sw145_chk) RETURNS bool AS 'select $1.f1 > 0' LANGUAGE sql IMMUTABLE;
ALTER TABLE sw145_chk ADD CHECK (sw145_chkf(sw145_chk.*));
ALTER TABLE sw145_chk ADD CHECK (f1 > 0 AND f1 < 10);
SELECT conname FROM pg_constraint WHERE conrelid = 'sw145_chk'::regclass ORDER BY 1;
DROP TABLE sw145_chk;
DROP FUNCTION sw145_chkf(sw145_chk);

-- composite domains: SQL function result, CHECK errors are not soft
CREATE TYPE sw145_comp AS (r float8, i float8);
CREATE DOMAIN sw145_dcomp AS sw145_comp CHECK ((VALUE).r > (VALUE).i);
CREATE FUNCTION sw145_mk(r float8, i float8) RETURNS sw145_dcomp AS 'select row(r, i)' LANGUAGE sql;
SELECT sw145_mk(2,1);
SELECT sw145_mk(1,2);
SELECT * FROM sw145_mk(2,1) m;
SELECT m::text, m IS NOT NULL FROM sw145_mk(2,1) m;
CREATE DOMAIN sw145_weird AS float8 CHECK ((1 / VALUE) < 10);
SELECT * FROM pg_input_error_info('0.01', 'sw145_weird');
SELECT * FROM pg_input_error_info('0', 'sw145_weird');
SELECT * FROM pg_input_error_info('junk', 'sw145_weird');
DROP FUNCTION sw145_mk(float8, float8);
DROP DOMAIN sw145_dcomp;
DROP DOMAIN sw145_weird;
DROP TYPE sw145_comp;
