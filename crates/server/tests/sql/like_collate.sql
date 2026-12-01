-- P1-95: column COLLATE, CREATE COLLATION, CREATE TABLE ... LIKE.
-- (C/POSIX comparisons only.)
CREATE SCHEMA collate_tests;
SET search_path = collate_tests;

CREATE TABLE collate_test1 (a int, b text COLLATE "C" NOT NULL);
\d collate_test1
CREATE TABLE collate_test_fail (a int COLLATE "C", b text);
CREATE TABLE collate_test_fail2 (a int, b text COLLATE "nonexistent");
CREATE TABLE collate_test_fail3 (a int, b text COLLATE nosuchschema."C");
CREATE TABLE collate_test_like (LIKE collate_test1);
\d collate_test_like
CREATE TABLE collate_test2 (a int, b text COLLATE "POSIX");
INSERT INTO collate_test1 VALUES (1, 'abc'), (2, 'Abc'), (3, 'bbc'), (4, 'ABD');
INSERT INTO collate_test2 SELECT * FROM collate_test1;
SELECT * FROM collate_test1 WHERE b COLLATE "C" >= 'abc' ORDER BY a;
SELECT * FROM collate_test1 WHERE b >= 'abc' COLLATE "C" ORDER BY a;
SELECT * FROM collate_test1 WHERE b COLLATE "C" >= 'bbc' COLLATE "POSIX";
SELECT a, b FROM collate_test1 ORDER BY b;
SELECT a, b FROM collate_test2 ORDER BY b;
SELECT a, b FROM collate_test2 ORDER BY b COLLATE "C";
SELECT * FROM pg_collation WHERE collname = 'C';
CREATE TABLE collate_test3 (a int, b text COLLATE "default", c text COLLATE pg_catalog."C");
\d collate_test3
SELECT attname, attcollation FROM pg_attribute WHERE attrelid = 'collate_test3'::regclass AND attnum > 0;
SELECT objid::regclass, refobjid FROM pg_depend WHERE refclassid = 'pg_collation'::regclass AND objid = 'collate_test1'::regclass;
CREATE DOMAIN testdomain_p AS text COLLATE "POSIX";
CREATE TABLE collate_test4 (a int, b testdomain_p);
CREATE TABLE collate_test5 (a int, b testdomain_p COLLATE "C");
\d collate_test4
\d collate_test5
CREATE TABLE collate_test6 (a int, b text COLLATE "C" COLLATE "POSIX");
CREATE TABLE collate_test_arr (a text[] COLLATE "C", b varchar(5) COLLATE "POSIX", c "char" COLLATE "C", d name COLLATE "C");
\d collate_test_arr
CREATE TABLE collate_inh (b text COLLATE "POSIX") INHERITS (collate_test1);
CREATE TABLE collate_inh (b text COLLATE "C") INHERITS (collate_test1);
\d collate_inh
DROP TABLE collate_inh;

-- ALTER TABLE
ALTER TABLE collate_test1 ADD COLUMN c text COLLATE "POSIX";
ALTER TABLE collate_test1 ADD COLUMN d int COLLATE "POSIX";
ALTER TABLE collate_test1 ADD COLUMN e text COLLATE "zzz";
\d collate_test1
ALTER TABLE collate_test1 ALTER COLUMN c TYPE varchar(10) COLLATE "C";
ALTER TABLE collate_test1 ALTER COLUMN c TYPE int COLLATE "C";
ALTER TABLE collate_test1 ALTER COLUMN c TYPE text COLLATE "nope";
ALTER TABLE collate_test1 ALTER COLUMN c TYPE text COLLATE "POSIX";
\d collate_test1
ALTER TABLE collate_test1 ALTER COLUMN c TYPE text;
\d collate_test1
CREATE INDEX collate_idx ON collate_test2 (b COLLATE "C");
\d collate_test2
CREATE INDEX collate_idx2 ON collate_test2 (a COLLATE "C");
SELECT a, b COLLATE "POSIX" AS b FROM collate_test1 ORDER BY 2, 1;
SELECT collation for (b) FROM collate_test1 LIMIT 1;
SELECT collation for (collate_test1.b) FROM collate_test1, collate_test2 LIMIT 1;
SELECT pg_collation_for(b COLLATE "POSIX") FROM collate_test1 LIMIT 1;

