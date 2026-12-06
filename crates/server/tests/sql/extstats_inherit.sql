-- P1-271: appendrel parents' inherited statistics in estimates, virtual
-- generated columns in statistics expressions, array element statistics,
-- outer-join clause order, partitionwise memoize costs.

-- inheritance parent: inherited column and extended statistics
CREATE TABLE stxdinh(a int, b int);
CREATE TABLE stxdinh1() INHERITS(stxdinh);
CREATE TABLE stxdinh2() INHERITS(stxdinh);
INSERT INTO stxdinh SELECT mod(a,50), mod(a,100) FROM generate_series(0, 1999) a;
INSERT INTO stxdinh1 SELECT mod(a,100), mod(a,100) FROM generate_series(0, 999) a;
INSERT INTO stxdinh2 SELECT mod(a,100), mod(a,100) FROM generate_series(0, 999) a;
VACUUM ANALYZE stxdinh, stxdinh1, stxdinh2;
EXPLAIN SELECT a, b FROM stxdinh* GROUP BY 1, 2;
EXPLAIN SELECT a, b FROM stxdinh* WHERE a = 0 AND b = 0;
CREATE STATISTICS stxdinh ON a, b FROM stxdinh;
VACUUM ANALYZE stxdinh, stxdinh1, stxdinh2;
EXPLAIN SELECT a, b FROM stxdinh* GROUP BY 1, 2;
EXPLAIN SELECT a, b FROM ONLY stxdinh GROUP BY 1, 2;
EXPLAIN SELECT * FROM stxdinh t1 JOIN stxdinh t2 ON t1.a = t2.a;
DROP TABLE stxdinh, stxdinh1, stxdinh2;

-- a plain table's scan computing a whole-row Var keeps its own statistics
CREATE TABLE p1271_t (a int, b int);
INSERT INTO p1271_t SELECT g, g % 10 FROM generate_series(1, 1000) g;
ANALYZE p1271_t;
CREATE TABLE p1271_u (x int, y int);
EXPLAIN SELECT t, u FROM p1271_t t, p1271_u u WHERE t.a = u.x;
DROP TABLE p1271_t, p1271_u;

-- partitioned table with one partition
CREATE TABLE stxdinp(i int, a int, b int) PARTITION BY RANGE (i);
CREATE TABLE stxdinp1 PARTITION OF stxdinp FOR VALUES FROM (1) TO (100);
INSERT INTO stxdinp SELECT 1, a/100, a/100 FROM generate_series(1, 999) a;
CREATE STATISTICS stxdinp ON (a + 1), a, b FROM stxdinp;
VACUUM ANALYZE stxdinp;
EXPLAIN SELECT a, b FROM stxdinp GROUP BY 1, 2;
DROP TABLE stxdinp;

-- statistics on virtual generated columns
CREATE TABLE virtual_gen_stats (a int, b int, c int GENERATED ALWAYS AS (2*a), d int GENERATED ALWAYS AS (a+b));
INSERT INTO virtual_gen_stats SELECT mod(i,10), mod(i,10) FROM generate_series(1,100) s(i);
CREATE STATISTICS virtual_gen_stats_1 (mcv) ON c, (3*b), d, (d-2*a) FROM virtual_gen_stats;
ANALYZE virtual_gen_stats;
SELECT expr, null_frac, n_distinct, most_common_vals FROM pg_stats_ext_exprs WHERE statistics_name = 'virtual_gen_stats_1' ORDER BY expr;
EXPLAIN SELECT * FROM virtual_gen_stats WHERE c = 0 AND (3*b) = 0;
EXPLAIN SELECT * FROM virtual_gen_stats WHERE d = 0 AND (d-2*a) = 0;
DROP TABLE virtual_gen_stats;

