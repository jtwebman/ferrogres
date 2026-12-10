-- qfuzz seed 43 query 158: ferrogres error XX000 variable not found in subplan target list
-- ferrogres settings: ["enable_memoize = off", "enable_seqscan = off"]
-- original:
SELECT greatest(NULL::date, x1.d) AS c0 FROM (t4 AS x1 CROSS JOIN LATERAL (SELECT CASE WHEN (1.50 <= sum(DISTINCT abs(x5.n)) FILTER (WHERE (x2.f AND q4.c0))) THEN max(CASE WHEN q4.c0 THEN x5.ts ELSE TIMESTAMP '2024-01-15 00:00:00' END) ELSE (min((x5.d + 30)))::timestamp END AS c0 FROM p AS x2, ((SELECT COALESCE(x1.f, NULLIF(x1.f, x3.f)) AS c0, lower(x3.s) AS c1, x1.f AS c2 FROM e AS x3 WHERE x3.f) AS q4 RIGHT JOIN t2 AS x5 ON (q4.c2 = x5.f)) WHERE (least((x5.d - 1), greatest(x2.d, x1.d)) IS DISTINCT FROM (CASE WHEN x1.f THEN x5.d ELSE x2.d END + 365)) GROUP BY x2.s HAVING bool_and(true) FILTER (WHERE (x2.d <= x5.d))) AS q6) WHERE true;
-- minimized (FerroError):
-- stock: rows; ferrogres: ERROR XX000 variable not found in subplan target list
SELECT DATE '2024-01-01' AS c0 FROM (t4 AS x1 JOIN LATERAL (SELECT TIMESTAMP '2024-01-01 00:00:00' AS c0 FROM p AS x2, ((SELECT x1.f AS c0 FROM e AS x3) AS q4 RIGHT JOIN t2 AS x5 ON x5.f) GROUP BY x2.s HAVING bool_and(true) FILTER (WHERE (x2.d <= x5.d))) AS q6 ON true);
