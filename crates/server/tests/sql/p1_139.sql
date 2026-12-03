-- P1-139: partition keys with SQL-function opclasses, typed tables, role
-- dependencies (DROP/REASSIGN OWNED), views that use each other.

-- partition key operator classes whose support functions are SQL functions
CREATE FUNCTION p139_cmp(int4, int4) RETURNS int LANGUAGE sql
  AS $$ SELECT CASE WHEN $1 = $2 THEN 0 WHEN $1 > $2 THEN 1 ELSE -1 END; $$;
CREATE OPERATOR CLASS p139_btree_ops FOR TYPE int4 USING btree AS
  OPERATOR 1 < (int4,int4), OPERATOR 2 <= (int4,int4),
  OPERATOR 3 = (int4,int4), OPERATOR 4 >= (int4,int4),
  OPERATOR 5 > (int4,int4), FUNCTION 1 p139_cmp(int4,int4);
CREATE TABLE p139_range (a int4) PARTITION BY RANGE (a p139_btree_ops);
CREATE TABLE p139_range_1 PARTITION OF p139_range FOR VALUES FROM (0) TO (1000);
CREATE TABLE p139_range_2 PARTITION OF p139_range FOR VALUES FROM (1000) TO (2000);
CREATE TABLE p139_range_x PARTITION OF p139_range FOR VALUES FROM (500) TO (1500);
INSERT INTO p139_range VALUES (100), (200), (1500);
SELECT tableoid::regclass, * FROM p139_range ORDER BY a;
SELECT tableoid::regclass, * FROM p139_range WHERE a = 1500;
INSERT INTO p139_range VALUES (2000);

CREATE FUNCTION p139_hash(value int4, seed int8) RETURNS int8 AS $$
  SELECT value + seed;
$$ LANGUAGE sql STRICT IMMUTABLE;
CREATE FUNCTION p139_hash_text(value text, seed int8) RETURNS int8 AS $$
  SELECT length(coalesce(value, ''))::int8;
$$ LANGUAGE sql STRICT IMMUTABLE;
CREATE OPERATOR CLASS p139_hash_ops FOR TYPE int4 USING hash AS
  OPERATOR 1 =, FUNCTION 2 p139_hash(int4, int8);
CREATE OPERATOR CLASS p139_hash_text_ops FOR TYPE text USING hash AS
  OPERATOR 1 =, FUNCTION 2 p139_hash_text(text, int8);
CREATE TABLE p139_hash (a int4, b text) PARTITION BY HASH (a p139_hash_ops, b p139_hash_text_ops);
CREATE TABLE p139_hash_0 PARTITION OF p139_hash FOR VALUES WITH (modulus 2, remainder 0);
CREATE TABLE p139_hash_1 PARTITION OF p139_hash FOR VALUES WITH (modulus 2, remainder 1);
INSERT INTO p139_hash SELECT i, repeat('x', i) FROM generate_series(1, 20) i;
SELECT tableoid::regclass, count(*) FROM p139_hash GROUP BY 1 ORDER BY 1;
SELECT tableoid::regclass, a, b FROM p139_hash WHERE a IN (3, 4) ORDER BY a;
SELECT satisfies_hash_partition('p139_hash'::regclass, 2, 0, 3, 'xxx'::text);
SELECT satisfies_hash_partition(0, 4, 0, NULL);
SELECT satisfies_hash_partition('p139_range'::regclass, 4, 0, NULL);
DROP TABLE p139_range, p139_hash;
DROP OPERATOR CLASS p139_btree_ops USING btree;
DROP OPERATOR CLASS p139_hash_ops USING hash;
DROP OPERATOR CLASS p139_hash_text_ops USING hash;

