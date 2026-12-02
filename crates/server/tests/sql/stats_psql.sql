-- P1-115: psql's \d "Statistics objects:" footer and \dX.
CREATE TABLE ab1 (a INTEGER, b INTEGER, c TIMESTAMP, d TIMESTAMPTZ);
CREATE STATISTICS ab1_a_b_stats ON a, b FROM ab1;
CREATE STATISTICS ab1_b_c_stats (ndistinct, mcv) ON b, c FROM ab1;
CREATE STATISTICS ab1_expr_stats ON (a + b) FROM ab1;
CREATE STATISTICS ab1_mix_stats (dependencies) ON a, (b * 2), (lower(c::text)) FROM ab1;
CREATE STATISTICS ab1_only_expr ON (a % 5), (abs(b)) FROM ab1;
ALTER STATISTICS ab1_b_c_stats SET STATISTICS 0;
ALTER STATISTICS ab1_expr_stats SET STATISTICS 500;
COMMENT ON STATISTICS ab1_a_b_stats IS 'my stats';
\d ab1
\d+ ab1
\dX
\dX+
\dX ab1_a*
\dX+ *expr*
\dX public.ab1_b_c_stats
\dX nosuch
CREATE SCHEMA stx;
CREATE TABLE stx.t (x int, y int);
CREATE STATISTICS stx.t_stats ON x, y FROM stx.t;
\d stx.t
\dX stx.*
\dX *.t_stats
SET search_path = stx, public;
\dX
\d t

-- LIKE ... INCLUDING STATISTICS and rebuilt statistics objects
CREATE TABLE stx_p1 (a int, b int, c text);
CREATE STATISTICS stx_p1_s1 (ndistinct, dependencies) ON a, b FROM stx_p1;
CREATE STATISTICS stx_p1_s2 ON (a+b), c FROM stx_p1;
CREATE TABLE stx_p2 (LIKE stx_p1 INCLUDING STATISTICS);
\d stx_p2
ALTER TABLE stx_p1 ALTER COLUMN a TYPE bigint;
\d stx_p1
DROP TABLE stx_p1, stx_p2;
