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
SELECT * FROM collate_test1 WHERE b = (SELECT b FROM collate_test2 LIMIT 1);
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
-- END
