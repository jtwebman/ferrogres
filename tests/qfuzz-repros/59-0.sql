-- qfuzz seed 59 query 0: wrong rows [AND CASE DATE ELSE END JOIN LATERAL LEFT NULLIF THEN WHEN]
-- ferrogres settings: ["enable_partitionwise_join = on; enable_partitionwise_aggregate = on", "enable_seqscan = off"]
-- original:
SELECT least(DATE '2024-03-01', least(x7.d, x7.d)) AS c0 FROM ((t2 AS x1 LEFT JOIN LATERAL (SELECT CASE WHEN CASE WHEN x2.f THEN x2.f ELSE x1.f END THEN (q5.c0 * 2) ELSE NULLIF(q5.c0, q5.c0) END AS c0, (COALESCE(x2.s, x1.s) LIKE 'a%') AS c1, NULLIF(substr(x1.s, 1, 2), replace(x1.s, 'a', 'x')) AS c2 FROM (t1 AS x2 JOIN (SELECT x4.b AS c0 FROM t2 AS x3, t2 AS x4 WHERE ((upper('ab') > NULLIF(x3.s, x3.s)) AND CASE WHEN x4.f THEN x1.f ELSE (x3.b = x3.b) END)) AS q5 ON ((x2.b = q5.c0) AND (round((x1.n * x2.n), 2) <> (x2.a)::numeric(12,2)))) WHERE x2.f) AS q6 ON q6.c1) CROSS JOIN t3 AS x7);
-- minimized (Wrong):
-- stock 1200 rows, ferrogres 0 rows
--   - 1999-12-31  (x160)
--   - 2000-01-01  (x40)
--   - 2023-12-31  (x40)
--   - 2024-01-01  (x40)
--   - 2024-01-02  (x80)
--   - 2024-01-15  (x120)
--   - 2024-02-29  (x80)
--   - 2024-03-01  (x640)
SELECT least(DATE '2024-03-01', least(x7.d, x7.d)) AS c0 FROM ((t2 AS x1 LEFT JOIN LATERAL (SELECT 'a' AS c0 FROM (t1 AS x2 JOIN (SELECT x4.b AS c0 FROM t2 AS x3, t2 AS x4 WHERE (('a' > NULLIF(x3.s, x3.s)) AND CASE WHEN x4.f THEN x1.f ELSE (x3.b = x3.b) END)) AS q5 ON true)) AS q6 ON true) JOIN t3 AS x7 ON true);
