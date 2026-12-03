-- P1-150: aggregate and window-function gaps (float8 regression
-- aggregates, user-defined aggregates in any language, polymorphic
-- transition types, CREATE [OR REPLACE] AGGREGATE, moving aggregates,
-- RANGE offsets of every in_range type).
CREATE TABLE ag (k int, x float8, y float8, t text, d timestamptz);
INSERT INTO ag VALUES
  (1, 1, 2, 'a', '2020-01-01 00:00+00'), (1, 2, 4.5, 'b', '2020-01-03 00:00+00'),
  (1, 3, 5, NULL, '2020-02-01 00:00+00'), (2, 4, 9, 'c', '2021-01-01 00:00+00'),
  (2, NULL, 1, 'd', '2021-06-01 00:00+00'), (2, 6, NULL, 'e', '2022-01-01 00:00+00'),
  (3, 7, 7, 'f', '2023-01-01 00:00+00');

-- float.c regression aggregates and their support functions
SELECT k, regr_count(y, x), regr_sxx(y, x), regr_syy(y, x), regr_sxy(y, x),
       regr_avgx(y, x), regr_avgy(y, x), regr_r2(y, x), regr_slope(y, x),
       regr_intercept(y, x), covar_pop(y, x), covar_samp(y, x), corr(y, x)
FROM (SELECT * FROM ag ORDER BY k, x) s GROUP BY k ORDER BY k;
SELECT corr(g, 'NaN'), regr_r2(g, 'NaN'), regr_r2('NaN', g) FROM generate_series(1, 5) g;
SELECT corr(0.09, g), regr_r2(0.09, g), regr_slope(g, 0.09) FROM generate_series(1, 5) g;
SELECT regr_intercept(y, x) FROM (VALUES (-1e150, 0), (2e150, 3e150)) v(x, y);
SELECT float8_accum('{4,140,2900}'::float8[], 100);
SELECT float8_combine('{3,60,200}'::float8[], '{2,180,200}'::float8[]);
SELECT float8_regr_accum('{4,140,2900,1290,83075,15050,0,0}'::float8[], 200, 100);
SELECT float8_regr_combine('{3,60,200,750,20000,2000,0,0}'::float8[],
                           '{2,180,200,740,57800,-3400,0,0}'::float8[]);
SELECT float8_accum('{1,2}'::float8[], 3);

-- transition and final functions in SQL and PL/pgSQL, NULL arguments
CREATE FUNCTION sum_sql(int8, int4) RETURNS int8 LANGUAGE sql AS 'select coalesce($1, 0) + coalesce($2, 0)';
CREATE AGGREGATE agg_sql(int4) (sfunc = sum_sql, stype = int8);
CREATE FUNCTION cat_pl(text, text) RETURNS text LANGUAGE plpgsql AS
  $$ begin return coalesce($1, '') || coalesce($2, '?'); end $$;
CREATE FUNCTION cat_final(text) RETURNS text LANGUAGE sql AS $$ select '[' || $1 || ']' $$;
CREATE AGGREGATE agg_pl(text) (sfunc = cat_pl, stype = text, finalfunc = cat_final);
SELECT k, agg_sql(k), agg_pl(t ORDER BY t) FROM ag GROUP BY k ORDER BY k;
SELECT agg_sql(k), agg_pl(t) FROM ag WHERE false;
CREATE FUNCTION fextra(text, text) RETURNS text LANGUAGE sql AS $$ select $1 || coalesce($2, '-') $$;
CREATE AGGREGATE agg_extra(text) (sfunc = textcat, stype = text, initcond = '',
  finalfunc = fextra, finalfunc_extra);
SELECT agg_extra(t ORDER BY t) FROM ag WHERE t IS NOT NULL;

-- polymorphic transition types, variadic aggregates
CREATE FUNCTION first_el_trans(anyelement, anyelement) RETURNS anyelement
  LANGUAGE sql AS 'select $1';
CREATE AGGREGATE first_el(anyelement) (sfunc = first_el_trans, stype = anyelement);
SELECT first_el(x ORDER BY x), first_el(t ORDER BY t), first_el(k ORDER BY k DESC) FROM ag;
CREATE AGGREGATE my_array_agg(anycompatible) (sfunc = array_append,
  stype = anycompatiblearray, initcond = '{}');
SELECT my_array_agg(k ORDER BY k), my_array_agg(t ORDER BY t) FROM ag;
CREATE FUNCTION least_acc(anyelement, variadic anyarray) RETURNS anyelement
  LANGUAGE sql AS 'select least($1, min($2[i])) from generate_subscripts($2, 1) g(i)';
CREATE AGGREGATE least_v(variadic items anyarray) (stype = anyelement, sfunc = least_acc);
SELECT least_v(x, y), least_v(variadic array[k, k + 1]) FROM ag;
SELECT max(row(k, t)), min(row(t, k)) FROM ag;
SELECT any_value(t ORDER BY t) IS NOT NULL FROM ag;

-- ordered-set and hypothetical-set aggregates from CREATE AGGREGATE
CREATE AGGREGATE my_pdisc(float8 ORDER BY anyelement) (stype = internal,
  sfunc = ordered_set_transition, finalfunc = percentile_disc_final,
  finalfunc_extra = true, finalfunc_modify = read_write);
CREATE AGGREGATE my_rank(VARIADIC "any" ORDER BY VARIADIC "any") (stype = internal,
  sfunc = ordered_set_transition_multi, finalfunc = rank_final,
  finalfunc_extra = true, hypothetical);
CREATE AGGREGATE my_rank2(VARIADIC "any" ORDER BY VARIADIC "any") (stype = internal,
  sfunc = ordered_set_transition_multi, finalfunc = hypothetical_rank_final,
  finalfunc_extra = true, hypothetical);
