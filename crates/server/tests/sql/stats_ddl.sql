-- P1-115: CREATE/ALTER/DROP STATISTICS, compared with stock statement by
-- statement (the DDL parts of stats_ext.sql, no ANALYZE).

CREATE TABLE ext_stats_test (x text, y int, z int, w xid);
CREATE STATISTICS tst;
CREATE STATISTICS tst ON a, b;
CREATE STATISTICS tst FROM sometab;
CREATE STATISTICS tst ON a, b FROM nonexistent;
CREATE STATISTICS tst ON a, b FROM ext_stats_test;
CREATE STATISTICS tst ON x, x, y FROM ext_stats_test;
CREATE STATISTICS tst ON x, x, y, x, x, y, x, x, y FROM ext_stats_test;
CREATE STATISTICS tst ON x, x, y, x, x, (x || 'x'), (y + 1), (x || 'x'), (x || 'x'), (y + 1) FROM ext_stats_test;
CREATE STATISTICS tst ON (x || 'x'), (x || 'x'), (y + 1), (x || 'x'), (x || 'x'), (y + 1), (x || 'x'), (x || 'x'), (y + 1) FROM ext_stats_test;
CREATE STATISTICS tst ON (x || 'x'), (x || 'x'), y FROM ext_stats_test;
CREATE STATISTICS tst (unrecognized) ON x, y FROM ext_stats_test;
CREATE STATISTICS tst ON x, y FROM ext_stats_test, ext_stats_test;
CREATE STATISTICS tst ON x, y FROM ext_stats_test, (SELECT * FROM ext_stats_test) AS foo;
CREATE STATISTICS tst ON a FROM (VALUES (x)) AS foo;
CREATE STATISTICS tst ON a FROM foo NATURAL JOIN bar;
CREATE STATISTICS tst ON a FROM (SELECT * FROM ext_stats_test) AS foo;
CREATE STATISTICS tst ON a FROM ext_stats_test s TABLESAMPLE system (x);
CREATE STATISTICS tst ON (y) FROM ext_stats_test;
CREATE STATISTICS tst ON y + z FROM ext_stats_test;
CREATE STATISTICS tst ON (x, y) FROM ext_stats_test;
CREATE STATISTICS tst on tableoid from ext_stats_test;
CREATE STATISTICS tst on (tableoid) from ext_stats_test;
CREATE STATISTICS tst on (tableoid::int+1) from ext_stats_test;
CREATE STATISTICS tst (ndistinct) ON xmin from ext_stats_test;
CREATE STATISTICS tst (ndistinct) ON (y + z) FROM ext_stats_test;
CREATE STATISTICS tst (ndistinct) ON x, w from ext_stats_test;
CREATE STATISTICS tst ON (row(x, y)) FROM ext_stats_test;
CREATE STATISTICS tst ON (array[row(x, y)]) FROM ext_stats_test;
CREATE STATISTICS tst ON (array[NULL::pg_statistic]) FROM ext_stats_test;
CREATE STATISTICS tst ON (array[x::cstring]) FROM ext_stats_test;
CREATE STATISTICS tst ON (count(*)) FROM ext_stats_test;
CREATE STATISTICS tst ON (y + (select 1)) FROM ext_stats_test;
CREATE STATISTICS tst ON (generate_series(1,2)) FROM ext_stats_test;
CREATE STATISTICS tst ON (row_number() over ()) FROM ext_stats_test;
CREATE STATISTICS tst ON (zz + 1) FROM ext_stats_test;
CREATE TABLE ext_stats_coll (a text COLLATE "C", b text COLLATE "POSIX");
CREATE STATISTICS tst ON ((a || b)) FROM ext_stats_coll;
DROP TABLE ext_stats_coll;
CREATE TYPE ext_stats_rowtype AS (x text, y int);
CREATE STATISTICS tst ON (row(x, y)::ext_stats_rowtype) FROM ext_stats_test;
DROP STATISTICS tst;
DROP TYPE ext_stats_rowtype;
DROP TABLE ext_stats_test;

