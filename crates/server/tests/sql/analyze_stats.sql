-- P2-9: ANALYZE's pg_statistic rows (through pg_stats) and the planner's
-- estimates from them.
CREATE TABLE st (id int PRIMARY KEY, ten int, hundred int, skew int, t text,
  n numeric, f float8, b bool, nul int, x xid, j json, d date, v varchar(10),
  arr int[]);
INSERT INTO st SELECT g, g % 10, g % 100,
  CASE WHEN g % 3 = 0 THEN 1 WHEN g % 7 = 0 THEN 2 ELSE g END,
  'val' || (g % 37), (g % 50) / 4.0, (g * 7 % 1000) / 3.0, g % 4 = 0,
  CASE WHEN g % 5 = 0 THEN NULL ELSE g % 3 END,
  (g % 13)::text::xid, ('{"a":' || g % 5 || '}')::json,
  date '2020-01-01' + (g % 400), repeat('z', g % 9),
  ARRAY[g % 3, g % 5]
FROM generate_series(1, 5000) g;
CREATE TABLE st2 (k int, val text);
INSERT INTO st2 SELECT g % 300, 'v' || g FROM generate_series(1, 2000) g;
INSERT INTO st2 SELECT NULL, NULL FROM generate_series(1, 100);
CREATE TABLE stempty (a int);
CREATE TABLE stnull (a int, b text);
INSERT INTO stnull SELECT NULL, NULL FROM generate_series(1, 10);
ANALYZE st;
ANALYZE st2, stempty, stnull;
SELECT relname, relpages, reltuples FROM pg_class
  WHERE relname IN ('st', 'st2', 'stempty', 'stnull') ORDER BY 1;
SELECT tablename, attname, inherited, null_frac, avg_width, n_distinct,
  most_common_vals, most_common_freqs, histogram_bounds, correlation
  FROM pg_stats WHERE schemaname = 'public'
  ORDER BY tablename, attname;
-- column lists and SET STATISTICS
ALTER TABLE st2 ALTER COLUMN val SET STATISTICS 8;
ALTER TABLE st ALTER COLUMN hundred SET STATISTICS 0;
ALTER TABLE st ALTER COLUMN ten SET (n_distinct = 12);
ANALYZE st2 (val);
ANALYZE st (ten, hundred);
SELECT tablename, attname, n_distinct, most_common_vals, histogram_bounds
  FROM pg_stats WHERE tablename IN ('st', 'st2') AND attname IN ('ten', 'hundred', 'val')
  ORDER BY 1, 2;
SELECT staattnum, stakind1, staop1, stacoll1, stakind2, staop2, stakind3, staop3
  FROM pg_statistic WHERE starelid = 'st'::regclass AND staattnum < 14 ORDER BY 1;