-- typed tables
CREATE TABLE p139_nothing OF p139_no_such_type;
CREATE TYPE p139_person AS (id int, name text);
CREATE TABLE p139_persons OF p139_person;
CREATE TABLE IF NOT EXISTS p139_persons OF p139_person;
\d p139_persons
ALTER TABLE p139_persons ADD COLUMN comment text;
ALTER TABLE p139_persons DROP COLUMN name;
CREATE TABLE p139_p2 OF p139_person (id WITH OPTIONS PRIMARY KEY, UNIQUE (name));
\d p139_p2
CREATE TABLE p139_p3 OF p139_person (PRIMARY KEY (id), name WITH OPTIONS DEFAULT '');
\d p139_p3
CREATE TABLE p139_p4 OF p139_person (name WITH OPTIONS NOT NULL, name WITH OPTIONS DEFAULT '');
CREATE TABLE p139_p5 OF p139_person (myname WITH OPTIONS NOT NULL);
CREATE TABLE p139_p6 OF p139_person (id WITH OPTIONS GENERATED ALWAYS AS IDENTITY);
CREATE TABLE p139_p7 OF p139_person (id WITH OPTIONS GENERATED ALWAYS AS (1) STORED);
CREATE TABLE p139_p8 PARTITION OF p139_persons (id WITH OPTIONS GENERATED ALWAYS AS IDENTITY) DEFAULT;
CREATE TABLE p139_stuff (id int);
CREATE TABLE p139_p9 OF p139_stuff;
CREATE TYPE p139_enum AS ENUM ('a');
CREATE TABLE p139_p10 OF p139_enum;
INSERT INTO p139_persons VALUES (1, 'test');
CREATE FUNCTION p139_namelen(p139_person) RETURNS int LANGUAGE sql AS $$ SELECT length($1.name) $$;
SELECT id, p139_namelen(p139_persons) FROM p139_persons;
DROP TYPE p139_person RESTRICT;
DROP TYPE p139_person CASCADE;
DROP TABLE p139_stuff;
DROP TYPE p139_enum;

-- pg_get_object_address argument checks
SELECT pg_get_object_address('stone', '{}', '{}');
SELECT pg_get_object_address('table', '{}', '{}');
SELECT pg_get_object_address('table', '{NULL}', '{}');
SELECT pg_get_object_address('index column', '{one}', '{}');
SELECT pg_get_object_address('table column', '{one}', '{}');
SELECT pg_get_object_address('table', '{a,b,c}', '{}');

-- views that use each other
CREATE TABLE p139_t(a int);
CREATE VIEW p139_v2(a) AS SELECT * FROM p139_t;
CREATE VIEW p139_v3 AS SELECT * FROM p139_v2;
CREATE OR REPLACE VIEW p139_v2 AS SELECT * FROM p139_v3;
DROP VIEW p139_v3;
DROP VIEW p139_v3 CASCADE;
DROP TABLE p139_t;

-- DROP OWNED / REASSIGN OWNED of types, and role dependencies
CREATE ROLE p139_u1;
CREATE ROLE p139_u2;
GRANT CREATE ON SCHEMA public TO p139_u1;
SET SESSION AUTHORIZATION p139_u1;
CREATE TYPE p139_enum AS ENUM ('a', 'b');
CREATE TYPE p139_range AS RANGE (subtype = int4);
CREATE TYPE p139_comp AS (a int);
CREATE DOMAIN p139_dom AS int;
RESET SESSION AUTHORIZATION;
DROP ROLE p139_u1;
REASSIGN OWNED BY p139_u1 TO p139_u2;
SELECT typname, typowner::regrole FROM pg_type
  WHERE typname IN ('p139_enum', 'p139_range', 'p139_comp', 'p139_dom') ORDER BY 1;
DROP ROLE p139_u1;
DROP ROLE p139_u2;
DROP OWNED BY p139_u2;
DROP ROLE p139_u2;
REVOKE CREATE ON SCHEMA public FROM p139_u1;
DROP ROLE p139_u1;

-- multirange schema and type privileges
CREATE ROLE p139_mr;
CREATE SCHEMA p139_mr_sch;
SET ROLE p139_mr;
CREATE TYPE p139_mytype AS RANGE (subtype = int4, multirange_type_name = p139_mr_sch.mr_type);
RESET ROLE;
GRANT CREATE ON SCHEMA p139_mr_sch TO p139_mr;
GRANT CREATE ON SCHEMA public TO p139_mr;
SET ROLE p139_mr;
CREATE TYPE p139_mytype AS RANGE (subtype = int4, multirange_type_name = p139_mr_sch.mr_type);
REVOKE USAGE ON TYPE p139_mytype FROM p139_mr;
CREATE TEMP TABLE p139_tt (f1 p139_mr_sch.mr_type[]);
CREATE TABLE p139_tt2 (f1 p139_mytype);
RESET ROLE;
DROP TYPE p139_mytype;
DROP SCHEMA p139_mr_sch;
REVOKE CREATE ON SCHEMA public FROM p139_mr;
DROP ROLE p139_mr;
