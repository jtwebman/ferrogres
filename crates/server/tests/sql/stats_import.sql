CREATE SCHEMA stats_import;

--
-- Convenience view for columns of pg_stats that are stable across test runs.
--
CREATE VIEW stats_import.pg_stats_stable AS
  SELECT schemaname, tablename, attname, inherited, null_frac, avg_width,
      n_distinct, most_common_vals::text as most_common_vals,
      most_common_freqs, histogram_bounds::text AS histogram_bounds,
      correlation, most_common_elems::text AS most_common_elems,
      most_common_elem_freqs, elem_count_histogram,
      range_length_histogram::text AS range_length_histogram, range_empty_frac,
      range_bounds_histogram::text AS range_bounds_histogram
  FROM pg_stats;

--
-- Setup functions for set-difference convenience functions
--

-- Test to detect any new columns added to pg_statistic.  If any columns
-- are added, we may need to update pg_statistic_flat() and the facilities
-- we are testing.
SELECT COUNT(*) FROM pg_attribute
  WHERE attrelid = 'pg_catalog.pg_statistic'::regclass AND
    attnum > 0;

-- Create a view that is used purely for the type based on pg_statistic.
CREATE VIEW stats_import.pg_statistic_flat_t AS
  SELECT
      a.attname, s.stainherit, s.stanullfrac, s.stawidth, s.stadistinct,
      s.stakind1, s.stakind2, s.stakind3, s.stakind4, s.stakind5,
      s.staop1, s.staop2, s.staop3, s.staop4, s.staop5,
      s.stacoll1, s.stacoll2, s.stacoll3, s.stacoll4, s.stacoll5,
      s.stanumbers1, s.stanumbers2, s.stanumbers3, s.stanumbers4, s.stanumbers5,
      s.stavalues1::text AS sv1, s.stavalues2::text AS sv2,
      s.stavalues3::text AS sv3, s.stavalues4::text AS sv4,
      s.stavalues5::text AS sv5
  FROM pg_statistic s
  JOIN pg_attribute a ON a.attrelid = s.starelid AND a.attnum = s.staattnum
  WHERE FALSE;

-- Function to retrieve data used for diff comparisons between two
-- relations based on the contents of pg_statistic.
CREATE FUNCTION stats_import.pg_statistic_flat(p_relname text)
RETURNS SETOF stats_import.pg_statistic_flat_t
BEGIN ATOMIC
  SELECT a.attname, s.stainherit, s.stanullfrac, s.stawidth,
      s.stadistinct, s.stakind1, s.stakind2, s.stakind3, s.stakind4, s.stakind5,
      s.staop1, s.staop2, s.staop3, s.staop4, s.staop5, s.stacoll1, s.stacoll2,
      s.stacoll3, s.stacoll4, s.stacoll5, s.stanumbers1, s.stanumbers2,
      s.stanumbers3, s.stanumbers4, s.stanumbers5, s.stavalues1::text,
      s.stavalues2::text, s.stavalues3::text,
      s.stavalues4::text, s.stavalues5::text
  FROM pg_statistic s
  JOIN pg_attribute a ON a.attrelid = s.starelid AND a.attnum = s.staattnum
  JOIN pg_class c ON c.oid = a.attrelid
  WHERE c.relnamespace = 'stats_import'::regnamespace
    AND c.relname = p_relname;
END;

-- Comparison function for pg_statistic.  The two relations defined by
-- the function caller are compared.
CREATE FUNCTION stats_import.pg_statistic_get_difference(a text, b text)
RETURNS TABLE (relname text, stats stats_import.pg_statistic_flat_t)
BEGIN ATOMIC
  WITH aset AS (SELECT * FROM stats_import.pg_statistic_flat(a)),
       bset AS (SELECT * FROM stats_import.pg_statistic_flat(b))
  SELECT a AS relname, a_minus_b::stats_import.pg_statistic_flat_t
  FROM (TABLE aset EXCEPT TABLE bset) AS a_minus_b
  UNION ALL
  SELECT b AS relname, b_minus_a::stats_import.pg_statistic_flat_t
  FROM (TABLE bset EXCEPT TABLE aset) AS b_minus_a;
