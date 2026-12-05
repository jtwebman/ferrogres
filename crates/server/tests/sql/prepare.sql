-- P1-93: SQL PREPARE / EXECUTE / DEALLOCATE and pg_prepared_statements
-- (upstream prepare.sql cases over small tables), compared with stock.

SELECT name, statement, parameter_types, result_types FROM pg_prepared_statements;

PREPARE q1 AS SELECT 1 AS a;
EXECUTE q1;
SELECT name, statement, parameter_types, result_types, from_sql, generic_plans, custom_plans FROM pg_prepared_statements;
-- should fail
PREPARE q1 AS SELECT 2;
-- should succeed
DEALLOCATE q1;
PREPARE q1 AS SELECT 2;
EXECUTE q1;
PREPARE q2 AS SELECT 2 AS b;
SELECT name, statement, parameter_types, result_types FROM pg_prepared_statements ORDER BY name;
DEALLOCATE PREPARE q1;
SELECT name FROM pg_prepared_statements;
DEALLOCATE PREPARE q2;
SELECT name FROM pg_prepared_statements;
DEALLOCATE q2;
DEALLOCATE ALL;
EXECUTE nonesuch;
EXECUTE nonesuch(1);

create table pt (unique1 int, string4 text, four int, ten int, odd int, stringu1 text);
insert into pt select i, (array['AAAAxx','HHHHxx','OOOOxx','VVVVxx'])[1 + i % 4], i % 4, i % 10, i % 2, 'S' || i from generate_series(1, 50) i;

-- parameterized queries
PREPARE q2(text) AS
	SELECT string4, count(*) FROM pt WHERE string4 = $1 GROUP BY 1;
EXECUTE q2('HHHHxx');
EXECUTE q2(1);
PREPARE q3(text, int, float, boolean, smallint) AS
	SELECT * FROM pt WHERE string4 = $1 AND (four = $2 OR
	ten = $3::bigint OR true = $4 OR odd = $5::int)
	ORDER BY unique1;
EXECUTE q3('AAAAxx', 5::smallint, 10.5::float, false, 4::bigint);
-- too few params
EXECUTE q3('bool');
-- too many params
EXECUTE q3('bytea', 5::smallint, 10.5::float, false, 4::bigint, true);
-- wrong param types
EXECUTE q3(5::smallint, 10.5::float, false, 4::bigint, 'bytea');
-- invalid type
PREPARE q4(nonexistenttype) AS SELECT $1;
-- no params but arguments
PREPARE q4a AS SELECT 1;
EXECUTE q4a(1);

-- unknown or unspecified parameter types
PREPARE q6 AS SELECT * FROM pt WHERE unique1 = $1 AND stringu1 = $2;
EXECUTE q6(3, 'S3');
PREPARE q7(unknown) AS SELECT * FROM pt WHERE stringu1 = $1;
PREPARE q9 AS SELECT $1;
PREPARE q9a AS SELECT $1 = $1;
PREPARE q9b(int) AS SELECT $1, $2;
EXECUTE q9b(1, 'x');
PREPARE q9c AS SELECT $2;
PREPARE q9d(int, int) AS SELECT $1 + $2, $1::text || 'x';
EXECUTE q9d(2, 3);
PREPARE q9e AS SELECT $1::int, $1::text;

-- DML statements
PREPARE q8 AS UPDATE pt SET stringu1 = $2 WHERE unique1 = $1 RETURNING unique1, stringu1;
EXECUTE q8(1, 'new');
PREPARE q10 AS INSERT INTO pt (unique1, string4) VALUES ($1, $2);
EXECUTE q10(100, 'ins');
PREPARE q11 AS DELETE FROM pt WHERE unique1 = $1;
EXECUTE q11(100);
EXECUTE q11(100);
SELECT count(*) FROM pt;
PREPARE q12 AS VALUES ($1::int, 2);
EXECUTE q12(7);

SELECT name, statement, parameter_types, result_types, from_sql FROM pg_prepared_statements ORDER BY name;

-- plan_cache_mode and the plan counters
PREPARE q13(int) AS SELECT count(*) FROM pt WHERE unique1 < $1;
EXECUTE q13(5);
EXECUTE q13(10);
SELECT name, generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q13';
SET plan_cache_mode = force_generic_plan;
EXECUTE q13(20);
EXECUTE q13(30);
SELECT name, generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q13';
SET plan_cache_mode = force_custom_plan;
EXECUTE q13(40);
SELECT name, generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q13';
RESET plan_cache_mode;
-- no parameters: always the generic plan
PREPARE q14 AS SELECT count(*) FROM pt;
EXECUTE q14;
EXECUTE q14;
SELECT name, generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q14';
-- the generic plan after five custom plans
PREPARE q15(int) AS SELECT count(*) FROM pt WHERE unique1 < $1;
EXECUTE q15(1);
EXECUTE q15(2);
EXECUTE q15(3);
EXECUTE q15(4);
EXECUTE q15(5);
EXECUTE q15(6);
EXECUTE q15(7);
SELECT name, generic_plans, custom_plans FROM pg_prepared_statements WHERE name = 'q15';

-- EXPLAIN EXECUTE
SET plan_cache_mode = force_custom_plan;
EXPLAIN (costs off) EXECUTE q13(5);
SET plan_cache_mode = force_generic_plan;
EXPLAIN (costs off) EXECUTE q13(5);
RESET plan_cache_mode;
EXPLAIN (costs off) EXECUTE q3('AAAAxx', 5, 10.5, false, 4);

