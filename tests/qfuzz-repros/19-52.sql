-- qfuzz seed 19 query 52: wrong rows [AND EXISTS IS JOIN LIKE NOT NULL]
-- ferrogres settings: ["max_parallel_workers_per_gather = 4; parallel_setup_cost = 0; parallel_tuple_cost = 0; min_parallel_table_scan_size = 0; min_parallel_index_scan_size = 0"]
-- original:
SELECT DISTINCT COALESCE((SELECT (NOT x6.f) AS c0 FROM t3 AS x5, t2 AS x6 WHERE (length('a%') NOT IN (SELECT DISTINCT x7.a AS c0 FROM t2 AS x7, p AS x8 WHERE x8.f)) ORDER BY 1 LIMIT 1), x1.f) AS c0, 1 AS c1 FROM t1 AS x1 WHERE (NOT EXISTS (SELECT COALESCE((x2.id)::text, min(COALESCE(x2.s, x2.s))) AS c0, (max((1 % 7)))::int8 AS c1 FROM t1 AS x2 WHERE (SELECT (max(COALESCE('ba', x3.s)) NOT LIKE '') AS c0 FROM (t2 AS x3 JOIN t3 AS x4 ON ((x3.d = x4.d) AND ((x1.s IS NULL) IS FALSE))) WHERE (NULLIF(10.00, x2.n) NOT IN ((-2.25), 0.25, 0.25)) ORDER BY 1 DESC LIMIT 1) GROUP BY GROUPING SETS ((x2.id), (x2.id), ()) HAVING bool_and(COALESCE(x2.f, x2.f)) FILTER (WHERE x2.f) ORDER BY 1 NULLS FIRST, 2 DESC LIMIT 3 OFFSET 2));
-- minimized (Wrong):
-- stock 53 rows, ferrogres 0 rows
--   - 1  (x53)
SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0; SET min_parallel_table_scan_size = 0; SET min_parallel_index_scan_size = 0;
SELECT 1 AS c0 FROM t1 AS x1 WHERE (NOT EXISTS (SELECT 1::int8 AS c0 FROM t1 AS x2 WHERE (SELECT (max('a') NOT LIKE '') AS c0 FROM (t2 AS x3 JOIN t3 AS x4 ON ((x3.d = x4.d) AND (x1.s IS NULL))))));