END;

-- Test to detect any new columns added to pg_stats_ext.  If any columns
-- are added, we may need to update pg_stats_ext_flat() and the facilities
-- we are testing.
SELECT COUNT(*) FROM pg_attribute
  WHERE attrelid = 'pg_catalog.pg_stats_ext'::regclass AND
    attnum > 0;

-- Create a view that is used purely for the type based on pg_stats_ext.
CREATE VIEW stats_import.pg_stats_ext_flat_t AS
  SELECT inherited, n_distinct, dependencies, most_common_vals,
         most_common_freqs, most_common_base_freqs
  FROM pg_stats_ext
  WHERE FALSE;

-- Function to retrieve data used for diff comparisons between two
-- relations based on the contents of pg_stats_ext.
CREATE FUNCTION stats_import.pg_stats_ext_flat(p_statname text)
RETURNS SETOF stats_import.pg_stats_ext_flat_t
BEGIN ATOMIC
  SELECT inherited, n_distinct, dependencies, most_common_vals,
         most_common_freqs, most_common_base_freqs
  FROM pg_stats_ext
  WHERE statistics_schemaname = 'stats_import'
  AND statistics_name = p_statname;
END;

-- Comparison function for pg_stats_ext.  The two relations defined by
-- the function caller are compared.
CREATE FUNCTION stats_import.pg_stats_ext_get_difference(a text, b text)
RETURNS TABLE (statname text, stats stats_import.pg_stats_ext_flat_t)
BEGIN ATOMIC
  WITH aset AS (SELECT * FROM stats_import.pg_stats_ext_flat(a)),
       bset AS (SELECT * FROM stats_import.pg_stats_ext_flat(b))
  SELECT a AS relname, a_minus_b::stats_import.pg_stats_ext_flat_t
  FROM (TABLE aset EXCEPT TABLE bset) AS a_minus_b
  UNION ALL
  SELECT b AS relname, b_minus_a::stats_import.pg_stats_ext_flat_t
  FROM (TABLE bset EXCEPT TABLE aset) AS b_minus_a;
END;

-- Test to detect any new columns added to pg_stats_ext_exprs.  If any columns
-- are added, we may need to update pg_stats_ext_exprs_flat() and the facilities
-- we are testing.
SELECT COUNT(*) FROM pg_attribute
  WHERE attrelid = 'pg_catalog.pg_stats_ext_exprs'::regclass AND
    attnum > 0;

-- Create a view that is used purely for the type based on pg_stats_ext_exprs.
CREATE VIEW stats_import.pg_stats_ext_exprs_flat_t AS
  SELECT inherited, null_frac, avg_width, n_distinct,
       most_common_vals::text AS most_common_vals,
       most_common_freqs, histogram_bounds::text AS histogram_bounds,
       correlation, most_common_elems::text AS most_common_elems,
       most_common_elem_freqs, elem_count_histogram,
       range_length_histogram::text AS range_length_histogram,
       range_empty_frac, range_bounds_histogram::text AS range_bounds_histogram
  FROM pg_stats_ext_exprs AS n
  WHERE FALSE;

-- Function to retrieve data used for diff comparisons between two
-- relations based on the contents of pg_stats_ext_exprs.
CREATE FUNCTION stats_import.pg_stats_ext_exprs_flat(p_statname text)
RETURNS SETOF stats_import.pg_stats_ext_exprs_flat_t
BEGIN ATOMIC
  SELECT inherited, null_frac, avg_width, n_distinct,
       most_common_vals::text AS most_common_vals,
       most_common_freqs, histogram_bounds::text AS histogram_bounds,
       correlation, most_common_elems::text AS most_common_elems,
       most_common_elem_freqs, elem_count_histogram,
       range_length_histogram::text AS range_length_histogram,
       range_empty_frac, range_bounds_histogram::text AS range_bounds_histogram
  FROM pg_stats_ext_exprs AS n
  WHERE n.statistics_schemaname = 'stats_import' AND
    n.statistics_name = p_statname;