-- invalidation after DDL
PREPARE q16 AS SELECT * FROM pt WHERE unique1 = 3;
EXECUTE q16;
ALTER TABLE pt ADD COLUMN extra int DEFAULT 5;
EXECUTE q16;
PREPARE q17 AS SELECT unique1 FROM pt WHERE unique1 = 3;
ALTER TABLE pt RENAME COLUMN unique1 TO u1;
EXECUTE q17;
ALTER TABLE pt RENAME COLUMN u1 TO unique1;
EXECUTE q17;
PREPARE q18 AS SELECT * FROM pt WHERE unique1 = 3;
DROP TABLE pt;
EXECUTE q18;
create table pt (unique1 int, string4 text, four int, ten int, odd int, stringu1 text);
insert into pt select i, (array['AAAAxx','HHHHxx','OOOOxx','VVVVxx'])[1 + i % 4], i % 4, i % 10, i % 2, 'S' || i from generate_series(1, 20) i;
EXECUTE q18;
SELECT name FROM pg_prepared_statements WHERE name = 'q18';

-- create table as execute
PREPARE q5(int) AS SELECT unique1, string4 FROM pt WHERE unique1 = $1 OR four = $1 ORDER BY unique1;
CREATE TEMPORARY TABLE q5_prep_results AS EXECUTE q5(2);
SELECT * FROM q5_prep_results;
CREATE TEMPORARY TABLE q5_prep_nodata AS EXECUTE q5(2) WITH NO DATA;
SELECT * FROM q5_prep_nodata;

-- statements survive an aborted transaction; DEALLOCATE inside it
BEGIN;
PREPARE q19 AS SELECT 19;
SELECT 1/0;
ROLLBACK;
EXECUTE q19;
DEALLOCATE ALL;
SELECT name FROM pg_prepared_statements;

-- run-time partition pruning of prepared statements (partition_prune.sql
-- PREPARE cases, EXPLAIN without ANALYZE)
set plan_cache_mode = force_generic_plan;
create table ab (a int not null, b int not null) partition by list (a);
create table ab_a2 partition of ab for values in(2) partition by list (b);
create table ab_a2_b1 partition of ab_a2 for values in (1);
create table ab_a2_b2 partition of ab_a2 for values in (2);
create table ab_a2_b3 partition of ab_a2 for values in (3);
create table ab_a1 partition of ab for values in(1) partition by list (b);
create table ab_a1_b1 partition of ab_a1 for values in (1);
create table ab_a1_b2 partition of ab_a1 for values in (2);
create table ab_a1_b3 partition of ab_a1 for values in (3);
create table ab_a3 partition of ab for values in(3) partition by list (b);
create table ab_a3_b1 partition of ab_a3 for values in (1);
create table ab_a3_b2 partition of ab_a3 for values in (2);
create table ab_a3_b3 partition of ab_a3 for values in (3);
insert into ab select a, b from generate_series(1, 3) a, generate_series(1, 3) b;
prepare ab_q1 (int, int, int) as
select * from ab where a between $1 and $2 and b <= $3;
explain (costs off) execute ab_q1 (2, 2, 3);
explain (costs off) execute ab_q1 (1, 2, 3);
execute ab_q1 (2, 2, 3);
deallocate ab_q1;
-- after optimizer pruning
prepare ab_q1 (int, int) as
select a from ab where a between $1 and $2 and b < 3;
explain (costs off) execute ab_q1 (2, 2);
explain (costs off) execute ab_q1 (2, 4);
execute ab_q1 (2, 4);
create table listp (a int, b int) partition by list (a);
create table listp_1 partition of listp for values in(1) partition by list (b);
create table listp_1_1 partition of listp_1 for values in(1);
create table listp_2 partition of listp for values in(2) partition by list (b);
create table listp_2_1 partition of listp_2 for values in(2);
prepare q1 (int,int) as select * from listp where b in ($1,$2);
explain (costs off) execute q1 (1,1);
explain (costs off) execute q1 (2,2);
explain (costs off) execute q1 (0,0);
set plan_cache_mode = force_custom_plan;
explain (costs off) execute q1 (1,1);
reset plan_cache_mode;

-- the extended protocol shares the statement map (psql \parse, \bind_named)
SELECT $1::int + 1 AS r \parse s1
\bind_named s1 41 \g
EXECUTE s1(1);
SELECT name, statement, parameter_types, result_types, from_sql FROM pg_prepared_statements ORDER BY name;
\parse s1
SELECT 2 AS two \parse s2
\bind_named s2 \g
PREPARE s3(int) AS SELECT $1 * 2 AS dbl;
\bind_named s3 21 \g
DEALLOCATE s1;
\bind_named s1 1 \g
\bind_named s3 abc \g
SELECT $1, $2::text \parse s4
\bind_named s4 7 x \g
select * from ab where a = $1 and b = $2 \parse s5
\bind_named s5 2 3 \g
EXPLAIN (costs off) EXECUTE s5(2, 3);
DEALLOCATE ALL;
-- planned at the first EXECUTE, with the settings then, not at PREPARE
CREATE TABLE lazy_plan (id int primary key, data int);
INSERT INTO lazy_plan SELECT g, g FROM generate_series(1, 100) g;
CREATE INDEX lazy_plan_data ON lazy_plan (data);
PREPARE lazy1 AS SELECT * FROM lazy_plan WHERE data = 34 ORDER BY id, data;
SET enable_seqscan = false;
EXPLAIN (costs off) EXECUTE lazy1;
RESET enable_seqscan;
DROP TABLE lazy_plan CASCADE;
