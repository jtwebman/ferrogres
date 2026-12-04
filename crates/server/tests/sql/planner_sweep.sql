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