END;

-- Comparison function for pg_stats_ext_exprs.  The two relations defined by
-- the function caller are compared.
CREATE FUNCTION stats_import.pg_stats_ext_exprs_get_difference(a text, b text)
RETURNS TABLE (statname text, stats stats_import.pg_stats_ext_exprs_flat_t)
BEGIN ATOMIC
  WITH aset AS (SELECT * FROM stats_import.pg_stats_ext_exprs_flat(a)),
       bset AS (SELECT * FROM stats_import.pg_stats_ext_exprs_flat(b))
  SELECT a AS relname, a_minus_b::stats_import.pg_stats_ext_exprs_flat_t
  FROM (TABLE aset EXCEPT TABLE bset) AS a_minus_b
  UNION ALL
  SELECT b AS relname, b_minus_a::stats_import.pg_stats_ext_exprs_flat_t
  FROM (TABLE bset EXCEPT TABLE aset) AS b_minus_a;
END;

--
-- Schema setup.
--
CREATE TYPE stats_import.complex_type AS (
    a integer,
    b real,
    c text,
    d date,
    e jsonb);

CREATE TABLE stats_import.test(
    id INTEGER PRIMARY KEY,
    name text,
    comp stats_import.complex_type,
    arange int4range,
    tags text[]
) WITH (autovacuum_enabled = false);

CREATE TABLE stats_import.test_mr(
    id INTEGER PRIMARY KEY,
    name text,
    mrange int4multirange
) WITH (autovacuum_enabled = false);

SELECT
    pg_catalog.pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relpages', 18::integer,
        'reltuples', 21::real,
        'relallvisible', 24::integer,
        'relallfrozen', 27::integer);

-- CREATE INDEX on a table with autovac disabled should not overwrite
-- stats
CREATE INDEX test_i ON stats_import.test(id);

SELECT relname, relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass
ORDER BY relname;

SELECT pg_clear_relation_stats('stats_import', 'test');

--
-- relstats tests
--

-- error: schemaname missing
SELECT pg_catalog.pg_restore_relation_stats(
        'relname', 'test',
        'relpages', 17::integer);

-- error: relname missing
SELECT pg_catalog.pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relpages', 17::integer);

--- error: schemaname is wrong type
SELECT pg_catalog.pg_restore_relation_stats(
        'schemaname', 3.6::float,
        'relname', 'test',
        'relpages', 17::integer);

--- error: relname is wrong type
SELECT pg_catalog.pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 0::oid,
        'relpages', 17::integer);

-- error: relation not found
SELECT pg_catalog.pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'nope',
        'relpages', 17::integer);

-- error: odd number of variadic arguments cannot be pairs
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relallvisible');

-- error: argument name is NULL
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        NULL, '17'::integer);

-- starting stats
SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test_i'::regclass;

-- ok: set all relstats, with version, no bounds checking
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'version', 150000::integer,
        'relpages', '-17'::integer,
        'reltuples', 400::real,
        'relallvisible', 4::integer,
        'relallfrozen', 2::integer);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- ok: set just relpages, rest stay same
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relpages', '16'::integer);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- ok: set just reltuples, rest stay same
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', '500'::real);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- error: reltuples must be finite (rejected with WARNING, returns false)
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', 'Infinity'::real);

SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', '-Infinity'::real);

SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', 'NaN'::real);

-- error: reltuples must not be less than -1.0 (rejected with WARNING, returns false)
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', '-5'::real);

