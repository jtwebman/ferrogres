-- CREATE / ALTER / DROP EXTENSION (P1-85)

-- not installed
CREATE EXTENSION nosuch;
CREATE EXTENSION "a--b";
CREATE EXTENSION citext VERSION '99';
SELECT extname FROM pg_extension ORDER BY 1;

CREATE EXTENSION citext;
CREATE EXTENSION citext;
CREATE EXTENSION IF NOT EXISTS citext;
SELECT extname, extversion, extrelocatable, extconfig, extcondition FROM pg_extension ORDER BY 1;
SELECT n.nspname FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace WHERE extname = 'citext';
SELECT obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname = 'citext';

-- members
SELECT count(*) > 50 AS many_members FROM pg_depend
  WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e'
    AND refobjid = (SELECT oid FROM pg_extension WHERE extname = 'citext');
SELECT classid::regclass, count(*) FROM pg_depend
  WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e'
  GROUP BY 1 ORDER BY 1;
SELECT pg_describe_object(classid, objid, objsubid) FROM pg_depend
  WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e' AND classid = 'pg_type'::regclass
  ORDER BY 1;
SELECT deptype FROM pg_depend
  WHERE classid = 'pg_extension'::regclass AND refclassid = 'pg_namespace'::regclass;
SELECT proname, probin, prosrc FROM pg_proc WHERE proname IN ('citext_eq', 'citext_cmp', 'citext_hash') ORDER BY 1;

-- use
SELECT 'ABC'::citext = 'abc'::citext;
CREATE TABLE users (email citext PRIMARY KEY);
INSERT INTO users VALUES ('Foo@Example.com');
INSERT INTO users VALUES ('foo@example.COM');
SELECT * FROM users WHERE email = 'FOO@EXAMPLE.COM';

-- members can't be dropped alone
DROP FUNCTION citext_eq(citext, citext);
DROP TYPE citext;
ALTER EXTENSION citext DROP FUNCTION citext_eq(citext, citext);
ALTER EXTENSION citext DROP FUNCTION citext_eq(citext, citext);
ALTER EXTENSION citext ADD FUNCTION citext_eq(citext, citext);
ALTER EXTENSION citext ADD FUNCTION citext_eq(citext, citext);
ALTER EXTENSION citext ADD DATABASE postgres;

-- update
ALTER EXTENSION citext UPDATE;
ALTER EXTENSION citext UPDATE TO '1.8';
ALTER EXTENSION citext UPDATE TO '1.4';
ALTER EXTENSION nosuch UPDATE;
COMMENT ON EXTENSION citext IS 'case-insensitive';
SELECT obj_description(oid, 'pg_extension') FROM pg_extension WHERE extname = 'citext';

-- drop
DROP EXTENSION citext;
DROP EXTENSION nosuch;
DROP EXTENSION IF EXISTS nosuch;
DROP EXTENSION citext CASCADE;
SELECT extname FROM pg_extension ORDER BY 1;
SELECT count(*) FROM pg_depend WHERE refclassid = 'pg_extension'::regclass;
SELECT count(*) FROM pg_proc WHERE proname LIKE 'citext%';
SELECT count(*) FROM pg_type WHERE typname LIKE '%citext';
DROP TABLE users;

-- schema, relocatable
CREATE SCHEMA ext;
CREATE EXTENSION citext SCHEMA ext;
SELECT n.nspname FROM pg_extension e JOIN pg_namespace n ON n.oid = e.extnamespace WHERE extname = 'citext';
SELECT 'a'::ext.citext = 'A'::ext.citext;
SELECT pg_describe_object(classid, objid, objsubid) FROM pg_depend
  WHERE refclassid = 'pg_extension'::regclass AND deptype = 'e' AND classid = 'pg_type'::regclass
  ORDER BY 1;
CREATE EXTENSION citext SCHEMA nosuchschema;
DROP SCHEMA ext;
DROP SCHEMA ext CASCADE;
SELECT extname FROM pg_extension ORDER BY 1;

-- an extension with a fixed schema and requirements
CREATE EXTENSION plpgsql;
CREATE EXTENSION IF NOT EXISTS plpgsql;

-- rollback undoes the extension
BEGIN;
CREATE EXTENSION citext;
SELECT 'a'::citext = 'A';
ROLLBACK;
SELECT extname FROM pg_extension ORDER BY 1;
SELECT count(*) FROM pg_type WHERE typname = 'citext';

-- an older version, updated step by step
CREATE EXTENSION citext VERSION '1.4';
SELECT extversion FROM pg_extension WHERE extname = 'citext';
ALTER EXTENSION citext UPDATE TO '1.6';
SELECT extversion FROM pg_extension WHERE extname = 'citext';
SELECT proname, proparallel FROM pg_proc WHERE proname IN ('citext_eq', 'citext_cmp') ORDER BY 1;
ALTER EXTENSION citext UPDATE;
SELECT extversion FROM pg_extension WHERE extname = 'citext';
ALTER EXTENSION citext UPDATE;
ALTER EXTENSION citext UPDATE TO '1.9';
DROP EXTENSION citext;

-- permissions: citext is trusted, so CREATE on the database is enough
CREATE ROLE ext_user;
SET ROLE ext_user;
CREATE EXTENSION citext;
RESET ROLE;
GRANT CREATE ON DATABASE postgres TO ext_user;
SET ROLE ext_user;
CREATE EXTENSION citext;
SELECT extname, extowner::regrole FROM pg_extension WHERE extname = 'citext';
SELECT proname, proowner::regrole FROM pg_proc WHERE proname = 'citext_eq';
SELECT typname, typowner::regrole FROM pg_type WHERE typname = 'citext';
DROP EXTENSION citext;
RESET ROLE;
CREATE EXTENSION citext;
SET ROLE ext_user;
DROP EXTENSION citext;
ALTER EXTENSION citext UPDATE;
RESET ROLE;
DROP EXTENSION citext;
DROP ROLE ext_user;

-- available extensions
SELECT name, default_version, installed_version, comment FROM pg_available_extensions WHERE name IN ('citext', 'plpgsql') ORDER BY 1;
SELECT name, version, installed, superuser, trusted, relocatable, schema, requires, comment FROM pg_available_extension_versions WHERE name IN ('citext', 'plpgsql') ORDER BY 1, 2;
CREATE EXTENSION citext;
SELECT name, default_version, installed_version FROM pg_available_extensions WHERE name = 'citext';
SELECT name, version, installed FROM pg_available_extension_versions WHERE name = 'citext';
SELECT * FROM pg_extension_update_paths('citext') WHERE source = '1.4' ORDER BY 1, 2, 3;
SELECT pg_extension_config_dump('pg_class'::regclass, '');
DROP EXTENSION citext;
