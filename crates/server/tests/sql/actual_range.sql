-- P1-389: get_actual_variable_range. Rows inserted beyond the histogram's
-- ends after ANALYZE: range estimates read the actual min/max from a btree
-- index (not all-visible: heap visits; after VACUUM: index only), with a
-- descending index, a text column, deleted ends, two-entry histograms.
CREATE TABLE ar (a int, t text, f float8) WITH (autovacuum_enabled = off);
INSERT INTO ar SELECT i, lpad(i::text, 6, '0'), i / 10.0 FROM generate_series(1, 10000) i;
CREATE INDEX ar_a ON ar (a);
CREATE INDEX ar_t ON ar (t);
CREATE INDEX ar_f ON ar (f DESC);
ANALYZE ar;
INSERT INTO ar SELECT i, lpad(i::text, 6, '0'), i / 10.0 FROM generate_series(10001, 11000) i;
INSERT INTO ar SELECT i, lpad(i::text, 6, '0'), i / 10.0 FROM generate_series(-999, 0) i;
EXPLAIN SELECT * FROM ar WHERE a > 10500;
EXPLAIN SELECT * FROM ar WHERE a >= 9000;
EXPLAIN SELECT * FROM ar WHERE a < -500;
EXPLAIN SELECT * FROM ar WHERE a <= 50;
EXPLAIN SELECT * FROM ar WHERE a BETWEEN 10200 AND 10800;
EXPLAIN SELECT * FROM ar WHERE a BETWEEN -800 AND -100;
EXPLAIN SELECT * FROM ar WHERE a BETWEEN -800 AND 10800;
EXPLAIN SELECT * FROM ar WHERE 10500 < a;
EXPLAIN SELECT * FROM ar WHERE t > '010500';
EXPLAIN SELECT * FROM ar WHERE t < '000500';
EXPLAIN SELECT * FROM ar WHERE f > 1050;
EXPLAIN SELECT * FROM ar WHERE f < -50;
EXPLAIN SELECT * FROM ar WHERE f BETWEEN -80 AND 1080;
VACUUM ar;
EXPLAIN SELECT * FROM ar WHERE a > 10500;
EXPLAIN SELECT * FROM ar WHERE a < -500;
EXPLAIN SELECT * FROM ar WHERE a BETWEEN 10200 AND 10800;
DELETE FROM ar WHERE a > 10900 OR a < -900;
EXPLAIN SELECT * FROM ar WHERE a > 10500;
EXPLAIN SELECT * FROM ar WHERE a < -500;
BEGIN;
DELETE FROM ar WHERE a > 10000;
EXPLAIN SELECT * FROM ar WHERE a > 10500;
ROLLBACK;
-- no index on the column: the histogram's ends stay
CREATE TABLE ar2 (a int, b int) WITH (autovacuum_enabled = off);
INSERT INTO ar2 SELECT i, i FROM generate_series(1, 1000) i;
CREATE INDEX ar2_b ON ar2 (b);
ANALYZE ar2;
INSERT INTO ar2 SELECT i, i FROM generate_series(1001, 2000) i;
EXPLAIN SELECT * FROM ar2 WHERE a > 1500;
EXPLAIN SELECT * FROM ar2 WHERE b > 1500;
EXPLAIN SELECT * FROM ar2 WHERE b BETWEEN 1200 AND 1800;
-- a two-entry histogram: both ends replaced
CREATE TABLE ar3 (a int) WITH (autovacuum_enabled = off);
INSERT INTO ar3 VALUES (1), (2), (3);
CREATE INDEX ar3_a ON ar3 (a);
ANALYZE ar3;
INSERT INTO ar3 SELECT i FROM generate_series(4, 400) i;
EXPLAIN SELECT * FROM ar3 WHERE a > 200;
EXPLAIN SELECT * FROM ar3 WHERE a < 2;
-- a join clause's restriction side
EXPLAIN SELECT * FROM ar JOIN ar2 ON ar.a = ar2.b WHERE ar.a > 10500;