-- drops, IF NOT EXISTS, names, owners
CREATE TABLE ab1 (a INTEGER, b INTEGER, c INTEGER);
CREATE STATISTICS IF NOT EXISTS ab1_a_b_stats ON a, b FROM ab1;
CREATE STATISTICS IF NOT EXISTS ab1_a_b_stats ON a, b FROM ab1;
CREATE STATISTICS ab1_a_b_stats ON a, b FROM ab1;
COMMENT ON STATISTICS ab1_a_b_stats IS 'new comment';
SELECT obj_description(oid, 'pg_statistic_ext') FROM pg_statistic_ext WHERE stxname = 'ab1_a_b_stats';
CREATE ROLE regress_stats_ext;
SET SESSION AUTHORIZATION regress_stats_ext;
COMMENT ON STATISTICS ab1_a_b_stats IS 'changed comment';
DROP STATISTICS ab1_a_b_stats;
ALTER STATISTICS ab1_a_b_stats RENAME TO ab1_a_b_stats_new;
ALTER STATISTICS ab1_a_b_stats SET STATISTICS 5;
ALTER STATISTICS ab1_a_b_stats OWNER TO regress_stats_ext;
ALTER STATISTICS ab1_a_b_stats SET SCHEMA public;
CREATE STATISTICS own_stat ON a, b FROM ab1;
RESET SESSION AUTHORIZATION;
DROP ROLE regress_stats_ext;
CREATE STATISTICS pg_temp.stats_ext_temp ON a, b FROM ab1;
SELECT regexp_replace(pg_describe_object(tableoid, oid, 0),
                      'pg_temp_[0-9]*', 'pg_temp_REDACTED') AS descr,
       pg_statistics_obj_is_visible(oid) AS visible
  FROM pg_statistic_ext
 WHERE stxname = 'stats_ext_temp';
DROP STATISTICS stats_ext_temp;
DROP STATISTICS pg_temp.stats_ext_temp;
CREATE STATISTICS IF NOT EXISTS ab1_a_b_stats ON a, b FROM ab1;
DROP STATISTICS ab1_a_b_stats;
CREATE SCHEMA regress_schema_2;
CREATE STATISTICS regress_schema_2.ab1_a_b_stats ON a, b FROM ab1;
SELECT pg_get_statisticsobjdef(oid) FROM pg_statistic_ext WHERE stxname = 'ab1_a_b_stats';
DROP STATISTICS regress_schema_2.ab1_a_b_stats;
DROP STATISTICS nosuch;
DROP STATISTICS IF EXISTS nosuch;
DROP STATISTICS IF EXISTS nosuchschema.nosuch;
DROP STATISTICS nosuchschema.nosuch;

-- columns and tables take statistics along
CREATE STATISTICS ab1_b_c_stats ON b, c FROM ab1;
CREATE STATISTICS ab1_a_b_c_stats ON a, b, c FROM ab1;
CREATE STATISTICS ab1_b_a_stats ON b, a FROM ab1;
ALTER TABLE ab1 DROP COLUMN a;
SELECT stxname FROM pg_statistic_ext WHERE stxname LIKE 'ab1%';
CREATE STATISTICS ab1_b_c_stats2 (mcv, ndistinct) ON b, c FROM ab1;
ALTER TABLE ab1 DROP COLUMN c;
SELECT stxname FROM pg_statistic_ext WHERE stxname LIKE 'ab1%' ORDER BY 1;
DROP TABLE ab1;
SELECT stxname FROM pg_statistic_ext WHERE stxname LIKE 'ab1%';

-- SET STATISTICS
CREATE TABLE ab1 (a INTEGER, b INTEGER);
CREATE STATISTICS ab1_a_b_stats ON a, b FROM ab1;
ALTER STATISTICS ab1_a_b_stats SET STATISTICS 0;
SELECT stxname, stxstattarget FROM pg_statistic_ext WHERE stxname = 'ab1_a_b_stats';
ALTER STATISTICS ab1_a_b_stats SET STATISTICS -1;
SELECT stxname, stxstattarget FROM pg_statistic_ext WHERE stxname = 'ab1_a_b_stats';
ALTER STATISTICS ab1_a_b_stats SET STATISTICS -2;
ALTER STATISTICS ab1_a_b_stats SET STATISTICS 20000;
SELECT stxname, stxstattarget FROM pg_statistic_ext WHERE stxname = 'ab1_a_b_stats';
ALTER STATISTICS ab1_a_b_stats SET STATISTICS DEFAULT;
ALTER STATISTICS IF EXISTS nosuch SET STATISTICS 0;
ALTER STATISTICS nosuch SET STATISTICS 0;
ALTER STATISTICS IF EXISTS nosuchschema.nosuch SET STATISTICS 0;
ALTER STATISTICS ab1_a_b_stats RENAME TO ab1_renamed;
ALTER STATISTICS ab1_renamed RENAME TO ab1_a_b_stats;
CREATE STATISTICS ab1_other ON a, b FROM ab1;
ALTER STATISTICS ab1_other RENAME TO ab1_a_b_stats;
CREATE SCHEMA stx_s;
ALTER STATISTICS ab1_other SET SCHEMA stx_s;
ALTER STATISTICS stx_s.ab1_other SET SCHEMA public;
ALTER STATISTICS ab1_other SET SCHEMA nosuch;
ALTER STATISTICS IF EXISTS nosuch SET SCHEMA stx_s;
SELECT stxname, stxnamespace::regnamespace FROM pg_statistic_ext ORDER BY 1;
CREATE ROLE stx_u;
ALTER STATISTICS ab1_other OWNER TO stx_u;
SELECT stxname, stxowner::regrole FROM pg_statistic_ext ORDER BY 1;
SELECT classid::regclass, deptype, refclassid::regclass, refobjid::regnamespace::text, refobjsubid FROM pg_depend WHERE classid = 'pg_statistic_ext'::regclass ORDER BY objid, refclassid, refobjid, refobjsubid;
SELECT classid::regclass, deptype, refclassid::regclass, refobjsubid FROM pg_shdepend WHERE classid = 'pg_statistic_ext'::regclass ORDER BY objid;
DROP TABLE ab1;
DROP SCHEMA stx_s;
DROP ROLE stx_u;
DROP SCHEMA regress_schema_2 CASCADE;

