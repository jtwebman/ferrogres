-- plan_cluster_use_sort: CLUSTER/REPACK pick an index scan or a seq scan
-- and sort by cost (VERBOSE says which)
CREATE TABLE cs_big (a int, b text);
INSERT INTO cs_big SELECT (i * 7919) % 50000, 'row ' || i FROM generate_series(1, 50000) i;
CREATE INDEX cs_big_a ON cs_big (a);
ANALYZE cs_big;
-- unordered and cached: the index scan
CLUSTER VERBOSE cs_big USING cs_big_a;
-- unordered and not cached: seq scan and sort
SET effective_cache_size = '1MB';
UPDATE cs_big SET a = (a * 7919) % 50000;
VACUUM ANALYZE cs_big;
CLUSTER VERBOSE cs_big USING cs_big_a;
SELECT a, b FROM cs_big LIMIT 5;
SELECT count(*) FROM (SELECT a, lag(a) OVER () AS l FROM cs_big) s WHERE l > a;
-- now well correlated: the index scan wins
ANALYZE cs_big;
CLUSTER VERBOSE cs_big;
REPACK (VERBOSE) cs_big USING INDEX cs_big_a;
SELECT count(*) FROM (SELECT a, lag(a) OVER () AS l FROM cs_big) s WHERE l > a;
-- a table made in order
CREATE TABLE cs_ord AS SELECT i AS a, repeat('x', 20) AS b FROM generate_series(1, 20000) i;
CREATE INDEX cs_ord_a ON cs_ord (a);
ANALYZE cs_ord;
CLUSTER VERBOSE cs_ord USING cs_ord_a;
-- small tables, analyzed or not
CREATE TABLE cs_small (a int, b text);
INSERT INTO cs_small VALUES (3, 'c'), (1, 'a'), (2, 'b'), (5, 'e'), (4, 'd');
CREATE INDEX cs_small_a ON cs_small (a);
CLUSTER VERBOSE cs_small USING cs_small_a;
SELECT * FROM cs_small;
ANALYZE cs_small;
REPACK (VERBOSE) cs_small USING INDEX cs_small_a;
SELECT * FROM cs_small;
-- an expression index on the big unordered table
CREATE TABLE cs_expr AS SELECT (i * 7919) % 50000 AS a FROM generate_series(1, 50000) i;
CREATE INDEX cs_expr_neg ON cs_expr ((-a));
ANALYZE cs_expr;
CLUSTER VERBOSE cs_expr USING cs_expr_neg;
SELECT a FROM cs_expr LIMIT 3;
RESET effective_cache_size;
CLUSTER VERBOSE cs_expr;
-- a small maintenance_work_mem: an external sort costs more
SET effective_cache_size = '1MB';
SET maintenance_work_mem = '1MB';
CREATE TABLE cs_wide AS SELECT (i * 7919) % 50000 AS a, repeat('y', 200) AS b FROM generate_series(1, 50000) i;
CREATE INDEX cs_wide_a ON cs_wide (a);
ANALYZE cs_wide;
CLUSTER VERBOSE cs_wide USING cs_wide_a;
SELECT count(*) FROM (SELECT a, lag(a) OVER () AS l FROM cs_wide) s WHERE l > a;
RESET maintenance_work_mem;
RESET effective_cache_size;
-- gist: always the index scan
CREATE TABLE cs_gist AS SELECT point((i * 7919) % 1000, i % 37) AS p FROM generate_series(1, 5000) i;
CREATE INDEX cs_gist_p ON cs_gist USING gist (p);
ANALYZE cs_gist;
CLUSTER VERBOSE cs_gist USING cs_gist_p;
SET enable_indexscan = off;
CLUSTER VERBOSE cs_gist;
-- index scans off: sort
CLUSTER VERBOSE cs_ord;
SELECT count(*) FROM (SELECT a, lag(a) OVER () AS l FROM cs_ord) s WHERE l > a;
RESET enable_indexscan;
DROP TABLE cs_big, cs_ord, cs_small, cs_expr, cs_wide, cs_gist;
