-- P1-329: planner wrong results found by qfuzz, over its qf schema.
SET search_path = qf;
-- (1) hashed EXISTS-as-ANY and top-level ANY: UNKNOWN is FALSE (unknownEqFalse)
SELECT count(*) FROM p x21 WHERE (NOT EXISTS (SELECT 1 FROM t1 x23 JOIN t1 x24 ON x23.id=x24.a WHERE x23.a=x21.a)) IS NULL;
EXPLAIN (COSTS OFF) SELECT count(*) FROM p x21 WHERE (NOT EXISTS (SELECT 1 FROM t1 x23 JOIN t1 x24 ON x23.id=x24.a WHERE x23.a=x21.a)) IS NULL;
SELECT count(*) FROM t1 WHERE (a IN (SELECT a FROM t2 WHERE id > 5)) IS NULL;
SELECT count(*) FROM t1 WHERE a IN (SELECT a FROM t2 WHERE id > 5) OR b > 0;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t1 WHERE a IN (SELECT a FROM t2 WHERE id > 5) OR b > 0;
SELECT a IN (SELECT a FROM t2 WHERE id > 5) AS r, count(*) FROM t1 GROUP BY 1 ORDER BY 1;
-- (2) a LATERAL IN subquery whose outer reference ends up in a semi join's
-- qual isn't pulled up (is_simple_subquery)
SELECT count(*) FROM t1 x1, t3 x11 WHERE x1.ts IN (SELECT x11.ts FROM t3 x15 WHERE EXISTS (SELECT 1 FROM t4 x16 WHERE x15.d >= x1.d));
SELECT count(*) FROM t1 x1 WHERE x1.a IN (SELECT x15.a FROM t3 x15 WHERE EXISTS (SELECT 1 FROM t4 x16 WHERE x16.d >= x1.d));
-- ... and its inner joins' ON conjuncts reading the outer side are the semi join's
SELECT count(*) FROM p AS x5 WHERE ((x5.n)::int4 IN (SELECT x7.a AS c0 FROM (t3 AS x7 JOIN t4 AS x8 ON x5.f)));
EXPLAIN (COSTS OFF) SELECT count(*) FROM p AS x5 WHERE ((x5.n)::int4 IN (SELECT x7.a AS c0 FROM (t3 AS x7 JOIN t4 AS x8 ON x5.f)));
SELECT count(*) FROM p AS x5 WHERE x5.n::int4 IN (SELECT x7.a FROM t3 AS x7 JOIN t4 AS x8 ON x8.a = x5.a);
EXPLAIN (COSTS OFF) SELECT count(*) FROM p AS x5 WHERE x5.n::int4 IN (SELECT x7.a FROM t3 AS x7 JOIN t4 AS x8 ON x8.a = x5.a);
SELECT count(*) FROM p AS x5 WHERE x5.n::int4 NOT IN (SELECT x7.id FROM t1 AS x7 JOIN t4 AS x8 ON x8.a = x5.a WHERE x7.id IS NOT NULL);
-- (3) a variable-free qual of a FULL JOIN's side of one table: a gating
-- Result over its scan
SELECT count(*) FROM t4 a FULL JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q ON true;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t4 a FULL JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q ON true;
SELECT count(*) FROM t4 a FULL JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM t4 LIMIT 1)) q ON true;
SELECT count(*) FROM (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q FULL JOIN t4 a ON true;
SELECT count(*) FROM t4 a LEFT JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q ON true;
EXPLAIN (COSTS OFF) SELECT count(*) FROM t4 a LEFT JOIN (SELECT 1 FROM t4 b WHERE (SELECT true FROM e)) q ON true;
SELECT count(*) FROM t4 a FULL JOIN (SELECT 1 FROM t4 b, t3 c WHERE b.a = c.a AND (SELECT true FROM e)) q ON true;
-- (4) a variable-free grouping-set key read elsewhere is a PlaceHolderVar the
-- input computes: NULL for the empty set's row over no input
SELECT length(1::text) FROM t4 WHERE false GROUP BY GROUPING SETS ((1::text), ());
EXPLAIN (COSTS OFF, VERBOSE) SELECT length(1::text) FROM t4 WHERE false GROUP BY GROUPING SETS ((1::text), ());
SELECT length(1::text) FROM t4 GROUP BY GROUPING SETS ((1::text), ());
SELECT length(1::text), 1::text, count(*) FROM t4 WHERE false GROUP BY ROLLUP (1::text);
SELECT length(1::text), 1::text, count(*) FROM t4 GROUP BY ROLLUP (1::text) ORDER BY 1;
EXPLAIN (COSTS OFF, VERBOSE) SELECT length(1::text), 1::text, count(*) FROM t4 GROUP BY ROLLUP (1::text) ORDER BY 1;
SELECT a, length(1::text) FROM t4 WHERE false GROUP BY GROUPING SETS ((a, 1::text), ());
SELECT a, 2 + 1 AS k, (2 + 1) * 10 FROM t4 GROUP BY CUBE (a, 2 + 1) ORDER BY 1, 2;
-- (3b) the gating Result passes its child's columns (a PlaceHolderVar) through
SELECT x9.a, q19.* FROM (p AS x9 FULL JOIN (SELECT true AS c0, x15.a FROM t4 AS x15 WHERE (SELECT (DATE '2024-01-01' = max(DATE '2024-01-01')) AS c0 FROM p AS x16)) AS q19 ON (x9.a = q19.a)) ORDER BY 1, 2, 3;
SELECT count(x9.f) FROM (p AS x9 FULL JOIN (SELECT true AS c0 FROM e AS x15 WHERE (SELECT (DATE '2024-01-01' <> max(DATE '2024-01-01')) AS c0 FROM p AS x16)) AS q19 ON (x9.f = q19.c0));
-- P1-335: plan shapes found by qfuzz.
-- (1) constant window keys: dropped from PARTITION BY, kept but not sorted on in ORDER BY
EXPLAIN (COSTS OFF) SELECT sum(a) OVER (PARTITION BY 'a' ORDER BY DATE '2024-01-01' DESC) FROM t1;
EXPLAIN (COSTS OFF) SELECT sum(a) OVER (PARTITION BY 'a', b ORDER BY d, 1) FROM t1;
EXPLAIN (COSTS OFF) SELECT rank() OVER (ORDER BY 1), a FROM t1 ORDER BY a;
EXPLAIN (COSTS OFF, VERBOSE) SELECT sum(a) OVER (PARTITION BY 'a', b ORDER BY d, 1), rank() OVER (ORDER BY 'x'::text, a) FROM t1;
EXPLAIN (COSTS OFF, VERBOSE) SELECT sum(a) OVER (ORDER BY 1), count(*) OVER (PARTITION BY b ORDER BY 1) FROM t1 ORDER BY 1;
SELECT sum(a) OVER (PARTITION BY 'a', b ORDER BY d, 1), rank() OVER (ORDER BY 'x'::text, a) FROM t1 ORDER BY 1, 2;
-- (2) a LATERAL subquery's unused outputs are nulled, its lateral
-- references still its Memoize keys; explicit joins' alias columns don't
-- count as reads; NULLs keep the column's typmod and collation
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a FROM t1 x, LATERAL (SELECT x.b AS c, y.a AS d FROM t2 y OFFSET 0) q;
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a FROM t1 x LEFT JOIN LATERAL (SELECT x.b + y.a AS c, y.a AS d FROM t2 y WHERE y.id = x.id OFFSET 0) q ON true;
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a, q.d FROM t1 x, LATERAL (SELECT x.b AS c, y.a AS d FROM t2 y OFFSET 0) q;
SELECT count(*), sum(x.a) FROM t1 x, LATERAL (SELECT x.b / 0 AS c, y.a AS d FROM t2 y OFFSET 0) q;
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a, q.c FROM t1 x JOIN (SELECT y.a + 1 AS c, y.b AS d FROM t2 y OFFSET 0) q ON x.a = q.c;
EXPLAIN (COSTS OFF, VERBOSE) SELECT t1.a FROM t1 LEFT JOIN (SELECT * FROM t2 LIMIT 3) q ON true;
-- (3) a subquery scan returning fewer columns than its subquery: kept
-- under Materialize/Memoize/Hash, trivial under a physical-tlist parent
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a FROM t1 x LEFT JOIN (SELECT y.a + 1 AS c, y.b AS d FROM t2 y OFFSET 0) q ON true;
EXPLAIN (COSTS OFF, VERBOSE) SELECT x.a, q.c FROM t1 x LEFT JOIN (SELECT y.a + 1 AS c, random() AS d FROM t2 y OFFSET 0) q ON true;
EXPLAIN (COSTS OFF, VERBOSE) SELECT t1.a FROM t1 LEFT JOIN (SELECT a, b FROM t2 LIMIT 5) q ON q.b > 1;
EXPLAIN (COSTS OFF, VERBOSE) SELECT count(q.c) FROM (SELECT a AS c, b AS d, random() AS e FROM t2 OFFSET 0) q;
EXPLAIN (COSTS OFF) SELECT count(q.c) FROM (SELECT a AS c, b AS d FROM t2 OFFSET 0) q GROUP BY q.c;
EXPLAIN (COSTS OFF, VERBOSE) SELECT count(*) FROM (SELECT y.a + 1 AS c, y.b AS d FROM t2 y OFFSET 0) q;
-- (4) a pulled-up IN's join clause over its correlated output: the subquery
-- scan's Filter, not pushed in as a one-time filter
EXPLAIN (COSTS OFF) SELECT count(*) FROM t1 x1, t3 x11 WHERE x1.ts IN (SELECT x11.ts FROM t3 x15 WHERE EXISTS (SELECT 1 FROM t4 x16 WHERE x15.d >= x1.d));
