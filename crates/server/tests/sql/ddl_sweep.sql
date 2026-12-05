-- P1-239: DDL sweep (create_type, create_index, indexing)

-- user-defined type borrowing numeric's typmod functions
CREATE TYPE mynum;
CREATE FUNCTION mynum_in(cstring) RETURNS mynum LANGUAGE internal IMMUTABLE STRICT AS 'numeric_in';
CREATE FUNCTION mynum_out(mynum) RETURNS cstring LANGUAGE internal IMMUTABLE STRICT AS 'numeric_out';
CREATE TABLE shelltab (a mynum(10));
CREATE TYPE mynum (
    input = mynum_in, output = mynum_out, like = numeric, default = '7',
    typmod_in = numerictypmodin, typmod_out = numerictypmodout
);
CREATE TABLE mynumtab (a mynum(10,2), b mynum, c int);
CREATE TABLE badmod (a mynum(1,2,3));
SELECT format_type(atttypid, atttypmod) FROM pg_attribute
WHERE attrelid = 'mynumtab'::regclass AND attnum > 0 ORDER BY attnum;
INSERT INTO mynumtab (c) VALUES (1);
SELECT * FROM mynumtab;
CREATE TABLE nomod (a int4(3));
CREATE TABLE nomod2 (a mynum[]);
select format_type('bpchar'::regtype, null);
select format_type('bpchar'::regtype, -1);
-- unrecognised quoted attributes warn
CREATE TYPE bogus_type (
    "Input" = mynum_in, "Output" = mynum_out
);

-- CONCURRENTLY / REINDEX and transaction blocks
CREATE TABLE ch (f1 text, f2 text);
INSERT INTO ch VALUES ('a', 'b'), ('b', 'b');
BEGIN;
CREATE INDEX CONCURRENTLY ch_i0 ON ch (f1);
ROLLBACK;
BEGIN;
DROP INDEX CONCURRENTLY ch_i0;
ROLLBACK;
BEGIN;
REINDEX SCHEMA public;
ROLLBACK;
-- a failed build leaves an invalid index
CREATE UNIQUE INDEX CONCURRENTLY ch_i3 ON ch (f2);
SELECT indexrelid::regclass, indisvalid FROM pg_index WHERE indrelid = 'ch'::regclass;
DROP INDEX CONCURRENTLY IF EXISTS ch_i3;
CREATE INDEX CONCURRENTLY ch_div ON ch ((length(f1) / (length(f1) - 1)));
SELECT count(*) FROM pg_index WHERE indrelid = 'ch'::regclass;
DROP INDEX ch_div;
CREATE INDEX ch_row ON ch ((f1 || f2), (row(f1, f2)));
CREATE TABLE chx (c2 int4range, EXCLUDE USING gist (c2 WITH &&));
REINDEX INDEX CONCURRENTLY chx_c2_excl;
REINDEX TABLE CONCURRENTLY chx;
REINDEX (VERBOSE) TABLE ch;

-- partitioned tables
CREATE TABLE pt (a int PRIMARY KEY, b int, c int) PARTITION BY RANGE (a);
CREATE INDEX CONCURRENTLY ON pt (b);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (10);
CREATE TABLE pt_bad PARTITION OF pt (b PRIMARY KEY) FOR VALUES FROM (10) TO (20);
CREATE INDEX pt_c ON pt (c);
CREATE INDEX pt_bc ON pt (b, c);
BEGIN;
REINDEX TABLE pt;
ROLLBACK;
BEGIN;
REINDEX INDEX pt_c;
ROLLBACK;
DROP INDEX CONCURRENTLY pt_c;
ALTER TABLE pt DROP COLUMN c;
\d pt1
CREATE TABLE pt2 (a int, b int);
ALTER TABLE pt2 ADD PRIMARY KEY (b);
ALTER TABLE pt ATTACH PARTITION pt2 FOR VALUES FROM (20) TO (30);
