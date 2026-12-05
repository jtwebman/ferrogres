-- Extended statistics in the planner's row estimates: functional
-- dependencies, MCV lists (AND, OR, IN, NOT, NULL tests), ndistinct for
-- GROUP BY, statistics on expressions
CREATE FUNCTION est(q text) RETURNS int LANGUAGE plpgsql AS $$
DECLARE ln text;
BEGIN
  FOR ln IN EXECUTE 'EXPLAIN ' || q LOOP
    RETURN (regexp_match(ln, 'rows=(\d*)'))[1]::int;
  END LOOP;
END $$;
CREATE TABLE xfd (filler1 text, a int, b text, c int) WITH (autovacuum_enabled = off);
INSERT INTO xfd (a, b, c, filler1) SELECT mod(i, 100), mod(i, 50), mod(i, 25), i FROM generate_series(1, 5000) s(i);
ANALYZE xfd;
SELECT est('SELECT * FROM xfd WHERE a = 1 AND b = ''1''');
CREATE STATISTICS xfd_s (dependencies) ON a, b, c FROM xfd;
ANALYZE xfd;
SELECT est('SELECT * FROM xfd WHERE a = 1 AND b = ''1''');
SELECT est('SELECT * FROM xfd WHERE a = 1 AND b = ''1'' AND c = 1');
SELECT est('SELECT * FROM xfd WHERE a IN (1, 51) AND b IN (''1'', ''2'')');
SELECT est('SELECT * FROM xfd WHERE (a = 1 OR a = 51) AND (b = ''1'' OR b = ''2'')');
SELECT est('SELECT * FROM xfd WHERE a = ANY (ARRAY[1, 51]) AND b = ANY (ARRAY[''1'', ''2'']) AND c = 1');
SELECT est('SELECT * FROM xfd WHERE a = 1 AND b = ''1'' AND c > 0');
EXPLAIN SELECT * FROM xfd WHERE a = 1 AND b = '1';
CREATE TABLE xmcv (filler1 text, a int, b varchar, c int, d text) WITH (autovacuum_enabled = off);
INSERT INTO xmcv (a, b, c, filler1) SELECT mod(i, 100), mod(i, 50), mod(i, 25), i FROM generate_series(1, 5000) s(i);
CREATE STATISTICS xmcv_s (mcv) ON a, b, c FROM xmcv;
ANALYZE xmcv;
SELECT est('SELECT * FROM xmcv WHERE a = 1 AND b = ''1''');
SELECT est('SELECT * FROM xmcv WHERE a < 1 AND b < ''1''');
SELECT est('SELECT * FROM xmcv WHERE a = 1 OR b = ''1'' OR c = 1');
SELECT est('SELECT * FROM xmcv WHERE (a = 1 AND b = ''1'') OR (c = 2)');
SELECT est('SELECT * FROM xmcv WHERE a IN (1, 2, 51, 52) AND b = ANY (ARRAY[''1'', ''2''])');
SELECT est('SELECT * FROM xmcv WHERE NOT (a = 1 AND b = ''1'')');
SELECT est('SELECT * FROM xmcv WHERE a IS NULL AND b IS NOT NULL');
SELECT est('SELECT * FROM xmcv WHERE a = 1 AND b = ''1'' AND d IS NULL');
CREATE TABLE xnd (filler1 text, a int, b int, c int, d int) WITH (autovacuum_enabled = off);
INSERT INTO xnd (a, b, c, filler1) SELECT mod(i, 13), mod(i, 17), mod(i, 19), i FROM generate_series(1, 1000) s(i);
ANALYZE xnd;
SELECT est('SELECT count(*) FROM xnd GROUP BY a, b');
CREATE STATISTICS xnd_s ON a, b, c FROM xnd;
ANALYZE xnd;
SELECT est('SELECT count(*) FROM xnd GROUP BY a, b');
SELECT est('SELECT count(*) FROM xnd GROUP BY a, b, c, d');
SELECT est('SELECT count(*) FROM xnd GROUP BY ctid, a, b');
SELECT est('SELECT count(*) FROM xnd GROUP BY a, b, (a + 1)');
SELECT est('SELECT DISTINCT a, b FROM xnd');
DROP STATISTICS xnd_s;
CREATE STATISTICS xnd_s (ndistinct) ON (a + 1), (b + 100), (2 * c) FROM xnd;
ANALYZE xnd;
SELECT est('SELECT count(*) FROM xnd GROUP BY (a + 1), (b + 100)');
SELECT est('SELECT count(*) FROM xnd GROUP BY (a + 1), (b + 100), (2 * c)');
SELECT est('SELECT count(*) FROM xnd GROUP BY a, (a + 1), (b + 100)');
DROP STATISTICS xnd_s;
CREATE STATISTICS xnd_s (ndistinct) ON a, b, (2 * c) FROM xnd;
ANALYZE xnd;
SELECT est('SELECT count(*) FROM xnd GROUP BY a, (2 * c)');
SELECT est('SELECT count(*) FROM xnd GROUP BY a, b, (2 * c)');
CREATE TABLE xex (a int, b int, c int) WITH (autovacuum_enabled = off);
INSERT INTO xex SELECT mod(i, 100), mod(i, 50), mod(i, 25) FROM generate_series(1, 5000) s(i);
ANALYZE xex;
SELECT est('SELECT * FROM xex WHERE (a + 1) = 2');
CREATE STATISTICS xex_s ON (a + 1), (b * 2), c FROM xex;
ANALYZE xex;
SELECT est('SELECT * FROM xex WHERE (a + 1) = 2');
SELECT est('SELECT * FROM xex WHERE (a + 1) = 2 AND (b * 2) = 2');
SELECT est('SELECT * FROM xex WHERE (a + 1) = 2 AND (b * 2) = 2 AND c = 1');
SELECT est('SELECT * FROM xex WHERE (a + 1) < 10');
SELECT est('SELECT * FROM xex WHERE (a + 1) IN (2, 3) OR c = 1');
-- the statistics go with DROP STATISTICS
DROP STATISTICS xex_s;
SELECT est('SELECT * FROM xex WHERE (a + 1) = 2 AND (b * 2) = 2');
DROP TABLE xfd, xmcv, xnd, xex;
DROP FUNCTION est(text);