SELECT my_pdisc(0.5) WITHIN GROUP (ORDER BY x), my_rank2(3) WITHIN GROUP (ORDER BY k) FROM ag;
SELECT pg_get_function_arguments('my_pdisc'::regproc), pg_get_function_arguments('my_rank2'::regproc);

-- old style, warnings, validation errors
CREATE AGGREGATE oldcnt (sfunc = int8inc, basetype = 'ANY', stype = int8, initcond = '0');
SELECT oldcnt(*) FROM ag;
CREATE AGGREGATE case_agg ("Sfunc1" = int4pl, "Basetype" = int4, "Stype1" = int4);
CREATE AGGREGATE bad1 (int4) (stype = int4, sfunc = int4pl, basetype = int4);
CREATE AGGREGATE bad2 (int4) (stype = int8, sfunc = int4pl);
CREATE AGGREGATE bad3 (int4) (stype = internal, sfunc = int4pl, serialfunc = numeric_avg_serialize);
CREATE AGGREGATE bad4 (int4) (stype = int4, sfunc = int4pl, msfunc = int4pl);
CREATE AGGREGATE bad5 (anyelement) (stype = anyarray, sfunc = array_append, finalfunc = array_length);
CREATE AGGREGATE bad6 (int4) (stype = anyelement, sfunc = int4pl);
CREATE AGGREGATE bad7 (int4) (stype = int4, sfunc = int4pl, hypothetical);
CREATE AGGREGATE bad8 (int4) (stype = int4, sfunc = int4pl, finalfunc_modify = sometimes);

-- CREATE OR REPLACE AGGREGATE
CREATE AGGREGATE myavg (numeric) (stype = internal, sfunc = numeric_avg_accum,
  finalfunc = numeric_avg, serialfunc = numeric_avg_serialize,
  deserialfunc = numeric_avg_deserialize, combinefunc = numeric_avg_combine,
  finalfunc_modify = shareable);
CREATE OR REPLACE AGGREGATE myavg (numeric) (stype = numeric, sfunc = numeric_add);
SELECT aggtransfn, aggcombinefn, aggtranstype::regtype, aggfinalmodify
FROM pg_aggregate WHERE aggfnoid = 'myavg'::regproc;
SELECT myavg(x::numeric) FROM ag;
CREATE OR REPLACE AGGREGATE myavg (numeric) (stype = numeric, sfunc = numeric_add,
  finalfunc = numeric_out);
CREATE OR REPLACE AGGREGATE myavg (order by numeric) (stype = numeric, sfunc = numeric_add);
CREATE OR REPLACE AGGREGATE sum_sql (int8, int4) (stype = int8, sfunc = sum_sql);
CREATE AGGREGATE myavg (numeric) (stype = numeric, sfunc = numeric_add);

-- moving aggregates: inverse transitions as the frame head moves
CREATE FUNCTION log_fwd(text, text) RETURNS text LANGUAGE sql STRICT AS
  $$ select $1 || '+' || $2 $$;
CREATE FUNCTION log_inv(text, text) RETURNS text LANGUAGE sql STRICT AS
  $$ select $1 || '-' || $2 $$;
CREATE FUNCTION log_noinv(text, text) RETURNS text LANGUAGE sql STRICT AS
  $$ select case when $2 = 'c' then null else $1 || '-' || $2 end $$;
CREATE AGGREGATE log_agg(text) (stype = text, sfunc = log_fwd,
  mstype = text, msfunc = log_fwd, minvfunc = log_inv, minitcond = 'M');
CREATE AGGREGATE log_agg2(text) (stype = text, sfunc = log_fwd,
  mstype = text, msfunc = log_fwd, minvfunc = log_noinv, minitcond = 'N');
SELECT k, t,
  log_agg(t) OVER w, log_agg2(t) OVER w,
  log_agg(t) OVER (ORDER BY k, t ROWS UNBOUNDED PRECEDING) AS grow
FROM ag WINDOW w AS (ORDER BY k, t ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
ORDER BY k, t;
SELECT k, t, log_agg(t) OVER (ORDER BY k, t ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING)
FROM ag ORDER BY k, t;
-- volatile arguments: the plain implementation
SELECT k, t, log_agg(t || substr(random()::text, 1, 0)) OVER
  (ORDER BY k, t ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
FROM ag ORDER BY k, t;
CREATE AGGREGATE bad9 (float8) (stype = float8, sfunc = float8pl,
  mstype = float8, msfunc = float8pl, minvfunc = float8mi_int);
CREATE AGGREGATE sumd (float8) (stype = float8, sfunc = float8pl,
  mstype = float8, msfunc = float8pl, minvfunc = float8mi);
SELECT k, x, sumd(x) OVER (ORDER BY k, x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW),
  count(x) OVER (ORDER BY k, x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)
FROM ag ORDER BY k, x;

-- RANGE offsets with in_range of session-dependent types
SET TimeZone = 'UTC';
SELECT k, d, count(*) OVER (ORDER BY d RANGE BETWEEN '1 year'::interval PRECEDING
  AND '1 month'::interval FOLLOWING) FROM ag ORDER BY d;
SELECT k, d, count(*) OVER (ORDER BY d DESC RANGE BETWEEN 'infinity'::interval PRECEDING
  AND CURRENT ROW) FROM ag ORDER BY d;
SELECT k, d, count(*) OVER (ORDER BY d::timestamp RANGE BETWEEN '40 days'::interval PRECEDING
  AND '40 days'::interval FOLLOWING) FROM ag ORDER BY d;
SELECT k, x, sum(y) OVER (ORDER BY x RANGE BETWEEN 1.5 PRECEDING AND 1 FOLLOWING)
FROM ag WHERE x IS NOT NULL ORDER BY x;
RESET TimeZone;