-- automatic names
CREATE TABLE ab1 (a INTEGER, b INTEGER, c TIMESTAMP, d TIMESTAMPTZ);
CREATE STATISTICS ON a, b FROM ab1;
CREATE STATISTICS ON a, b FROM ab1;
CREATE STATISTICS ON (a + 1), b FROM ab1;
CREATE STATISTICS ON (a + 1) FROM ab1;
CREATE STATISTICS ON (a + 1) FROM ab1;
CREATE STATISTICS (mcv) ON a, b FROM ab1;
SELECT stxname, stxkeys, stxkind, stxexprs IS NOT NULL AS hasexprs FROM pg_statistic_ext ORDER BY oid;
-- dependencies of expressions, drop cascade
CREATE FUNCTION stx_f(int) RETURNS int LANGUAGE sql IMMUTABLE AS 'select $1 + 1';
CREATE STATISTICS stx_fn ON stx_f(a), b FROM ab1;
DROP FUNCTION stx_f;
DROP FUNCTION stx_f CASCADE;
SELECT stxname FROM pg_statistic_ext ORDER BY oid;
CREATE STATISTICS stx_whole ON (ab1::text) FROM ab1;
CREATE STATISTICS stx_coll ON (a::text COLLATE "C") FROM ab1;
SELECT stxname, stxkind FROM pg_statistic_ext WHERE stxname LIKE 'stx_%' ORDER BY 1;
SELECT classid::regclass, objid IN (SELECT oid FROM pg_statistic_ext) AS ours, deptype, refclassid::regclass, refobjsubid FROM pg_depend WHERE classid = 'pg_statistic_ext'::regclass AND objid IN (SELECT oid FROM pg_statistic_ext WHERE stxname LIKE 'stx_%') ORDER BY objid, refclassid, refobjid, refobjsubid;
DROP TABLE ab1;

-- not on views, catalogs, indexes
CREATE VIEW stx_v AS SELECT 1 AS a, 2 AS b;
CREATE STATISTICS ON a, b FROM stx_v;
CREATE STATISTICS ON attrelid, attnum FROM pg_attribute;
CREATE TABLE stx_t (a int, b int, c int GENERATED ALWAYS AS (a + 1) VIRTUAL);
CREATE INDEX stx_i ON stx_t (a);
CREATE STATISTICS ON a, b FROM stx_i;
CREATE STATISTICS stx_virt ON a, c FROM stx_t;
CREATE STATISTICS stx_virt1 ON c FROM stx_t;
SELECT stxname, stxkeys, stxkind, stxexprs IS NOT NULL FROM pg_statistic_ext WHERE stxname LIKE 'stx_virt%' ORDER BY 1;
CREATE TABLE stx_part (a int, b int) PARTITION BY RANGE (a);
CREATE STATISTICS stx_part_s ON a, b FROM stx_part;
CREATE MATERIALIZED VIEW stx_mv AS SELECT a, b FROM stx_t;
CREATE STATISTICS stx_mv_s ON a, b FROM stx_mv;
DROP TABLE stx_part;
DROP MATERIALIZED VIEW stx_mv;
DROP TABLE stx_t CASCADE;
DROP VIEW stx_v;