CREATE VIEW collview AS SELECT a, b COLLATE "POSIX" FROM collate_test1 WHERE b COLLATE "C" >= 'bbc';
SELECT pg_get_viewdef('collview'::regclass);
-- CREATE TABLE LIKE
CREATE TABLE inhx (xx text DEFAULT 'text');
CREATE TABLE ctla (aa TEXT);
CREATE TABLE ctlb (bb TEXT) INHERITS (ctla);
CREATE TABLE foo (LIKE nonexistent);
CREATE TABLE inhe (ee text, LIKE inhx) inherits (ctlb);
INSERT INTO inhe VALUES ('ee-col1', 'ee-col2', DEFAULT, 'ee-col4');
SELECT * FROM inhe;
CREATE TABLE inhf (LIKE inhx, LIKE inhx);
CREATE TABLE inhf (LIKE inhx INCLUDING DEFAULTS INCLUDING CONSTRAINTS);
INSERT INTO inhf DEFAULT VALUES;
SELECT * FROM inhf;
ALTER TABLE inhx add constraint foo CHECK (xx = 'text');
ALTER TABLE inhx ADD PRIMARY KEY (xx);
CREATE TABLE inhg (LIKE inhx);
INSERT INTO inhg VALUES ('foo');
DROP TABLE inhg;
CREATE TABLE inhg (x text, LIKE inhx INCLUDING CONSTRAINTS, y text);
INSERT INTO inhg VALUES ('x', 'text', 'y');
INSERT INTO inhg VALUES ('x', 'foo',  'y');
\d inhg
DROP TABLE inhg;
CREATE TABLE test_like_id_1 (a bigint GENERATED ALWAYS AS IDENTITY, b text);
CREATE TABLE test_like_id_2 (LIKE test_like_id_1);
CREATE TABLE test_like_id_3 (LIKE test_like_id_1 INCLUDING IDENTITY);
\d test_like_id_2
\d test_like_id_3
INSERT INTO test_like_id_3 (b) VALUES ('b3');
SELECT * FROM test_like_id_3;
CREATE TABLE inhg (x text, LIKE inhx INCLUDING INDEXES, y text);
\d inhg
DROP TABLE inhg;
CREATE TABLE inhg (x text, LIKE inhx INCLUDING INDEXES, PRIMARY KEY(x));
CREATE TABLE inhz (xx text DEFAULT 'text', yy int UNIQUE);
CREATE UNIQUE INDEX inhz_xx_idx on inhz (xx) WHERE xx <> 'test';
CREATE TABLE inhg (x text UNIQUE, LIKE inhz INCLUDING INDEXES);
\d inhg
DROP TABLE inhg;
DROP TABLE inhz;
CREATE TABLE inhz (x text REFERENCES inhz, LIKE inhx INCLUDING INDEXES);
\d inhz
DROP TABLE inhz;
CREATE TABLE ctlt1 (a text CHECK (length(a) > 2) PRIMARY KEY, b text);
CREATE INDEX ctlt1_b_key ON ctlt1 (b);
CREATE INDEX ctlt1_fnidx ON ctlt1 ((a || b));
COMMENT ON COLUMN ctlt1.a IS 'A';
COMMENT ON CONSTRAINT ctlt1_a_check ON ctlt1 IS 't1_a_check';
COMMENT ON INDEX ctlt1_pkey IS 'index pkey';
CREATE TABLE ctlt2 (c text NOT NULL);
COMMENT ON COLUMN ctlt2.c IS 'C';
COMMENT ON CONSTRAINT ctlt2_c_not_null ON ctlt2 IS 't2_c_not_null';
CREATE TABLE ctlt3 (LIKE ctlt1 INCLUDING ALL, LIKE ctlt2 INCLUDING COMMENTS);
\d+ ctlt3
SELECT conname FROM pg_constraint WHERE conrelid = 'ctlt3'::regclass ORDER BY 1;
CREATE TABLE ctlt4 (LIKE ctlt1 EXCLUDING ALL INCLUDING INDEXES EXCLUDING INDEXES);
\d ctlt4
CREATE VIEW ctlv AS SELECT a, b FROM ctlt1;
CREATE TABLE ctlt5 (LIKE ctlv);
CREATE TABLE ctlt6 (LIKE ctlt1_pkey);
\d ctlt5
-- CREATE / ALTER / DROP COLLATION
CREATE COLLATION builtin_c ( PROVIDER = builtin, LOCALE = "C" );
CREATE COLLATION builtin_u ( PROVIDER = builtin, LOCALE = "C.UTF8" );
CREATE COLLATION builtin2 ( PROVIDER = builtin );
CREATE COLLATION builtin2 ( PROVIDER = builtin, LOCALE = "en_US" );
CREATE COLLATION builtin2 ( PROVIDER = builtin, LC_CTYPE = "C", LC_COLLATE = "C" );
CREATE COLLATION mycoll1 FROM "C";
CREATE COLLATION mycoll2 ( LC_COLLATE = "POSIX", LC_CTYPE = "POSIX" );
CREATE COLLATION mycoll3 FROM "default";
CREATE COLLATION mycoll1 FROM "C";
CREATE COLLATION IF NOT EXISTS mycoll1 FROM "C";
CREATE COLLATION IF NOT EXISTS "C" FROM "POSIX";
CREATE COLLATION "C" FROM "POSIX";
CREATE COLLATION case_coll ("Lc_Collate" = "POSIX", "Lc_Ctype" = "POSIX");
CREATE COLLATION coll_dup_chk (LC_COLLATE = "POSIX", LC_COLLATE = "NONSENSE", LC_CTYPE = "POSIX");
CREATE COLLATION coll_dup_chk (PROVIDER = icu, PROVIDER = NONSENSE, LC_COLLATE = "POSIX", LC_CTYPE = "POSIX");
CREATE COLLATION coll_dup_chk (LC_COLLATE = "POSIX", LC_CTYPE = "POSIX", LOCALE = '');
CREATE COLLATION coll_dup_chk (FROM = "C", VERSION = "1");
CREATE COLLATION coll_dup_chk (NONSENSE = "x");
CREATE COLLATION coll_dup_chk (LOCALE = "NONSENSE");
CREATE COLLATION coll_dup_chk (PROVIDER = nonsense, LOCALE = "C");
CREATE COLLATION coll_dup_chk (LOCALE = "C", DETERMINISTIC = false);
CREATE COLLATION coll_dup_chk (LOCALE = "C", RULES = '&a < b');
CREATE COLLATION nosuchschema.x (LOCALE = "C");
CREATE COLLATION mycoll_icu (PROVIDER = icu, LOCALE = 'und', DETERMINISTIC = false);
CREATE COLLATION mycoll_icu2 (PROVIDER = icu, LOCALE = 'en-US');
CREATE COLLATION mycoll_ver (LOCALE = "C", VERSION = "7");
SELECT collname, collnamespace::regnamespace, pg_get_userbyid(collowner) AS owner, collprovider,
  collisdeterministic, collencoding, collcollate, collctype, colllocale, collicurules, collversion
  FROM pg_collation WHERE collnamespace = 'collate_tests'::regnamespace ORDER BY collname;
