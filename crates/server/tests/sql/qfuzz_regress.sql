-- P1-361: wrong results found by qfuzz (tests/qfuzz-repros), run after
-- difftest's qfuzz schema (qgen::schema_sql) with search_path qf.
-- (a), (b): a pulled-up LATERAL subquery's inner-join quals reading the
-- outer join's other side are the outer join's quals (Join Filter), not
-- a filter above it.
SELECT count(*) FROM (p AS x9 LEFT JOIN LATERAL (SELECT x10.s AS c0 FROM (t2 AS x10 JOIN (SELECT 5 AS c0 FROM e AS x11 WHERE (x9.d <= x11.d)) AS q13 ON true)) AS q17 ON true);
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1.00 AS c0 FROM (p AS x9 LEFT JOIN LATERAL (SELECT x10.s AS c0 FROM (t2 AS x10 JOIN (SELECT 5 AS c0 FROM e AS x11 WHERE (x9.d <= x11.d)) AS q13 ON true)) AS q17 ON true);
SELECT count(*) FROM ((t2 AS x1 LEFT JOIN LATERAL (SELECT 'a' AS c0 FROM (t1 AS x2 JOIN (SELECT x4.b AS c0 FROM t2 AS x3, t2 AS x4 WHERE (('a' > NULLIF(x3.s, x3.s)) AND CASE WHEN x4.f THEN x1.f ELSE (x3.b = x3.b) END)) AS q5 ON true)) AS q6 ON true) JOIN t3 AS x7 ON true);
WITH w1 AS (SELECT 1::int8 AS c0 FROM p AS x4) SELECT count(*), count(q15.c0) FROM (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM (t4 AS x8 LEFT JOIN LATERAL (SELECT 1.00 AS c0 FROM (t4 AS x9 JOIN w1 AS x10 ON (x8.a <> 1))) AS q12 ON true)) AS q15;
-- (c): no Memoize keyed by a clause whose SubPlan reads the outer side
-- too (x4.ts would be no cache key)
SELECT count(*) AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b)) WHERE (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1));
SELECT coalesce(sum(CASE WHEN (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1)) THEN 1 ELSE 0 END), 0::int8) AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b));
EXPLAIN (VERBOSE, COSTS OFF) SELECT count(*) AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b)) WHERE (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1));
-- a semi join whose quals all go to its LHS (IN over a subquery reading
-- only the outer level) with an RHS of two tables: still joined (23-131)
SELECT count(*) FROM (t4 AS x1 JOIN LATERAL (SELECT 'a' AS c0 FROM t4 AS x2, t1 AS x3 WHERE (((x1.d - x3.d))::numeric(12,2) IN (SELECT (x2.a)::numeric(12,2) AS c0 FROM (t2 AS x7 JOIN t4 AS x8 ON true)))) AS q12 ON true);
EXPLAIN (COSTS OFF) SELECT DATE '2024-01-01' AS c0 FROM (t4 AS x1 JOIN LATERAL (SELECT 'a' AS c0 FROM t4 AS x2, t1 AS x3 WHERE (((x1.d - x3.d))::numeric(12,2) IN (SELECT (x2.a)::numeric(12,2) AS c0 FROM (t2 AS x7 JOIN t4 AS x8 ON true)))) AS q12 ON true);
EXPLAIN (COSTS OFF) SELECT count(*) FROM t4 x2, t1 x3 WHERE (DATE '2024-03-01' - x3.d)::numeric(12,2) IN (SELECT x2.a::numeric(12,2) FROM t2 x7 JOIN t4 x8 ON true);
-- (d): a parallel-restricted gating qual (outer Param) leaves its join
-- relation no partial paths; a safe one gates them under the Gather
SET max_parallel_workers_per_gather = 4;
SET parallel_setup_cost = 0;
SET parallel_tuple_cost = 0;
SET min_parallel_table_scan_size = 0;
SET min_parallel_index_scan_size = 0;
SELECT count(*) FROM t1 AS x1 WHERE (NOT EXISTS (SELECT 1::int8 AS c0 FROM t1 AS x2 WHERE (SELECT (max('a') NOT LIKE '') AS c0 FROM (t2 AS x3 JOIN t3 AS x4 ON ((x3.d = x4.d) AND (x1.s IS NULL))))));
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1 AS c0 FROM t1 AS x1 WHERE (NOT EXISTS (SELECT 1::int8 AS c0 FROM t1 AS x2 WHERE (SELECT (max('a') NOT LIKE '') AS c0 FROM (t2 AS x3 JOIN t3 AS x4 ON ((x3.d = x4.d) AND (x1.s IS NULL))))));
SELECT max('a') FROM t2 AS x3 JOIN t3 AS x4 ON x3.d = x4.d AND now() IS NOT NULL;
EXPLAIN (COSTS OFF) SELECT max('a') FROM t2 AS x3 JOIN t3 AS x4 ON x3.d = x4.d AND now() IS NOT NULL;
EXPLAIN (COSTS OFF) SELECT max('a') FROM t2 AS x3 JOIN t3 AS x4 ON x3.d = x4.d AND 1 = 1::int8;
SELECT max('a') FROM t2 AS x3 JOIN t3 AS x4 ON x3.d = x4.d AND current_setting('search_path') = 'x';
EXPLAIN (COSTS OFF) SELECT max('a') FROM t2 AS x3 JOIN t3 AS x4 ON x3.d = x4.d AND random() > 2;
RESET ALL;
-- P1-362: "variable not found in subplan target list".
SET search_path = qf;
-- A UNION ALL arm pulled up into an appendrel reads the outer level: its
-- outer references are the subplan's Params (38-190, 51-144, 60-27).
SELECT count(*) FROM t1 AS x1 WHERE (EXISTS ((SELECT x1.f AS c0 FROM e AS x4) UNION ALL (SELECT true AS c0 FROM t4 AS x5)));
EXPLAIN (VERBOSE, COSTS OFF) SELECT 1::int8 AS c0 FROM t1 AS x1 WHERE (EXISTS ((SELECT x1.f AS c0 FROM e AS x4) UNION ALL (SELECT true AS c0 FROM t4 AS x5)));
SELECT (EXISTS ((SELECT x1.ts AS c0 FROM t1 AS x4) UNION ALL (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM t4 AS x5))) AS c0, count(*) FROM t3 AS x1 GROUP BY 1 ORDER BY 1;
SELECT count(*) FROM t2 AS x6 WHERE (1.00 NOT IN ((SELECT x6.n AS c0 FROM e AS x7) UNION ALL (SELECT 1.00 AS c0 FROM t2 AS x8)));
SELECT count(*) FROM t2 AS x6 WHERE x6.n IN ((SELECT x6.n + x7.n FROM e AS x7) UNION ALL (SELECT x8.n - x6.n FROM t2 AS x8));
-- A grouping set's PlaceHolderVar of a subquery whose FROM list holds a
-- pulled-up subquery's WHERE (an empty RESULT entry) (40-17).
SELECT DATE '2024-01-01' AS c0, count(*) FROM (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM ((SELECT 'a' AS c0 FROM t3 AS x8 WHERE ('a' >= x8.s)) AS q10 LEFT JOIN t2 AS x11 ON true)) AS q14 GROUP BY CUBE (q14.c0) ORDER BY 2;
EXPLAIN (VERBOSE, COSTS OFF) SELECT DATE '2024-01-01' AS c0 FROM (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM ((SELECT 'a' AS c0 FROM t3 AS x8 WHERE ('a' >= x8.s)) AS q10 LEFT JOIN t2 AS x11 ON true)) AS q14 GROUP BY CUBE (q14.c0);
-- Eager aggregation below an outer join whose ON clause reads only its
-- outer side: that column is a grouping key of the partial aggregate
-- (attr_needed at the join's scope) (43-158).
SELECT x2.s, bool_and(x2.d <= x5.d), count(*) FROM p AS x2, (t2 AS x5 LEFT JOIN e AS x3 ON x5.f) GROUP BY x2.s ORDER BY 1;
SELECT count(*) FROM (t4 AS x1 JOIN LATERAL (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM p AS x2, ((SELECT x1.f AS c0 FROM e AS x3) AS q4 RIGHT JOIN t2 AS x5 ON x5.f) GROUP BY x2.s HAVING bool_and(true) FILTER (WHERE (x2.d <= x5.d))) AS q6 ON true);
-- A semi join whose only clause folds to a constant (x = NULL) still
-- relates its LHS and RHS of two tables (38-21: failed to build any
-- 4-way joins).
SELECT 1 AS c0 FROM (SELECT 'a' AS c0 FROM t1 AS x2, p AS x4 WHERE (x2.a = ANY (SELECT NULL::int4 AS c0 FROM (t2 AS x6 JOIN e AS x7 ON true)))) AS q9;
EXPLAIN (COSTS OFF) SELECT 1 FROM t1 AS x2, t3 AS x4 WHERE x2.a = ANY (SELECT NULL::int4 FROM t2 x6 JOIN e x7 ON true);
