-- qfuzz seed 49 query 184: column typmod [BY EXCEPT ORDER]
-- ferrogres settings: []
-- original:
((SELECT x1.n AS c0, x1.s AS c1, ((x1.b * (-1)) * 2) AS c2 FROM e AS x1 WHERE (x1.id IS NOT DISTINCT FROM x1.id)) EXCEPT (SELECT round(avg(x2.a), 2) AS c0, CASE WHEN (max((x2.d)::timestamp) IS NOT NULL) THEN NULL::text ELSE COALESCE('abc', x2.s) END AS c1, (abs(sum((x2.n)::int4) FILTER (WHERE x2.f)) + (10000000000 - sum((x2.id * 10)))) AS c2 FROM t4 AS x2 GROUP BY x2.s, x2.id) ORDER BY 1, 2 DESC NULLS LAST, 3 DESC NULLS LAST OFFSET 4) EXCEPT (SELECT 10.00 AS c0, left(left(x3.s, 1), 1) AS c1, x3.b AS c2 FROM t2 AS x3 WHERE (EXISTS (SELECT (x4.n)::text AS c0, ((x4.a + 0))::int8 AS c1, substr(lower(x4.s), 1, 2) AS c2 FROM (t2 AS x4 JOIN t2 AS x5 ON (x4.a = x5.a)) WHERE NULLIF(x5.f, (x3.n < (x5.n + x3.n)))))) ORDER BY 1 DESC NULLS LAST, 2, 3 DESC NULLS LAST LIMIT 4;
-- minimized (Typmod):
-- stock columns: ["c0 1700(655366)"]
-- ferrogres columns: ["c0 1700(-1)"]
((SELECT x1.n AS c0 FROM e AS x1) EXCEPT (SELECT 1.00 AS c0 FROM t4 AS x2) ORDER BY 1) EXCEPT (SELECT 10.00 AS c0 FROM t2 AS x3);
