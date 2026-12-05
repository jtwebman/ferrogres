-- P1-232: planner fixes for nearly-passing regress files.
-- Expression index statistics in restriction and join selectivity
-- (selfuncs.c examine_variable): an expression matching a column of a
-- non-partial index uses that column's pg_statistic, if the user may
-- read the whole table.
CREATE FUNCTION ps_leak(integer, integer) RETURNS boolean
  AS 'int4lt' LANGUAGE internal IMMUTABLE STRICT;
CREATE OPERATOR <<< (procedure = ps_leak, leftarg = integer,
  rightarg = integer, restrict = scalarltsel);
CREATE TABLE ps_ix AS
  SELECT x AS a, 10001 - x AS b, x % 100 AS c FROM generate_series(1, 10000) x;
CREATE INDEX ON ps_ix (a);
CREATE INDEX ON ps_ix (abs(a));
CREATE INDEX ON ps_ix ((c + 1));
CREATE INDEX ON ps_ix ((b * 2)) WHERE b > 0;
ANALYZE ps_ix;
EXPLAIN SELECT * FROM ps_ix x, ps_ix y WHERE x.a = y.b AND abs(y.a) <<< 5;
EXPLAIN SELECT * FROM ps_ix WHERE abs(a) < 50;
EXPLAIN SELECT * FROM ps_ix WHERE abs(a) <<< 50;
EXPLAIN SELECT * FROM ps_ix WHERE c + 1 = 7;
EXPLAIN SELECT * FROM ps_ix WHERE (c + 1) > 90 AND abs(a) > 100;
EXPLAIN SELECT * FROM ps_ix WHERE b * 2 < 100;
EXPLAIN SELECT * FROM ps_ix x JOIN ps_ix y ON x.c + 1 = y.a;
EXPLAIN SELECT * FROM ps_ix x JOIN ps_ix y ON abs(x.a) = y.b;
EXPLAIN SELECT count(*) FROM ps_ix WHERE c + 1 = 7 GROUP BY a;
-- column privileges only: no expression index statistics
CREATE ROLE ps_user;
GRANT SELECT (a, b, c) ON ps_ix TO ps_user;
SET ROLE ps_user;
EXPLAIN SELECT * FROM ps_ix x, ps_ix y WHERE x.a = y.b AND abs(y.a) <<< 5;
EXPLAIN SELECT * FROM ps_ix WHERE abs(a) < 50;
RESET ROLE;
GRANT SELECT ON ps_ix TO ps_user;
SET ROLE ps_user;
EXPLAIN SELECT * FROM ps_ix WHERE abs(a) < 50;
RESET ROLE;
DROP TABLE ps_ix;
DROP ROLE ps_user;

-- LATERAL functions and JSON_TABLE in the cost-based join search
-- (create_lateral_join_info): the inner side of a nested loop supplying
-- them; JsonExpr costs one operator (cost_qual_eval_walker) and a table
-- function scan rescans at full cost (cost_rescan).
create function ps_rw(int) returns int[] language plpgsql as $$
  declare r int[]; begin r := array[$1, $1]; return r; end; $$ stable;
create function ps_cons(int[]) returns int language plpgsql as $$
  begin return $1[1]; end; $$ stable;
explain (verbose, costs off)
select i, a from (select ps_rw(1) as a offset 0) ss, lateral ps_cons(a) i;
select i, a from (select ps_rw(1) as a offset 0) ss, lateral ps_cons(a) i;
CREATE TABLE ps_t (a int, b int);
INSERT INTO ps_t SELECT g, g % 10 FROM generate_series(1, 1000) g;
ANALYZE ps_t;
EXPLAIN SELECT * FROM ps_t, generate_series(1, ps_t.b) g;
EXPLAIN SELECT * FROM ps_t t1 JOIN ps_t t2 ON t1.a = t2.a, generate_series(1, t2.b) g;
EXPLAIN SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (a int PATH '$')) jt;
EXPLAIN SELECT * FROM JSON_TABLE(jsonb '[1]', '$[*]' COLUMNS (o FOR ORDINALITY, a int PATH '$', b text FORMAT JSON PATH '$')) jt;
EXPLAIN SELECT * FROM generate_series(1, 3) x,
  JSON_TABLE(jsonb '[1, 2]', '$[*] ? (@ <= $x)' PASSING x AS x COLUMNS (a text FORMAT JSON PATH '$')) jt;
SELECT * FROM generate_series(1, 3) x,
  JSON_TABLE(jsonb '[1, 2]', '$[*] ? (@ <= $x)' PASSING x AS x COLUMNS (a text FORMAT JSON PATH '$')) jt;