-- reltuples is unchanged (still 500) after the rejected values above
SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- ok: -1 (the "unknown" sentinel) is still accepted
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', '-1'::real);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- restore reltuples to 500 for the following tests
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'reltuples', '500'::real);

-- ok: set just relallvisible, rest stay same
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relallvisible', 5::integer);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- ok: just relallfrozen
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'version', 150000::integer,
        'relallfrozen', 3::integer);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- warn: bad relpages type, rest updated
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relpages', 'nope'::text,
        'reltuples', 400.0::real,
        'relallvisible', 4::integer,
        'relallfrozen', 3::integer);

SELECT relpages, reltuples, relallvisible, relallfrozen
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- unrecognized argument name, rest ok
SELECT pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'test',
        'relpages', '171'::integer,
        'nope', 10::integer);

SELECT relpages, reltuples, relallvisible
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- ok: clear stats
SELECT pg_catalog.pg_clear_relation_stats(schemaname => 'stats_import', relname => 'test');

SELECT relpages, reltuples, relallvisible
FROM pg_class
WHERE oid = 'stats_import.test'::regclass;

-- invalid relkinds for statistics
CREATE SEQUENCE stats_import.testseq;

SELECT pg_catalog.pg_restore_relation_stats(
        'schemaname', 'stats_import',
        'relname', 'testseq');

SELECT pg_catalog.pg_clear_relation_stats(schemaname => 'stats_import', relname => 'testseq');

CREATE VIEW stats_import.testview AS SELECT * FROM stats_import.test;

SELECT pg_catalog.pg_clear_relation_stats(schemaname => 'stats_import', relname => 'testview');

--
-- attribute stats
--

-- error: schemaname missing
SELECT pg_catalog.pg_restore_attribute_stats(
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: schema does not exist
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'nope',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: relname missing
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: relname does not exist
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'nope',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: relname null
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', NULL,
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: NULL attname
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', NULL,
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: attname doesn't exist
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'nope',
    'inherited', false::boolean,
    'null_frac', 0.1::real,
    'avg_width', 2::integer,
    'n_distinct', 0.3::real);

-- error: both attname and attnum
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'attnum', 1::smallint,
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: neither attname nor attnum
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: attribute is system column
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'xmin',
    'inherited', false::boolean,
    'null_frac', 0.1::real);

-- error: inherited null
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', NULL::boolean,
    'null_frac', 0.1::real);

-- ok: just the fixed values, with version, no stakinds
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'version', 150000::integer,
    'null_frac', 0.2::real,
    'avg_width', 5::integer,
    'n_distinct', 0.6::real);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

