-- ANALYZE builds pg_statistic_ext_data: ndistinct, dependencies, MCV, expressions
CREATE TABLE esb (a int, b int, c int, d text, e text);
INSERT INTO esb SELECT i % 10, i % 10, i % 7, 'x' || (i % 5), CASE WHEN i % 11 = 0 THEN NULL ELSE 'y' || (i % 3) END
  FROM generate_series(1, 500) i;
CREATE STATISTICS esb_s1 (ndistinct, dependencies, mcv) ON a, b, c FROM esb;
CREATE STATISTICS esb_s2 (mcv, ndistinct) ON a, d, e FROM esb;
CREATE STATISTICS esb_s3 ON (a + b), (c * 2), d FROM esb;
CREATE STATISTICS esb_s4 (dependencies) ON b, c, d FROM esb;
SELECT stxname, stxdndistinct IS NULL, stxddependencies IS NULL, stxdmcv IS NULL, stxdexpr IS NULL
  FROM pg_statistic_ext s LEFT JOIN pg_statistic_ext_data d ON d.stxoid = s.oid WHERE stxrelid = 'esb'::regclass ORDER BY 1;
ANALYZE esb;
SELECT stxname, stxdndistinct IS NULL, stxddependencies IS NULL, stxdmcv IS NULL, stxdexpr IS NULL
  FROM pg_statistic_ext s LEFT JOIN pg_statistic_ext_data d ON d.stxoid = s.oid WHERE stxrelid = 'esb'::regclass ORDER BY 1;
SELECT statistics_name, n_distinct, dependencies FROM pg_stats_ext WHERE tablename = 'esb' ORDER BY 1;
SELECT statistics_name, most_common_vals, most_common_val_nulls, most_common_freqs, most_common_base_freqs
  FROM pg_stats_ext WHERE tablename = 'esb' ORDER BY 1;
SELECT statistics_name, expr, null_frac, avg_width, n_distinct, most_common_vals, most_common_freqs, histogram_bounds, correlation
  FROM pg_stats_ext_exprs WHERE tablename = 'esb' ORDER BY 1, 2;
SELECT m.index, m.values, m.nulls, m.frequency, m.base_frequency
  FROM pg_statistic_ext s JOIN pg_statistic_ext_data d ON d.stxoid = s.oid,
       pg_mcv_list_items(d.stxdmcv) m WHERE s.stxname = 'esb_s2' ORDER BY 1;
-- ALTER STATISTICS target and a column list that misses a column
ALTER STATISTICS esb_s1 SET STATISTICS 3;
ANALYZE esb;
SELECT jsonb_array_length(to_jsonb(most_common_vals)) FROM pg_stats_ext WHERE statistics_name = 'esb_s1';
ALTER STATISTICS esb_s1 SET STATISTICS 0;
UPDATE esb SET c = c + 1;
ANALYZE esb;
SELECT statistics_name, n_distinct FROM pg_stats_ext WHERE statistics_name = 'esb_s1';
ANALYZE esb (a, b);
ANALYZE esb (a, b, c, d, e);
-- a unique column: no MCV items
CREATE TABLE esb2 (id int, g int);
INSERT INTO esb2 SELECT i, i % 4 FROM generate_series(1, 300) i;
CREATE STATISTICS esb2_s (ndistinct, dependencies, mcv) ON id, g FROM esb2;
ANALYZE esb2;
SELECT n_distinct, dependencies, most_common_vals IS NULL FROM pg_stats_ext WHERE tablename = 'esb2';
-- NULLs everywhere
CREATE TABLE esb3 (a int, b int);
INSERT INTO esb3 SELECT NULL, i % 2 FROM generate_series(1, 40) i;
CREATE STATISTICS esb3_s (ndistinct, dependencies, mcv) ON a, b FROM esb3;
ANALYZE esb3;
SELECT n_distinct, dependencies, most_common_vals, most_common_val_nulls, most_common_freqs, most_common_base_freqs FROM pg_stats_ext WHERE tablename = 'esb3';
-- zero-column table, zero-width rows
CREATE TEMP TABLE esb_onerow ();
INSERT INTO esb_onerow DEFAULT VALUES;
ANALYZE esb_onerow;
-- a statistics expression returning a composite type pins the type
CREATE TYPE esb_comp AS (a int);
CREATE TABLE esb_ref (c int, d int);
CREATE FUNCTION esb_func(int) RETURNS esb_comp IMMUTABLE LANGUAGE plpgsql AS $$BEGIN RETURN ROW($1); END$$;
CREATE STATISTICS esb_ref_st (mcv) ON esb_func(c), d FROM esb_ref;
INSERT INTO esb_ref SELECT 100+i, 100+i FROM generate_series(1, 1000) i;
ANALYZE esb_ref;
ALTER TYPE esb_comp ALTER ATTRIBUTE a TYPE text CASCADE;
SELECT length(stxdexpr::text) > 0 FROM pg_statistic_ext pse JOIN pg_statistic_ext_data psed ON (pse.oid = psed.stxoid) WHERE stxrelid = 'esb_ref'::regclass;
