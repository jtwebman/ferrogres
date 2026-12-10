-- P1-71: tablespace shdepend rows, DROP OWNED / REASSIGN OWNED, DROP TABLESPACE refusals
SET allow_in_place_tablespaces = true;
CREATE ROLE tsd_r1;
CREATE ROLE tsd_r2;
CREATE TABLESPACE tsd_a LOCATION '';
CREATE TABLESPACE tsd_b LOCATION '' ;
ALTER TABLESPACE tsd_a OWNER TO tsd_r1;
GRANT CREATE ON TABLESPACE tsd_b TO tsd_r1;
SELECT deptype, classid::regclass, count(*) FROM pg_shdepend WHERE refobjid IN ('tsd_r1'::regrole, 'tsd_a'::regclass::oid) GROUP BY 1,2 ORDER BY 1,2;
SELECT spcname, spcacl FROM pg_tablespace WHERE spcname LIKE 'tsd%' ORDER BY 1;
-- partitioned table in a tablespace has no files: shdepend 't'
CREATE TABLE tsd_p (a int) PARTITION BY RANGE (a) TABLESPACE tsd_b;
CREATE TABLE tsd_c (a int) TABLESPACE tsd_b;
SELECT deptype, classid::regclass, count(*) FROM pg_shdepend WHERE refclassid = 'pg_tablespace'::regclass GROUP BY 1,2 ORDER BY 1,2;
DROP TABLESPACE tsd_b;
ALTER TABLE tsd_p SET TABLESPACE tsd_a;
SELECT deptype, count(*) FROM pg_shdepend WHERE refclassid = 'pg_tablespace'::regclass AND refobjid = 'tsd_a'::regclass::oid GROUP BY 1 ORDER BY 1;
DROP TABLESPACE tsd_a;
DROP TABLE tsd_c;
DROP TABLESPACE tsd_b;
-- DROP OWNED / REASSIGN OWNED with tablespace owner and ACL
CREATE TABLESPACE tsd_b LOCATION '';
GRANT CREATE ON TABLESPACE tsd_b TO tsd_r1;
REASSIGN OWNED BY tsd_r1 TO tsd_r2;
SELECT spcname, pg_get_userbyid(spcowner), spcacl FROM pg_tablespace WHERE spcname LIKE 'tsd%' ORDER BY 1;
DROP OWNED BY tsd_r1;
SELECT spcname, spcacl FROM pg_tablespace WHERE spcname LIKE 'tsd%' ORDER BY 1;
DROP ROLE tsd_r1;
DROP ROLE tsd_r2;
DROP OWNED BY tsd_r2;
DROP ROLE tsd_r2;
SELECT spcname, pg_get_userbyid(spcowner) FROM pg_tablespace WHERE spcname LIKE 'tsd%' ORDER BY 1;
-- ALTER TABLESPACE OWNER
ALTER TABLESPACE tsd_b OWNER TO nosuch;
ALTER TABLESPACE tsd_b OWNER TO postgres;
ALTER TABLESPACE nosuch OWNER TO postgres;
ALTER TABLESPACE nosuch RENAME TO x;
ALTER TABLESPACE tsd_a RENAME TO tsd_b;
ALTER TABLESPACE tsd_b SET (effective_io_concurrency = 4);
ALTER TABLESPACE tsd_b SET (random_page_cost = 'abc');
ALTER TABLESPACE tsd_b RESET (random_page_cost);
SELECT spcname, spcoptions FROM pg_tablespace WHERE spcname LIKE 'tsd%' ORDER BY 1;
-- plan cost effects
CREATE TABLE tsd_t (a int) TABLESPACE tsd_b;
INSERT INTO tsd_t SELECT generate_series(1, 1000);
ANALYZE tsd_t;
EXPLAIN SELECT * FROM tsd_t;
ALTER TABLESPACE tsd_b SET (seq_page_cost = 10);
EXPLAIN SELECT * FROM tsd_t;
ALTER TABLESPACE tsd_b RESET (seq_page_cost);
EXPLAIN SELECT * FROM tsd_t;
-- SET TABLESPACE in a transaction block, rollback
BEGIN;
ALTER TABLE tsd_t SET TABLESPACE pg_default;
SELECT count(*) FROM tsd_t;
ROLLBACK;
SELECT count(*) FROM tsd_t;
SELECT t.spcname FROM pg_class c JOIN pg_tablespace t ON t.oid = c.reltablespace WHERE relname = 'tsd_t';
BEGIN;
ALTER TABLE tsd_t SET TABLESPACE pg_default;
INSERT INTO tsd_t VALUES (1001);
COMMIT;
SELECT count(*) FROM tsd_t;
SELECT reltablespace FROM pg_class WHERE relname = 'tsd_t';
-- system catalogs
ALTER TABLE pg_class SET TABLESPACE tsd_b;
ALTER INDEX pg_class_oid_index SET TABLESPACE tsd_b;
ALTER TABLE pg_authid SET TABLESPACE pg_default;
-- temp table cannot ... other session ok
CREATE TEMP TABLE tsd_tmp (a int);
ALTER TABLE tsd_tmp SET TABLESPACE tsd_b;
SELECT t.spcname FROM pg_class c JOIN pg_tablespace t ON t.oid = c.reltablespace WHERE relname = 'tsd_tmp';
-- SET TABLESPACE on non-owner
CREATE ROLE tsd_u;
SET ROLE tsd_u;
ALTER TABLE tsd_t SET TABLESPACE tsd_b;
RESET ROLE;
GRANT ALL ON tsd_t TO tsd_u;
ALTER TABLE tsd_t OWNER TO tsd_u;
SET ROLE tsd_u;
ALTER TABLE tsd_t SET TABLESPACE tsd_b;
RESET ROLE;
GRANT CREATE ON TABLESPACE tsd_b TO tsd_u;
SET ROLE tsd_u;
ALTER TABLE tsd_t SET TABLESPACE tsd_b;
CREATE TABLE tsd_u1 (a int) TABLESPACE tsd_b;
RESET ROLE;
-- ALL IN TABLESPACE OWNED BY
ALTER TABLE ALL IN TABLESPACE tsd_b OWNED BY tsd_u SET TABLESPACE pg_default;
SELECT relname, reltablespace FROM pg_class WHERE relname LIKE 'tsd_%' AND relkind = 'r' ORDER BY 1;
ALTER TABLE ALL IN TABLESPACE nosuch SET TABLESPACE pg_default;
ALTER TABLE ALL IN TABLESPACE pg_default SET TABLESPACE nosuch;
-- VACUUM: separate transaction per table, FULL with indexes, options
CREATE TABLE tsd_v1 (a int PRIMARY KEY, b text);
CREATE TABLE tsd_v2 (a int);
INSERT INTO tsd_v1 SELECT g, 'x' FROM generate_series(1, 10) g;
INSERT INTO tsd_v2 SELECT g FROM generate_series(1, 10) g;
VACUUM tsd_v1, tsd_v2;
VACUUM (FULL) tsd_v1, tsd_v2;
VACUUM (FULL, ANALYZE) tsd_v1;
VACUUM (FULL, DISABLE_PAGE_SKIPPING) tsd_v1;
VACUUM (FULL, INDEX_CLEANUP off) tsd_v1;
VACUUM (FULL, PARALLEL 2) tsd_v1;
VACUUM (FULL, FREEZE) tsd_v1;
VACUUM (TABLESPACE nosuch, FULL) tsd_v1;
VACUUM (TABLESPACE pg_global, FULL) tsd_v1;
VACUUM (TABLESPACE tsd_b) tsd_v1;
SELECT relname, relpages, reltuples, relallvisible FROM pg_class WHERE relname IN ('tsd_v1', 'tsd_v1_pkey', 'tsd_v2') ORDER BY 1;
SELECT (SELECT count(*) FROM tsd_v1), (SELECT count(*) FROM tsd_v1 WHERE a = 5);
-- VACUUM FULL in a transaction block / function
BEGIN;
VACUUM FULL tsd_v1;
COMMIT;
CREATE FUNCTION tsd_f() RETURNS void LANGUAGE plpgsql AS $$ BEGIN VACUUM FULL tsd_v1; END $$;
SELECT tsd_f();
-- VACUUM FULL with open cursor / pinned
BEGIN;
DECLARE tsd_cur CURSOR FOR SELECT * FROM tsd_v1;
FETCH 1 FROM tsd_cur;
VACUUM FULL tsd_v1;
ROLLBACK;
-- VACUUM FULL of views, sequences, partitioned, matview, toast, temp
CREATE VIEW tsd_view AS SELECT 1;
CREATE SEQUENCE tsd_seq;
CREATE MATERIALIZED VIEW tsd_mv AS SELECT a FROM tsd_v1;
CREATE INDEX tsd_mvi ON tsd_mv(a);
VACUUM FULL tsd_view;
VACUUM FULL tsd_seq;
VACUUM FULL tsd_mv;
SELECT * FROM tsd_mv WHERE a = 3;
VACUUM FULL tsd_tmp;
VACUUM FULL pg_toast.pg_toast_1255;
VACUUM FULL pg_proc, pg_authid, pg_database;
SELECT count(*) > 0 FROM pg_proc;
-- refilenode of mapped catalog changes via map
SELECT pg_relation_filenode('pg_class') = 1259;
-- cleanup
DROP TABLE tsd_t, tsd_v1, tsd_v2, tsd_u1, tsd_p CASCADE;
DROP MATERIALIZED VIEW tsd_mv;
DROP TABLESPACE tsd_b;
DROP OWNED BY tsd_u;
DROP ROLE tsd_u;
DROP TABLESPACE tsd_b;
DROP TABLESPACE tsd_a;
