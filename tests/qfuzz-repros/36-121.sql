-- qfuzz seed 36 query 121: oracle NoREC [BY JOIN LIMIT ORDER TIMESTAMP]
-- ferrogres settings: ["enable_material = off", "enable_memoize = off"]
-- original:
SELECT ((TIMESTAMP '2000-01-01 12:30:00' + INTERVAL '1 day') - INTERVAL '90 minutes') AS c0, COALESCE(('z' || 'ab'), NULLIF('A', x4.s)) AS c1, (SELECT CASE WHEN every(x6.f) FILTER (WHERE (x6.n <> x6.n)) THEN max((x6.a + x6.id)) ELSE min(NULLIF(x6.a, x6.a)) END AS c0 FROM p AS x6 WHERE ((x5.d <= x6.d) OR (x6.a IS NOT NULL)) ORDER BY 1 LIMIT 1) AS c2 FROM (t2 AS x4 JOIN t2 AS x5 ON ((x4.b = x5.b) AND x5.f)) WHERE (((x4.a * 2) % 3) <> (SELECT CASE WHEN x4.f THEN x8.a ELSE x5.id END AS c0 FROM p AS x7, p AS x8 WHERE (greatest(x4.ts, x4.ts) <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1));
-- minimized (Oracle):
-- NoREC on ferrogres:
-- first 1 rows, second 1 rows
--   - 141
--   + 133
-- query 1: SELECT count(*) AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b)) WHERE (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1))
-- query 2: SELECT coalesce(sum(CASE WHEN (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1)) THEN 1 ELSE 0 END), 0::int8) AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b))
SELECT 1 AS c0 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.b = x5.b)) WHERE (x4.a <> (SELECT x5.id AS c0 FROM p AS x8 WHERE (x4.ts <> TIMESTAMP '2000-01-01 00:00:00') ORDER BY 1 LIMIT 1));
