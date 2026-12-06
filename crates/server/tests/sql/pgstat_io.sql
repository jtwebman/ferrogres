-- P1-253: pg_stat_io strategy contexts, pg_stat_lock fastpath_exceeded and
-- catalog row counts in pg_stat_all_tables; every check is a boolean
-- (stock's counts vary run to run).
SELECT pg_stat_reset_shared('io');
SELECT pg_stat_reset_shared('lock');
SELECT pg_stat_force_next_flush();

-- catalog writes count: a new table inserts into pg_class, a shared
-- comment into pg_shdescription (its entry is under database 0)
CREATE TABLE pio_cat (a int);
DO $$ BEGIN EXECUTE format('COMMENT ON DATABASE %I IS %L', current_database(), 'pio'); END $$;
SELECT pg_stat_force_next_flush();
SELECT n_tup_ins > 0 AS class_ins FROM pg_stat_all_tables WHERE relid = 'pg_class'::regclass;
SELECT n_tup_ins > 0 AS attr_ins FROM pg_stat_all_tables WHERE relid = 'pg_attribute'::regclass;
SELECT (n_tup_ins + n_tup_upd) > 0 AS shdesc FROM pg_stat_all_tables WHERE relid = 'pg_shdescription'::regclass;
BEGIN;
CREATE TABLE pio_rolled (a int);
ROLLBACK;
DO $$ BEGIN EXECUTE format('COMMENT ON DATABASE %I IS NULL', current_database()); END $$;

-- a vacuum ring: reads, and reuses or evictions once the table outgrows it
SET wal_skip_threshold = '1 kB';
CREATE TEMP TABLE pio_snap AS
  SELECT 'before' AS k, sum(reuses) + sum(evictions) AS re, sum(reads) AS reads
  FROM pg_stat_io WHERE context = 'vacuum';
CREATE TABLE pio_vac(a int, b int) WITH (autovacuum_enabled = 'false');
INSERT INTO pio_vac SELECT i, i FROM generate_series(1, 4500) i;
VACUUM (FULL) pio_vac;
VACUUM (PARALLEL 0, BUFFER_USAGE_LIMIT 128) pio_vac;
SELECT pg_stat_force_next_flush();
SELECT (sum(reads) > (SELECT reads FROM pio_snap)) AS vac_reads,
       (sum(reuses) + sum(evictions) > (SELECT re FROM pio_snap)) AS vac_reuse
  FROM pg_stat_io WHERE context = 'vacuum';
RESET wal_skip_threshold;

-- bulk write extends
CREATE TEMP TABLE pio_snap2 AS SELECT sum(extends) AS ext FROM pg_stat_io WHERE context = 'bulkwrite';
CREATE TABLE pio_bw AS SELECT i FROM generate_series(1, 100) i;
SELECT pg_stat_force_next_flush();
SELECT sum(extends) > (SELECT ext FROM pio_snap2) AS bulkwrite_extends
  FROM pg_stat_io WHERE context = 'bulkwrite';

-- more weak relation locks than fast-path slots
CREATE TABLE pio_part (id int) PARTITION BY RANGE (id);
DO $$
BEGIN
  FOR i IN 1..(current_setting('max_locks_per_transaction')::int + 10) LOOP
    EXECUTE format('CREATE TABLE pio_part_%s PARTITION OF pio_part FOR VALUES FROM (%s) TO (%s)',
      i, (i-1)*1000, i*1000);
  END LOOP;
END $$;
SELECT pg_stat_reset_shared('lock');
SELECT count(*) FROM pio_part;
SELECT pg_stat_force_next_flush();
SELECT fastpath_exceeded > 0 AS fp_exceeded FROM pg_stat_lock WHERE locktype = 'relation';
SELECT pg_stat_reset_shared('lock');
SELECT fastpath_exceeded = 0 AS fp_reset FROM pg_stat_lock WHERE locktype = 'relation';