--
-- ok: restore by attnum, we normally reserve this for
-- indexes, but there is no reason it shouldn't work
-- for any stat-having relation.
--
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attnum', 1::smallint,
    'inherited', false::boolean,
    'null_frac', 0.4::real);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: unrecognized argument name, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.2::real,
    'nope', 0.5::real);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcv / mcf null mismatch part 1, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.21::real,
    'most_common_freqs', '{0.1,0.2,0.3}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcv / mcf null mismatch part 2, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.21::real,
    'most_common_vals', '{1,2,3}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcf type mismatch, mcv-pair fails, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.22::real,
    'most_common_vals', '{2,1,3}'::text,
    'most_common_freqs', '{0.2,0.1}'::double precision[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcv cast failure, mcv-pair fails, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.23::real,
    'most_common_vals', '{2,four,3}'::text,
    'most_common_freqs', '{0.3,0.25,0.05}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcv / mcf array length mismatch (more vals), mcv-pair fails, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.24::real,
    'most_common_vals', '{2,1,3}'::text,
    'most_common_freqs', '{0.3,0.25}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcv / mcf array length mismatch (more freqs), mcv-pair fails, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.25::real,
    'most_common_vals', '{2,1}'::text,
    'most_common_freqs', '{0.3,0.25,0.05}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: most_common_vals is multi-dimensional, mcv-pair fails, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.26::real,
    'most_common_vals', '{{2,1},{3,4}}'::text,
    'most_common_freqs', '{0.3,0.25,0.05,0.04}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- ok: mcv+mcf
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'most_common_vals', '{2,1,3}'::text,
    'most_common_freqs', '{0.3,0.25,0.05}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: NULL in histogram array, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.24::real,
    'histogram_bounds', '{1,NULL,3,4}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- ok: histogram_bounds
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'histogram_bounds', '{1,2,3,4}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: elem_count_histogram null element, rest get set
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'tags',
    'inherited', false::boolean,
    'null_frac', 0.25::real,
    'elem_count_histogram', '{1,1,NULL,1,1,1,1,1}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'tags';

-- ok: elem_count_histogram
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'tags',
    'inherited', false::boolean,
    'null_frac', 0.26::real,
    'elem_count_histogram', '{1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'tags';

-- warn: range stats on a scalar type, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.27::real,
    'range_empty_frac', 0.5::real,
    'range_length_histogram', '{399,499,Infinity}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: range_empty_frac range_length_hist null mismatch, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'arange',
    'inherited', false::boolean,
    'null_frac', 0.28::real,
    'range_length_histogram', '{399,499,Infinity}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'arange';

-- warn: range_empty_frac range_length_hist null mismatch part 2, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'arange',
    'inherited', false::boolean,
    'null_frac', 0.29::real,
    'range_empty_frac', 0.5::real
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'arange';

-- ok: range_empty_frac + range_length_hist
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'arange',
    'inherited', false::boolean,
    'range_empty_frac', 0.5::real,
    'range_length_histogram', '{399,499,Infinity}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'arange';

-- warn: range bounds histogram on scalar, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.31::real,
    'range_bounds_histogram', '{"[-1,1)","[0,4)","[1,4)","[1,100)"}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- ok: range_bounds_histogram
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'arange',
    'inherited', false::boolean,
    'range_bounds_histogram', '{"[-1,1)","[0,4)","[1,4)","[1,100)"}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'arange';

-- warn: cannot set most_common_elems for range type, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'arange',
    'inherited', false::boolean,
    'null_frac', 0.32::real,
    'most_common_elems', '{3,1}'::text,
    'most_common_elem_freqs', '{0.3,0.2,0.2,0.3,0.0}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'arange';

-- warn: scalars can't have mcelem, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.33::real,
    'most_common_elems', '{1,3}'::text,
    'most_common_elem_freqs', '{0.3,0.2,0.2,0.3,0.0}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- warn: mcelem / mcelem mismatch, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'tags',
    'inherited', false::boolean,
    'null_frac', 0.34::real,
    'most_common_elems', '{one,two}'::text
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'tags';

-- warn: mcelem / mcelem null mismatch part 2, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'tags',
    'inherited', false::boolean,
    'null_frac', 0.35::real,
    'most_common_elem_freqs', '{0.3,0.2,0.2,0.3}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'tags';

-- ok: mcelem
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'tags',
    'inherited', false::boolean,
    'most_common_elems', '{one,three}'::text,
    'most_common_elem_freqs', '{0.3,0.2,0.2,0.3,0.0}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'tags';

-- warn: scalars can't have elem_count_histogram, rest ok
SELECT pg_catalog.pg_restore_attribute_stats(
    'schemaname', 'stats_import',
    'relname', 'test',
    'attname', 'id',
    'inherited', false::boolean,
    'null_frac', 0.36::real,
    'elem_count_histogram', '{1,1,1,1,1,1,1,1,1,1}'::real[]
    );

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test'
AND inherited = false
AND attname = 'id';

-- test for multiranges
INSERT INTO stats_import.test_mr
VALUES
  (1, 'red', '{[1,3),[5,9),[20,30)}'::int4multirange),
  (2, 'red', '{[11,13),[15,19),[20,30)}'::int4multirange),
  (3, 'red', '{[21,23),[25,29),[120,130)}'::int4multirange);

-- warn: reject range values as ordinary multirange statistics
SELECT pg_catalog.pg_restore_attribute_stats(
  'schemaname', 'stats_import',
  'relname', 'test_mr',
  'attname', 'mrange',
  'inherited', false,
  'most_common_vals', ARRAY['[1,3)']::text,
  'most_common_freqs', ARRAY[1.0]::real[]
);

-- ensure that we set attribute stats for a multirange
-- MCVs and histograms retain the multirange type.
SELECT pg_catalog.pg_restore_attribute_stats(
  'schemaname', 'stats_import',
  'relname', 'test_mr',
  'attname', 'mrange',
  'inherited', false,
  'most_common_vals', ARRAY['{[1,3),[5,9)}', '{[11,13),[15,19)}']::text,
  'most_common_freqs', ARRAY[0.6, 0.4]::real[],
  'histogram_bounds', ARRAY['{[1,3)}', '{[11,13)}', '{[21,23)}']::text,
  'range_length_histogram', '{19,29,109}'::text,
  'range_empty_frac', '0'::real,
  'range_bounds_histogram', '{"[1,30)","[11,30)","[21,130)"}'::text
);

-- test for domains over range and multirange types
CREATE DOMAIN stats_import.dom_int4 AS int4;
CREATE DOMAIN stats_import.dom_range AS int4range;
CREATE DOMAIN stats_import.dom_mrange AS int4multirange;

CREATE TABLE stats_import.test_dom(
    id stats_import.dom_int4,
    drange stats_import.dom_range,
    dmrange stats_import.dom_mrange
) WITH (autovacuum_enabled = false);

INSERT INTO stats_import.test_dom
VALUES (1, '[1,3)', '{[1,3),[5,9),[20,30)}'),
  (2, '[5,9)', '{[11,13),[15,19),[20,30)}'),
  (3, '[11,15)', '{[21,23),[25,29),[120,130)}');

-- warn: domain over a scalar type cannot have range stats
SELECT pg_catalog.pg_restore_attribute_stats(
  'schemaname', 'stats_import',
  'relname', 'test_dom',
  'attname', 'id',
  'inherited', false,
  'null_frac', 0.25::real,
  'range_length_histogram', '{2,4,4}'::text,
  'range_empty_frac', '0'::real,
  'range_bounds_histogram', '{"[1,3)","[5,9)","[11,15)"}'::text
);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test_dom'
AND inherited = false
AND attname = 'id';

-- ok: range stats for a domain over a range type
SELECT pg_catalog.pg_restore_attribute_stats(
  'schemaname', 'stats_import',
  'relname', 'test_dom',
  'attname', 'drange',
  'inherited', false,
  'range_length_histogram', '{2,4,4}'::text,
  'range_empty_frac', '0'::real,
  'range_bounds_histogram', '{"[1,3)","[5,9)","[11,15)"}'::text
);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test_dom'
AND inherited = false
AND attname = 'drange';

-- ok: range stats for a domain over a multirange type.
SELECT pg_catalog.pg_restore_attribute_stats(
  'schemaname', 'stats_import',
  'relname', 'test_dom',
  'attname', 'dmrange',
  'inherited', false,
  'range_length_histogram', '{29,29,109}'::text,
  'range_empty_frac', '0'::real,
  'range_bounds_histogram', '{"[1,30)","[11,30)","[21,130)"}'::text
);

SELECT *
FROM stats_import.pg_stats_stable
WHERE schemaname = 'stats_import'
AND tablename = 'test_dom'
AND inherited = false
AND attname = 'dmrange';

-- warn: multirange values in the bounds histogram of a domain.  These
-- must be ranges.

-- extended statistics: pg_clear_extended_stats and the checks of
-- pg_restore_extended_stats
CREATE TABLE stats_import.ext_t (a int, b int, c int) WITH (autovacuum_enabled = false);
CREATE STATISTICS stats_import.ext_s1 (ndistinct) ON a, b FROM stats_import.ext_t;
CREATE STATISTICS stats_import.ext_s2 (mcv) ON a, b FROM stats_import.ext_t;
CREATE STATISTICS stats_import.ext_s3 ON (a + b) FROM stats_import.ext_t;
SELECT pg_clear_extended_stats(schemaname => NULL, relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => NULL,
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => NULL, statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => NULL, inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => NULL);
SELECT pg_clear_extended_stats(schemaname => 'schema_not_exist', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'table_not_exist',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'schema_not_exist', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'nosuch', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'test',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s1', 'inherited', false);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'nosuch', 'inherited', false);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'test',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s1', 'inherited', false);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'schema_not_exist', 'statistics_name', 'ext_s1', 'inherited', false);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s2', 'inherited', false,
  'most_common_vals', '{{1,2}}'::text[]);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s1', 'inherited', false,
  'most_common_vals', '{{1,2}}'::text[], 'most_common_freqs', '{0.1}'::float8[],
  'most_common_base_freqs', '{0.1}'::float8[]);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s1', 'inherited', false,
  'exprs', '[]'::jsonb);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'statistics_schemaname', 'stats_import', 'statistics_name', 'ext_s1', 'inherited', false,
  'bogus', 1);