EXPLAIN SELECT * FROM ps_t, JSON_TABLE(jsonb '[1, 2, 3]', '$[*] ? (@ == $b)' PASSING ps_t.b AS b COLUMNS (v int PATH '$')) jt WHERE ps_t.a < 20;
EXPLAIN SELECT * FROM ps_t, unnest(ARRAY[ps_t.a, ps_t.b]) u WHERE ps_t.a < 5;

-- query_pathkeys of a grouped query (its group_pathkeys, ORDER BY's
-- direction taken by GROUP BY) order a merge join's inputs
-- (select_outer_pathkeys_for_merge, right_merge_direction).
CREATE TABLE ps_mr (col1 int, col2 int, col12 int);
INSERT INTO ps_mr SELECT a.i, b.i, a.i * b.i FROM generate_series(1, 500) a(i), generate_series(1, 5) b(i);
ANALYZE ps_mr;
SET enable_nestloop = off;
SET enable_hashjoin = off;
SET enable_material = off;
EXPLAIN SELECT col12, count(distinct a.col1), count(*) FROM ps_mr a JOIN ps_mr b USING (col12)
  GROUP BY 1 HAVING count(*) > 1 ORDER BY 2 DESC, 1 DESC LIMIT 10;
EXPLAIN SELECT col12, count(*) FROM ps_mr a JOIN ps_mr b USING (col12) GROUP BY 1 ORDER BY 1 DESC;
EXPLAIN SELECT DISTINCT a.col12, a.col1 FROM ps_mr a JOIN ps_mr b USING (col12) ORDER BY 1 DESC;
RESET enable_nestloop;
RESET enable_hashjoin;
RESET enable_material;
-- P1-235: window queries ask the join search for the first window's
-- order (standard_qp_callback window_pathkeys), WindowAgg startup cost
-- (get_windowclause_startup_tuples), consider_startup + the fractional
-- cheapest path under a LIMIT in the join search.
CREATE TABLE ps_w AS
  SELECT x AS u1, (x * 7) % 10000 AS u2, x % 100 AS h FROM generate_series(0, 9999) x;
CREATE UNIQUE INDEX ON ps_w (u1);
CREATE INDEX ON ps_w (h, u2);
ANALYZE ps_w;
EXPLAIN (COSTS OFF) SELECT count(*) OVER (ORDER BY a.u1)
  FROM ps_w a JOIN ps_w b ON a.u1 = b.u2 LIMIT 1;
EXPLAIN (COSTS OFF) SELECT count(*) OVER (ORDER BY a.u1 ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)
  FROM ps_w a JOIN ps_w b ON a.u1 = b.u2 LIMIT 1;
EXPLAIN (COSTS OFF) SELECT count(*) OVER (ORDER BY a.u1 ROWS BETWEEN UNBOUNDED PRECEDING AND 10000 FOLLOWING)
  FROM ps_w a JOIN ps_w b ON a.u1 = b.u2 LIMIT 1;
EXPLAIN SELECT count(*) OVER (PARTITION BY h ORDER BY u2 RANGE BETWEEN UNBOUNDED PRECEDING AND 5 FOLLOWING)
  FROM ps_w LIMIT 1;
EXPLAIN (COSTS OFF) SELECT * FROM ps_w a JOIN ps_w b ON a.u1 = b.u2 LIMIT 1;
EXPLAIN (COSTS OFF) SELECT a.u1 FROM ps_w a JOIN ps_w b ON a.u1 = b.u2 ORDER BY a.u1 LIMIT 1;
SELECT array_agg(i) OVER w FROM generate_series(1,5) i
  WINDOW w AS (ORDER BY i ROWS BETWEEN (('foo' < 'foobar')::integer) PRECEDING AND CURRENT ROW);
-- DISTINCT: a volatile variable-free item makes every row a group, the
-- hashed DISTINCT charges its target again; partial DISTINCT in workers
CREATE FUNCTION ps_vol(a int) RETURNS int AS $$ BEGIN RETURN a; END; $$ LANGUAGE plpgsql VOLATILE PARALLEL SAFE;
EXPLAIN SELECT DISTINCT ps_vol(1) FROM ps_w;
SET parallel_tuple_cost = 0;
SET parallel_setup_cost = 0;
SET min_parallel_table_scan_size = 0;
SET max_parallel_workers_per_gather = 2;
EXPLAIN SELECT DISTINCT h FROM ps_w;
EXPLAIN SELECT DISTINCT ps_vol(1) FROM ps_w;
EXPLAIN SELECT DISTINCT h FROM ps_w WHERE h = 1000;
EXPLAIN (COSTS OFF) SELECT DISTINCT h, u2, h FROM ps_w;
RESET parallel_tuple_cost;
RESET parallel_setup_cost;
RESET min_parallel_table_scan_size;
RESET max_parallel_workers_per_gather;
-- P1-243: constants fold again after subquery pull-up (preprocess_expression
-- follows pull_up_subqueries); a pulled-up WHERE false stays its own qual
EXPLAIN (VERBOSE, COSTS OFF) SELECT s.x FROM (SELECT 1 AS a) s(x) WHERE s.x + 1 = 2;
EXPLAIN (VERBOSE, COSTS OFF) SELECT row(s.*) FROM (SELECT 1 AS a) s;
EXPLAIN (VERBOSE, COSTS OFF) SELECT * FROM (SELECT 1 + 1 AS x) s, generate_series(1, x) g;
EXPLAIN (VERBOSE, COSTS OFF)
  SELECT * FROM (SELECT ntile(s1.x) OVER () AS c FROM (SELECT (SELECT 1) AS x) AS s1) s WHERE s.c = 1;