SELECT d.refclassid::regclass, d.refobjid::regnamespace, d.deptype FROM pg_depend d
  WHERE d.classid = 'pg_collation'::regclass AND d.objid = 'mycoll1'::regcollation;
SELECT deptype FROM pg_shdepend WHERE classid = 'pg_collation'::regclass
  AND objid = 'mycoll1'::regcollation;
CREATE TABLE coll_t1 (a text COLLATE mycoll1, b text COLLATE mycoll2);
DROP COLLATION mycoll1;
DROP COLLATION mycoll2 CASCADE;
\d coll_t1
SELECT pg_collation_actual_version('"C"'::regcollation) IS NULL AS c_null,
  pg_collation_actual_version('builtin_c'::regcollation) AS bv,
  pg_collation_actual_version('unicode'::regcollation) AS iv,
  pg_collation_actual_version(100) IS NULL AS dv;
ALTER COLLATION builtin_c REFRESH VERSION;
ALTER COLLATION mycoll_ver REFRESH VERSION;
ALTER COLLATION mycoll_icu REFRESH VERSION;
ALTER COLLATION "default" REFRESH VERSION;
ALTER COLLATION nonexistent REFRESH VERSION;
CREATE SCHEMA collate_other;
ALTER COLLATION builtin_c RENAME TO builtin_cc;
ALTER COLLATION builtin_cc RENAME TO builtin_u;
ALTER COLLATION builtin_cc SET SCHEMA collate_other;
ALTER COLLATION builtin_cc OWNER TO CURRENT_USER;
ALTER COLLATION builtin_cc OWNER TO nosuchrole;
SELECT collname, collnamespace::regnamespace FROM pg_collation WHERE collname LIKE 'builtin%' ORDER BY 1;
CREATE TABLE coll_t2 (a text COLLATE collate_other.builtin_cc);
CREATE TABLE coll_t3 (a text COLLATE builtin_cc);
DROP COLLATION collate_other.builtin_cc;
DROP COLLATION IF EXISTS nonexistent;
DROP COLLATION nonexistent;
DROP COLLATION IF EXISTS nosuch.nonexistent;
DROP COLLATION nosuch.nonexistent;
DROP COLLATION builtin_u, mycoll_ver;
DROP COLLATION mycoll_ver;
SET search_path = collate_tests, collate_other;
CREATE COLLATION collate_other.sp_c FROM "C";
CREATE TABLE coll_t4 (a text COLLATE sp_c);
\d coll_t4
SELECT pg_collation_for(a) FROM coll_t4;
INSERT INTO coll_t4 VALUES ('x');
SELECT pg_collation_for(a), pg_collation_for(a COLLATE "POSIX") FROM coll_t4;
DROP COLLATION sp_c CASCADE;
-- END
