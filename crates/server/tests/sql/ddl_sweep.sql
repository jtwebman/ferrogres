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