CREATE TABLE ps_sj (a int UNIQUE, b int, c int UNIQUE);
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT a AS x FROM ps_sj WHERE false) q1,
  (SELECT a AS y FROM ps_sj WHERE false) q2 WHERE q1.x = q2.y;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 1 AS a) s, ps_sj WHERE s.a = 2 AND ps_sj.b = 5;
EXPLAIN (COSTS OFF) SELECT * FROM (SELECT 1 AS a) s, ps_sj WHERE s.a = 1 AND ps_sj.b = 5;
-- whole-row references computed at the scans of a join (t.* in the
-- scan's output, in order of appearance)
CREATE TABLE ps_t (a int, b int);
CREATE TABLE ps_u (x int, y int);
EXPLAIN (VERBOSE, COSTS OFF) SELECT t, u FROM ps_t t, ps_u u WHERE t.a = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t FROM ps_t t JOIN ps_u u ON t.a = u.x ORDER BY t.b;
EXPLAIN (VERBOSE, COSTS OFF) SELECT row_to_json(t) FROM ps_t t JOIN ps_u u ON t.a = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT t FROM ps_t t WHERE EXISTS (SELECT 1 FROM ps_u u WHERE u.x = t.a);
EXPLAIN (VERBOSE, COSTS OFF) SELECT t FROM ps_t t, LATERAL (SELECT t.a + u.x FROM ps_u u) s;
-- a field of an uplevel whole-row reference isn't folded
CREATE FUNCTION ps_q2(t ps_t) RETURNS int AS $$ SELECT t.b $$ LANGUAGE sql IMMUTABLE;
CREATE FUNCTION ps_q2s(t ps_t) RETURNS TABLE(r int) AS $$ SELECT ps_q2(t) OFFSET 0 $$ LANGUAGE sql IMMUTABLE;
EXPLAIN (VERBOSE, COSTS OFF) SELECT x FROM ps_t, ps_q2s(ps_t) f(x);
-- whole-row references of a pulled-up sublink's tables follow its new
-- range table indexes
CREATE TABLE ps_pk (a int PRIMARY KEY, b int);
INSERT INTO ps_pk VALUES (1, 2), (3, 4);
SELECT * FROM ps_pk t1 WHERE t1 = ANY (SELECT t2 FROM ps_pk t2 WHERE t2.a > 1);
SELECT t1 FROM ps_pk t1 WHERE t1 IN (SELECT t2 FROM ps_pk t2);
-- an inheritance parent's members compute its whole row under a join
CREATE TABLE ps_p (a int, b int) PARTITION BY RANGE (a);
CREATE TABLE ps_p1 PARTITION OF ps_p FOR VALUES FROM (0) TO (10);
CREATE TABLE ps_p2 PARTITION OF ps_p FOR VALUES FROM (10) TO (20);
CREATE TABLE ps_ih (a int, b int);
CREATE TABLE ps_ihc () INHERITS (ps_ih);
INSERT INTO ps_ih VALUES (1, 1); INSERT INTO ps_ihc VALUES (2, 1);
INSERT INTO ps_u VALUES (1, 1), (2, 2);
EXPLAIN (VERBOSE, COSTS OFF) SELECT p FROM ps_p p JOIN ps_u u ON p.a = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ih, ih.b FROM ps_ih ih JOIN ps_u u ON ih.a = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ih FROM ps_u u LEFT JOIN ps_ih ih ON ih.a = u.x;
EXPLAIN (VERBOSE, COSTS OFF) SELECT ih, u FROM ps_ih ih, ps_u u WHERE ih.a = u.x AND ih.b = 1;
SELECT ih, u FROM ps_ih ih, ps_u u WHERE ih.a = u.x AND ih.b = 1 ORDER BY 1;
