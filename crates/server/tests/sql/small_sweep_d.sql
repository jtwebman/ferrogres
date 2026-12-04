-- sqljson: JSON_ARRAY(query) keeps its subquery in view deparse
CREATE VIEW jsa_v AS SELECT JSON_ARRAY(SELECT i FROM (VALUES (1), (2), (NULL), (4)) foo(i) ORDER BY i LIMIT 3 RETURNING jsonb);
SELECT pg_get_viewdef('jsa_v'::regclass, true);
SELECT * FROM jsa_v;
DROP VIEW jsa_v;
CREATE VIEW jsa_v AS SELECT JSON_ARRAY(SELECT '{"a": 1}'::text FORMAT JSON);
SELECT pg_get_viewdef('jsa_v'::regclass, true);
DROP VIEW jsa_v;
CREATE VIEW jsa_v AS SELECT * FROM (VALUES (1), (2)) t1(a) WHERE JSON_ARRAY(SELECT t2.b FROM (VALUES (1), (3)) t2(b) WHERE t2.b = t1.a RETURNING jsonb) = '[]'::jsonb;
SELECT pg_get_viewdef('jsa_v'::regclass, true);
SELECT * FROM jsa_v;
DROP VIEW jsa_v;
CREATE VIEW isj_v AS SELECT NOT ('[]'::text IS JSON ARRAY) AS a, ('{}'::text IS JSON OBJECT) AND true AS b;
SELECT pg_get_viewdef('isj_v'::regclass, true);
SELECT pg_get_viewdef('isj_v'::regclass, false);
DROP VIEW isj_v;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT JSON_ARRAYAGG(i NULL ON NULL RETURNING jsonb) OVER (ORDER BY i DESC) AS ja, row_number() OVER (ORDER BY i) AS rn FROM generate_series(1, 3) i;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT sum(i) OVER (ORDER BY i DESC) AS ja, row_number() OVER (ORDER BY i) AS rn FROM generate_series(1, 3) i;
-- psql: SQL-function body deparse qualifies columns; COPY of a missing table has no position; empty ACL has one dimension
SELECT pg_get_functiondef('information_schema._pg_index_position'::regproc);
SELECT pg_get_functiondef('ts_debug(text)'::regprocedure);
COPY  no_such_table FROM STDIN;
COPY no_such_table TO STDOUT;
BEGIN;
CREATE ROLE zp_owner;
GRANT ALL ON SCHEMA public TO zp_owner;
SET LOCAL ROLE zp_owner;
CREATE TABLE zp_tbl (a int);
REVOKE ALL ON TABLE zp_tbl FROM CURRENT_USER;
SELECT relacl, array_length(relacl, 1) FROM pg_class WHERE relname = 'zp_tbl';
ROLLBACK;
