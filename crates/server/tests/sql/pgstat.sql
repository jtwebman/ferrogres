-- P1-147: cumulative statistics after a scripted workload (times masked).
-- Each check follows pg_stat_force_next_flush() so stock has flushed.
SET track_functions = 'all';
SET enable_indexonlyscan = off;
CREATE TABLE ps (id int PRIMARY KEY, v text) WITH (autovacuum_enabled = off);
CREATE TABLE ps2 (id serial, n int) WITH (autovacuum_enabled = off);
CREATE TABLE ps3 (id serial) WITH (autovacuum_enabled = off);
INSERT INTO ps SELECT g, 'v' || g FROM generate_series(1, 50) g;
INSERT INTO ps2 (n) SELECT g FROM generate_series(1, 20) g;
UPDATE ps2 SET n = n + 1 WHERE n <= 5;
DELETE FROM ps2 WHERE n > 18;
SELECT pg_stat_force_next_flush();
SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch, n_tup_ins,
  n_tup_upd, n_tup_del, n_live_tup, n_dead_tup, n_mod_since_analyze,
  n_ins_since_vacuum, last_vacuum IS NULL AS nv, last_analyze IS NULL AS na,
  vacuum_count, analyze_count
  FROM pg_stat_user_tables WHERE relname LIKE 'ps%' ORDER BY relname;
-- scans
SET enable_indexscan = off;
SET enable_bitmapscan = off;
SELECT count(*) FROM ps;
SELECT count(*) FROM ps2 WHERE n > 3;
RESET enable_indexscan;
SET enable_seqscan = off;
SELECT v FROM ps WHERE id = 7;
SELECT count(*) FROM ps WHERE id < 10;
RESET enable_bitmapscan;
SET enable_indexscan = off;
SELECT count(*) FROM ps WHERE id IN (3, 4, 40);
RESET enable_indexscan;
RESET enable_seqscan;
SELECT pg_stat_force_next_flush();
SELECT relname, seq_scan, seq_tup_read, idx_scan, idx_tup_fetch
  FROM pg_stat_user_tables WHERE relname LIKE 'ps%' ORDER BY relname;
SELECT relname, indexrelname, idx_scan, idx_tup_read, idx_tup_fetch,
  last_idx_scan IS NOT NULL AS scanned
  FROM pg_stat_user_indexes WHERE relname LIKE 'ps%' ORDER BY 1, 2;
SELECT pg_stat_get_numscans('ps'::regclass) > 0 AS scanned,
  pg_stat_get_lastscan('ps'::regclass) IS NOT NULL AS has_lastscan;
-- transactions, savepoints, truncate
BEGIN;
INSERT INTO ps3 DEFAULT VALUES;
INSERT INTO ps3 DEFAULT VALUES;
SAVEPOINT a;
INSERT INTO ps3 DEFAULT VALUES;
TRUNCATE ps3;
INSERT INTO ps3 DEFAULT VALUES;
ROLLBACK TO SAVEPOINT a;
SELECT n_tup_ins, n_tup_upd, n_tup_del FROM pg_stat_xact_user_tables
  WHERE relname = 'ps3';
COMMIT;
BEGIN;
INSERT INTO ps3 DEFAULT VALUES;
SAVEPOINT b;
INSERT INTO ps3 DEFAULT VALUES;
TRUNCATE ps3;
INSERT INTO ps3 DEFAULT VALUES;
RELEASE SAVEPOINT b;
COMMIT;
BEGIN;
INSERT INTO ps3 DEFAULT VALUES;
DELETE FROM ps3;
ROLLBACK;
SELECT pg_stat_force_next_flush();
SELECT n_tup_ins, n_tup_upd, n_tup_del, n_live_tup, n_dead_tup,
  n_mod_since_analyze, n_ins_since_vacuum
  FROM pg_stat_user_tables WHERE relname = 'ps3';
