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