-- array element statistics (row estimates only: a qual's cost doesn't
-- use the average element count yet)
CREATE FUNCTION est_rows(text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
  FOR ln IN EXECUTE format('explain %s', $1) LOOP
    RETURN (regexp_match(ln, 'rows=(\d+)'))[1]::int;
  END LOOP;
END $$;
CREATE TABLE arr_stats (a int, ia int[], ta text[]);
INSERT INTO arr_stats SELECT mod(i,100), array[mod(i,25), mod(i,7)], array[(mod(i,5))::text]
  FROM generate_series(1,5000) s(i);
INSERT INTO arr_stats VALUES (1, '{}', NULL), (2, '{NULL,3}', '{a,NULL}');
ANALYZE arr_stats;
SELECT attname, most_common_elems, most_common_elem_freqs, elem_count_histogram FROM pg_stats WHERE tablename = 'arr_stats' ORDER BY attname;
SELECT est_rows('SELECT * FROM arr_stats WHERE 4 = ANY(ia)');
SELECT est_rows('SELECT * FROM arr_stats WHERE 4 <> ALL(ia)');
SELECT est_rows('SELECT * FROM arr_stats WHERE 99 = ANY(ia)');
SELECT est_rows('SELECT * FROM arr_stats WHERE NULL::int = ANY(ia)');
SELECT est_rows('SELECT * FROM arr_stats WHERE ia @> ''{4}''');
SELECT est_rows('SELECT * FROM arr_stats WHERE ia @> ''{4,3}''');
SELECT est_rows('SELECT * FROM arr_stats WHERE ia && ''{4,3,99}''');
SELECT est_rows('SELECT * FROM arr_stats WHERE ta @> ''{1}''');
SELECT est_rows('SELECT * FROM arr_stats WHERE a = ANY (ARRAY[4,5]) AND 4 = ANY(ia)');
CREATE STATISTICS arr_stats_e ON (ia || ia) FROM arr_stats;
ANALYZE arr_stats;
SELECT most_common_elems, most_common_elem_freqs FROM pg_stats_ext_exprs WHERE statistics_name = 'arr_stats_e';
DROP TABLE arr_stats;
DROP FUNCTION est_rows(text);

-- set-aside outer-join clauses come back last
CREATE TABLE sb_1 AS SELECT gs % 10 AS x, gs % 10 AS y FROM generate_series(1, 1000) AS gs;
CREATE TABLE sb_2 AS SELECT gs % 49 AS x, gs % 51 AS y FROM generate_series(1, 1000) AS gs;
ANALYZE sb_1, sb_2;
SET enable_nestloop = off;
SET enable_mergejoin = off;
EXPLAIN (COSTS OFF) SELECT FROM sb_1 LEFT JOIN sb_2 ON (sb_2.x=sb_1.x) AND (sb_1.x=sb_2.x) AND (sb_1.y=sb_2.y);
EXPLAIN (COSTS OFF) SELECT FROM sb_1 RIGHT JOIN sb_2 ON (sb_2.x=sb_1.x) AND sb_1.y < sb_2.y AND (sb_1.y=sb_2.y);
RESET enable_nestloop;
RESET enable_mergejoin;
DROP TABLE sb_1, sb_2;

-- partitionwise join: child memoize keys and loop counts are the parents'
SET enable_partitionwise_join = on;
SET enable_hashjoin = off;
SET enable_mergejoin = off;
SET enable_seqscan = off;
SET enable_material = off;
SET enable_bitmapscan = off;
CREATE TABLE prt (a int) PARTITION BY RANGE(a);
CREATE TABLE prt_p1 PARTITION OF prt FOR VALUES FROM (0) TO (10);
CREATE TABLE prt_p2 PARTITION OF prt FOR VALUES FROM (10) TO (20);
INSERT INTO prt VALUES (0), (0), (0), (0), (10), (10), (10), (10);
CREATE INDEX iprt_p1_a ON prt_p1 (a);
CREATE INDEX iprt_p2_a ON prt_p2 (a);
ANALYZE prt;
EXPLAIN SELECT * FROM prt t1 INNER JOIN prt t2 ON t1.a = t2.a;
RESET ALL;
DROP TABLE prt;

-- a statistics rebuild by ALTER TABLE skips the schema CREATE check
CREATE ROLE regress_p1271;
CREATE SCHEMA p1271;
GRANT USAGE, CREATE ON SCHEMA p1271 TO regress_p1271;
CREATE TABLE p1271.tbl (a int, b int);
ALTER TABLE p1271.tbl OWNER TO regress_p1271;
SET SESSION AUTHORIZATION regress_p1271;
CREATE STATISTICS p1271.st ON a, b FROM p1271.tbl;
RESET SESSION AUTHORIZATION;
REVOKE CREATE ON SCHEMA p1271 FROM regress_p1271;
SET SESSION AUTHORIZATION regress_p1271;
ALTER TABLE p1271.tbl ALTER COLUMN a TYPE bigint;
RESET SESSION AUTHORIZATION;
SELECT stxname FROM pg_statistic_ext WHERE stxrelid = 'p1271.tbl'::regclass;
DROP SCHEMA p1271 CASCADE;
DROP ROLE regress_p1271;
