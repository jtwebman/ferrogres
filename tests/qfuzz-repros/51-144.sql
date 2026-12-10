-- qfuzz seed 51 query 144: ferrogres error XX000 variable not found in subplan target list
-- ferrogres settings: ["enable_nestloop = off", "enable_indexscan = off; enable_bitmapscan = off"]
-- original:
SELECT (NOT (EXISTS ((SELECT (x3.id <> x3.b) AS c0, x4.a AS c1, CASE WHEN (x3.s IN ('ab', 'a%', 'z')) THEN COALESCE(x1.ts, x4.ts) ELSE x3.ts END AS c2 FROM t1 AS x4) UNION ALL (SELECT COALESCE(CASE WHEN NULL::bool THEN x1.f ELSE true END, (1.50 IS NOT DISTINCT FROM 0.00)) AS c0, x5.id AS c1, ((x1.ts + INTERVAL '1 day') - INTERVAL '90 minutes') AS c2 FROM t4 AS x5 WHERE x5.f) ORDER BY 1, 2, 3 NULLS FIRST))) AS c0 FROM ((t3 AS x1 FULL JOIN t2 AS x2 ON ((x1.ts = x2.ts) AND (x1.a = x2.id))) RIGHT JOIN t2 AS x3 ON (x1.id = x3.a)) ORDER BY 1 NULLS FIRST;
-- minimized (FerroError):
-- stock: rows; ferrogres: ERROR XX000 variable not found in subplan target list
SELECT (EXISTS ((SELECT x1.ts AS c0 FROM t1 AS x4) UNION ALL (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM t4 AS x5))) AS c0 FROM t3 AS x1;
