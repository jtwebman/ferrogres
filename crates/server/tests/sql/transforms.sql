-- P1-163: CREATE [OR REPLACE] TRANSFORM, DROP TRANSFORM, CREATE FUNCTION
-- ... TRANSFORM FOR TYPE (pg_transform, pg_proc.protrftypes, dependencies).
CREATE TRANSFORM FOR int LANGUAGE sql (
    FROM SQL WITH FUNCTION prsd_lextype(internal),
    TO SQL WITH FUNCTION int4recv(internal));
SELECT trftype::regtype, trflang::reglanguage, trffromsql::regprocedure, trftosql::regprocedure
FROM pg_transform ORDER BY 1;
SELECT pg_describe_object('pg_transform'::regclass, oid, 0) FROM pg_transform;
SELECT (pg_identify_object('pg_transform'::regclass, oid, 0)).* FROM pg_transform;
SELECT pg_identify_object_as_address('pg_transform'::regclass, oid, 0) FROM pg_transform;
SELECT pg_get_object_address('transform', '{int}', '{sql}') = (SELECT row('pg_transform'::regclass::oid, oid, 0::int4) FROM pg_transform);

-- dependencies
SELECT refclassid::regclass, deptype FROM pg_depend
WHERE classid = 'pg_transform'::regclass ORDER BY 1, refobjid;

-- errors
CREATE TRANSFORM FOR int LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE OR REPLACE TRANSFORM FOR int LANGUAGE nonesuch (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE TRANSFORM FOR anyelement LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE DOMAIN trf_dom AS int;
CREATE TRANSFORM FOR trf_dom LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION int4recv(internal));
CREATE TRANSFORM FOR text LANGUAGE sql (TO SQL WITH FUNCTION int4recv(internal));
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION prsd_nexttoken(internal, internal, internal));
CREATE FUNCTION trf_vol(internal) RETURNS internal LANGUAGE internal AS 'prsd_lextype';
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION trf_vol(internal));
CREATE FUNCTION trf_imm(internal) RETURNS internal LANGUAGE internal AS 'prsd_lextype' IMMUTABLE;
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION trf_imm(internal));
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION trf_imm(internal), FROM SQL WITH FUNCTION trf_imm(internal));
SELECT count(*) FROM pg_transform;

-- replace
CREATE OR REPLACE TRANSFORM FOR int LANGUAGE sql (
    FROM SQL WITH FUNCTION trf_imm(internal),
    TO SQL WITH FUNCTION int4recv(internal));
SELECT trftype::regtype, trffromsql::regprocedure, trftosql::regprocedure FROM pg_transform;
SELECT count(*) FROM pg_depend d JOIN pg_proc p ON p.oid = d.refobjid
WHERE d.classid = 'pg_transform'::regclass AND d.refclassid = 'pg_proc'::regclass
  AND p.proname IN ('trf_imm', 'int4recv', 'prsd_lextype');
COMMENT ON TRANSFORM FOR int LANGUAGE sql IS 'a transform';
SELECT obj_description(oid, 'pg_transform') FROM pg_transform;
COMMENT ON TRANSFORM FOR text LANGUAGE sql IS 'none';

-- functions using it
CREATE FUNCTION trf_f1(int) RETURNS int LANGUAGE sql AS 'select $1 + 1' TRANSFORM FOR TYPE int;
CREATE FUNCTION trf_f2(int[]) RETURNS int LANGUAGE sql AS 'select 1' TRANSFORM FOR TYPE int[];
CREATE FUNCTION trf_f3(text) RETURNS int LANGUAGE sql AS 'select 1' TRANSFORM FOR TYPE text;
CREATE FUNCTION trf_f4(int) RETURNS int LANGUAGE plpgsql AS 'begin return 1; end' TRANSFORM FOR TYPE int;
SELECT proname, protrftypes::regtype[] FROM pg_proc WHERE proname LIKE 'trf\_f%' ORDER BY 1;
SELECT count(*) FROM pg_depend
WHERE classid = 'pg_proc'::regclass AND refclassid = 'pg_transform'::regclass AND deptype = 'n';
SELECT trf_f1(1);
CREATE OR REPLACE FUNCTION trf_f1(int) RETURNS int LANGUAGE sql AS 'select $1 + 2';
SELECT proname, protrftypes FROM pg_proc WHERE proname = 'trf_f1';
CREATE OR REPLACE FUNCTION trf_f1(int) RETURNS int LANGUAGE sql AS 'select $1 + 3' TRANSFORM FOR TYPE int, FOR TYPE int4;
SELECT proname, protrftypes::regtype[] FROM pg_proc WHERE proname = 'trf_f1';
SELECT pg_get_functiondef('trf_f1'::regproc);

-- drops
DROP TRANSFORM FOR int LANGUAGE sql;
DROP TRANSFORM IF EXISTS FOR text LANGUAGE sql;
DROP TRANSFORM IF EXISTS FOR nonesuch LANGUAGE sql;
DROP TRANSFORM IF EXISTS FOR nonesuch_schema.nonesuch LANGUAGE sql;
DROP TRANSFORM IF EXISTS FOR int LANGUAGE nonesuch;
DROP TRANSFORM FOR int LANGUAGE nonesuch;
DROP TRANSFORM FOR text LANGUAGE sql;
DROP TRANSFORM FOR nonesuch LANGUAGE sql;
DROP TRANSFORM FOR int LANGUAGE sql CASCADE;
SELECT count(*) FROM pg_transform;
SELECT proname FROM pg_proc WHERE proname LIKE 'trf\_f%' ORDER BY 1;
SELECT count(*) FROM pg_depend WHERE classid = 'pg_transform'::regclass;

-- functions that are depended on
CREATE TRANSFORM FOR int LANGUAGE sql (
    FROM SQL WITH FUNCTION trf_imm(internal),
    TO SQL WITH FUNCTION int4recv(internal));
DROP FUNCTION trf_imm(internal);
DROP FUNCTION trf_imm(internal) CASCADE;
SELECT count(*) FROM pg_transform;

-- types that are depended on
CREATE TYPE trf_t AS (a int);
CREATE TRANSFORM FOR trf_t LANGUAGE plpgsql (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE TRANSFORM FOR trf_t LANGUAGE plpgsql (FROM SQL WITH FUNCTION prsd_lextype(internal));
CREATE OR REPLACE TRANSFORM FOR trf_t LANGUAGE plpgsql (FROM SQL WITH FUNCTION prsd_lextype(internal));
SELECT pg_describe_object('pg_transform'::regclass, oid, 0) FROM pg_transform;
DROP TYPE trf_t;
DROP TYPE trf_t CASCADE;
SELECT count(*) FROM pg_transform;

-- permissions
CREATE ROLE trf_user;
CREATE TRANSFORM FOR int LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal));
SET ROLE trf_user;
CREATE TRANSFORM FOR text LANGUAGE sql (FROM SQL WITH FUNCTION prsd_lextype(internal));
DROP TRANSFORM FOR int LANGUAGE sql;
RESET ROLE;
DROP TRANSFORM FOR int LANGUAGE sql;
DROP ROLE trf_user;
DROP FUNCTION trf_vol(internal);
DROP DOMAIN trf_dom;