SELECT pg_restore_extended_stats('schemaname', 'stats_import', 'relname', 'ext_t', 'x');

-- permissions: MAINTAIN
CREATE ROLE regress_test_stats_maint;
GRANT ALL ON SCHEMA stats_import TO regress_test_stats_maint;
SET ROLE regress_test_stats_maint;
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_clear_relation_stats('stats_import', 'ext_t');
SELECT pg_clear_attribute_stats('stats_import', 'ext_t', 'a', false);
SELECT pg_restore_relation_stats('schemaname', 'stats_import', 'relname', 'ext_t', 'relpages', 3::integer);
RESET ROLE;
GRANT MAINTAIN ON stats_import.ext_t TO regress_test_stats_maint;
SET ROLE regress_test_stats_maint;
SELECT pg_clear_extended_stats(schemaname => 'stats_import', relname => 'ext_t',
  statistics_schemaname => 'stats_import', statistics_name => 'ext_s1', inherited => false);
SELECT pg_restore_relation_stats('schemaname', 'stats_import', 'relname', 'ext_t', 'relpages', 3::integer);
RESET ROLE;
SELECT relpages FROM pg_class WHERE oid = 'stats_import.ext_t'::regclass;
REVOKE ALL ON SCHEMA stats_import FROM regress_test_stats_maint;
REVOKE ALL ON stats_import.ext_t FROM regress_test_stats_maint;
DROP ROLE regress_test_stats_maint;

-- pg_stats over restored values, anyarray output
SELECT pg_restore_attribute_stats('schemaname', 'stats_import', 'relname', 'ext_t',
  'attname', 'a', 'inherited', false, 'null_frac', 0.1::real, 'avg_width', 4::integer,
  'n_distinct', -0.5::real, 'most_common_vals', '{1,2,3}'::text,
  'most_common_freqs', '{0.3,0.2,0.1}'::real[], 'histogram_bounds', '{10,20,30}'::text,
  'correlation', 0.9::real);
SELECT attname, null_frac, avg_width, n_distinct, most_common_vals, most_common_freqs,
  histogram_bounds, correlation FROM pg_stats WHERE tablename = 'ext_t';
SELECT stakind1, stakind2, stakind3, stanumbers1, stavalues1, stanumbers3
  FROM pg_statistic WHERE starelid = 'stats_import.ext_t'::regclass;
SELECT pg_clear_attribute_stats('stats_import', 'ext_t', 'a', false);
SELECT count(*) FROM pg_stats WHERE tablename = 'ext_t';
DROP TABLE stats_import.ext_t;