-- object functions
CREATE TABLE stx_e (a int, b int);
CREATE STATISTICS stx_e_s ON a, b FROM stx_e;
SELECT pg_describe_object(tableoid, oid, 0) FROM pg_statistic_ext WHERE stxname = 'stx_e_s';
SELECT i.* FROM pg_statistic_ext s, pg_identify_object(s.tableoid, s.oid, 0) i WHERE stxname = 'stx_e_s';
SELECT i.* FROM pg_statistic_ext s, pg_identify_object_as_address(s.tableoid, s.oid, 0) i WHERE stxname = 'stx_e_s';
SELECT pg_get_statisticsobjdef_columns(oid), pg_get_statisticsobjdef_expressions(oid) FROM pg_statistic_ext WHERE stxname = 'stx_e_s';
DROP TABLE stx_e;

-- roles owning statistics
CREATE TABLE stx_o (a int, b int);
CREATE ROLE stx_own1;
CREATE ROLE stx_own2;
CREATE STATISTICS stx_o_s ON a, b FROM stx_o;
ALTER STATISTICS stx_o_s OWNER TO stx_own1;
DROP ROLE stx_own1;
SELECT deptype, refclassid::regclass FROM pg_shdepend WHERE classid = 'pg_statistic_ext'::regclass;
REASSIGN OWNED BY stx_own1 TO stx_own2;
SELECT stxname, stxowner::regrole FROM pg_statistic_ext WHERE stxname = 'stx_o_s';
DROP OWNED BY stx_own2;
SELECT stxname FROM pg_statistic_ext WHERE stxname = 'stx_o_s';
CREATE STATISTICS stx_o_s ON a, b FROM stx_o;
ALTER STATISTICS stx_o_s OWNER TO stx_own1;
DROP OWNED BY stx_own1;
SELECT stxname FROM pg_statistic_ext WHERE stxname = 'stx_o_s';
DROP ROLE stx_own1;
DROP ROLE stx_own2;
DROP TABLE stx_o;

-- CREATE TABLE ... LIKE ... INCLUDING STATISTICS, and statistics objects
-- rebuilt by ALTER COLUMN TYPE
CREATE TABLE stx_l1 (a int, b int, c text);
CREATE STATISTICS stx_l1_s1 (ndistinct, dependencies) ON a, b FROM stx_l1;
CREATE STATISTICS stx_l1_s2 ON (a+b), c FROM stx_l1;
COMMENT ON STATISTICS stx_l1_s2 IS 'two';
CREATE TABLE stx_l2 (LIKE stx_l1 INCLUDING STATISTICS);
CREATE TABLE stx_l3 (LIKE stx_l1 INCLUDING ALL);
CREATE TABLE stx_l4 (LIKE stx_l1);
SELECT stxrelid::regclass, stxname, stxkeys, stxkind, stxexprs,
       obj_description(oid, 'pg_statistic_ext') FROM pg_statistic_ext
  WHERE stxrelid::regclass::text LIKE 'stx_l%' ORDER BY 1, 2;
ALTER TABLE stx_l1 ALTER COLUMN a TYPE bigint;
ALTER TABLE stx_l1 ALTER COLUMN c TYPE varchar;
SELECT stxrelid::regclass, stxname, stxkeys, stxkind, stxexprs,
       obj_description(oid, 'pg_statistic_ext'), pg_get_statisticsobjdef(oid)
  FROM pg_statistic_ext WHERE stxrelid = 'stx_l1'::regclass ORDER BY 1, 2;
CREATE TABLE stx_l5 (LIKE stx_l1 INCLUDING STATISTICS INCLUDING COMMENTS, x int);
SELECT stxname, pg_get_statisticsobjdef(oid), obj_description(oid, 'pg_statistic_ext')
  FROM pg_statistic_ext WHERE stxrelid = 'stx_l5'::regclass ORDER BY 1;
CREATE TABLE stx_l6 (LIKE stx_l1 INCLUDING STATISTICS) PARTITION BY RANGE (a);
SELECT stxname FROM pg_statistic_ext WHERE stxrelid = 'stx_l6'::regclass ORDER BY 1;
ALTER TABLE stx_l1 DROP COLUMN c;
ALTER TABLE stx_l1 ALTER COLUMN b TYPE bigint;
SELECT stxname, stxkeys, stxkind, pg_get_statisticsobjdef(oid)
  FROM pg_statistic_ext WHERE stxrelid = 'stx_l1'::regclass ORDER BY 1;
DROP TABLE stx_l1, stx_l2, stx_l3, stx_l4, stx_l5, stx_l6;