-- VACUUM and ANALYZE
VACUUM ps2;
ANALYZE ps2;
VACUUM ANALYZE ps;
ANALYZE ps3;
SELECT pg_stat_force_next_flush();
SELECT relname, n_live_tup, n_dead_tup, n_mod_since_analyze,
  n_ins_since_vacuum, last_vacuum IS NULL AS nv, last_analyze IS NULL AS na,
  last_autovacuum IS NULL AS nav, vacuum_count, analyze_count,
  autovacuum_count, total_vacuum_time >= 0 AS tv
  FROM pg_stat_user_tables WHERE relname LIKE 'ps%' ORDER BY relname;
-- functions
CREATE FUNCTION psf(int) RETURNS int LANGUAGE plpgsql AS
  $$BEGIN RETURN $1 + 1; END$$;
CREATE FUNCTION pss() RETURNS int LANGUAGE sql AS 'SELECT 1; SELECT psf(2)';
SELECT psf(1);
SELECT pss();
BEGIN;
SELECT psf(n) FROM ps2 WHERE n < 4 ORDER BY 1;
SELECT calls FROM pg_stat_xact_user_functions WHERE funcname = 'psf';
ROLLBACK;
SELECT pg_stat_force_next_flush();
SELECT funcname, calls, total_time >= self_time AS t
  FROM pg_stat_user_functions WHERE funcname LIKE 'ps%' ORDER BY 1;
-- resets and dropped objects
SELECT pg_stat_reset_single_table_counters('ps2'::regclass);
SELECT pg_stat_reset_single_function_counters('psf(int)'::regprocedure);
SELECT n_tup_ins, seq_scan, vacuum_count FROM pg_stat_user_tables
  WHERE relname = 'ps2';
SELECT pg_stat_get_function_calls('psf(int)'::regprocedure);
SELECT 'ps3'::regclass::oid AS ps3_oid \gset
DROP TABLE ps3;
SELECT pg_stat_force_next_flush();
SELECT pg_stat_get_tuples_inserted(:ps3_oid), pg_stat_have_stats('relation',
  (SELECT oid FROM pg_database WHERE datname = current_database()), :ps3_oid);
-- activity and progress
SELECT datname = current_database() AS db, usename, state, backend_type,
  query, xact_start IS NOT NULL AS x
  FROM pg_stat_activity WHERE pid = pg_backend_pid();
SELECT count(*) FROM pg_stat_progress_vacuum;
SELECT count(*) FROM pg_stat_progress_copy;
SELECT pg_stat_get_snapshot_timestamp() IS NULL AS no_snap;
BEGIN;
SET LOCAL stats_fetch_consistency = snapshot;
SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname = 'ps';
SELECT pg_stat_get_snapshot_timestamp() IS NOT NULL AS snap;
SELECT pg_stat_clear_snapshot();
COMMIT;
SELECT pg_stat_reset_shared('nope');
SELECT pg_stat_have_stats('zaphod', 0, 0);
-- COPY progress (copy.sql's tab_progress_reporting)
CREATE TABLE ps_prog (a int, b text);
CREATE FUNCTION ps_prog_report() RETURNS trigger AS $$
DECLARE report record;
BEGIN
  WITH d AS (SELECT relid::regclass::text AS relname, command, type,
      bytes_processed > 0 AS has_bytes_processed, bytes_total > 0 AS has_bytes_total,
      tuples_processed, tuples_excluded, tuples_skipped
    FROM pg_stat_progress_copy WHERE pid = pg_backend_pid())
  SELECT INTO report (to_jsonb(r)) AS value FROM d r;
  RAISE INFO 'progress: %', report.value::text;
  RETURN new;
END $$ LANGUAGE plpgsql;
CREATE TRIGGER ps_prog_t AFTER INSERT ON ps_prog FOR EACH STATEMENT
  EXECUTE FUNCTION ps_prog_report();
COPY ps_prog FROM stdin;
1	x
2	y
3	z
\.
COPY ps_prog FROM stdin WHERE (a < 3);
1	x
2	y
3	z
\.
COPY ps_prog FROM stdin (ON_ERROR ignore);
q	x
5	y
\.
SELECT count(*) FROM pg_stat_progress_copy;
