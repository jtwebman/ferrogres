-- P2-16: temp relations live in the session's local buffers (localbuf.c),
-- sized by temp_buffers: eviction, pins held by cursors, release on abort.
SET temp_buffers = 100;
SHOW temp_buffers;
CREATE TEMP TABLE lb (a int PRIMARY KEY, b text NOT NULL, cnt int NOT NULL);
INSERT INTO lb SELECT g, repeat('x', 200), 0 FROM generate_series(1, 6000) g;
-- bigger than temp_buffers
SELECT pg_relation_size('lb') / 8192 AS pages;
SELECT count(*), sum(a), min(ctid), max(ctid) FROM lb;
-- too late to change it now; the same value or RESET is fine
SELECT set_config('temp_buffers', '1000', false);
SET temp_buffers = 200;
SET temp_buffers = 100;
RESET temp_buffers;
SHOW temp_buffers;
SELECT set_config('temp_buffers', '1000', false);

UPDATE lb SET cnt = cnt + 1 WHERE a % 7 = 0;
SELECT count(*), sum(cnt), max(ctid) FROM lb;
SET enable_seqscan = off;
SELECT a, cnt, length(b), ctid FROM lb WHERE a IN (1, 777, 4321, 6000) ORDER BY a;
RESET enable_seqscan;

-- a cursor's scan keeps going across fetches while others read and write
BEGIN;
DECLARE c CURSOR FOR SELECT a, ctid FROM lb;
FETCH 3 FROM c;
UPDATE lb SET cnt = cnt + 1 WHERE a > 5900;
SELECT count(*), sum(cnt) FROM lb;
FETCH 3 FROM c;
MOVE 3000 FROM c;
FETCH 2 FROM c;
COMMIT;

\set VERBOSITY terse
CREATE FUNCTION lb_pin(p_start int, p_end int) RETURNS void LANGUAGE plpgsql AS $f$
  BEGIN
    FOR i IN p_start..p_end LOOP
      EXECUTE format($q$DECLARE %I CURSOR FOR SELECT ctid FROM lb WHERE ctid >= '(%s, 1)'::tid$q$, 'c_' || i, i);
      EXECUTE 'FETCH NEXT FROM c_' || i;
    END LOOP;
  END;
$f$;

BEGIN;
SELECT lb_pin(0, 9);
SELECT lb_pin(10, 110);
ROLLBACK;
SELECT count(*) FROM lb;

BEGIN;
SELECT lb_pin(0, 9);
FETCH NEXT FROM c_4;
SAVEPOINT s;
SELECT lb_pin(10, 120);
ROLLBACK TO SAVEPOINT s;
FETCH NEXT FROM c_4;
SELECT lb_pin(10, 80);
SELECT count(*), max(cnt) FROM lb;
FETCH NEXT FROM c_80;
DROP TABLE lb;
ROLLBACK;

DO $$
BEGIN
  PERFORM lb_pin(0, 120);
EXCEPTION WHEN insufficient_resources THEN
  RAISE NOTICE 'caught: %', SQLERRM;
END $$;
SELECT count(*) FROM lb;

BEGIN;
SELECT lb_pin(0, 1);
TRUNCATE lb;
COMMIT;

-- dirty pages survive a rolled-back DROP and TRUNCATE
UPDATE lb SET cnt = 100 WHERE a = 1;
BEGIN;
DROP TABLE lb;
ROLLBACK;
BEGIN;
TRUNCATE lb;
INSERT INTO lb VALUES (-1, '', 5);
ROLLBACK;
SELECT count(*), sum(cnt), max(cnt) FROM lb;

-- TRUNCATE for real, then refill past temp_buffers
TRUNCATE lb;
SELECT pg_relation_size('lb');
INSERT INTO lb SELECT g, repeat('y', 300), 1 FROM generate_series(1, 4000) g;
SELECT pg_relation_size('lb') / 8192 AS pages, count(*), sum(cnt) FROM lb;

-- a table created and truncated in one transaction
BEGIN;
CREATE TEMP TABLE lb2 AS SELECT g AS a, repeat('z', 500) AS b FROM generate_series(1, 2000) g;
TRUNCATE lb2;
INSERT INTO lb2 SELECT g, 'small' FROM generate_series(1, 10) g;
COMMIT;
SELECT count(*), pg_relation_size('lb2') FROM lb2;

-- two big temp tables joined under eviction pressure
CREATE TEMP TABLE lb3 AS SELECT a, md5(a::text) AS m FROM lb;
SELECT count(*), count(DISTINCT m) FROM lb JOIN lb3 USING (a);
DELETE FROM lb WHERE a % 2 = 0;
VACUUM lb;
SELECT count(*), pg_relation_size('lb') / 8192 AS pages FROM lb;

DROP TABLE lb, lb2, lb3;
DROP FUNCTION lb_pin(int, int);
