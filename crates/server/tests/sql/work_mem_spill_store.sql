-- P2-57: tuplestores and hash aggregates past work_mem spill to
-- temporary files: Material under joins, CTEs read twice, window
-- partitions, recursive CTEs, scroll cursors, hashed GROUP BY / DISTINCT
-- / grouping sets; the same rows at 64kB as in memory, EXPLAIN ANALYZE's
-- storage and batch lines, no temporary files left behind.
create function explain_filter(text) returns setof text language plpgsql as $$
declare
  ln text;
begin
  for ln in execute $1 loop
    ln := regexp_replace(ln, '\m\d+kB', 'NkB', 'g');
    return next ln;
  end loop;
end;
$$;
create table big as
  select g as id, g % 1000 as k, md5(g::text) as t from generate_series(1, 40000) g;
create table big2 as
  select g * 2 as id, g % 700 as k, md5((g * 7)::text) as t from generate_series(1, 25000) g;
set default_statistics_target = 1000;
analyze big;
analyze big2;
-- never analyzed: hashed grouping sets planned to fit, spilling at 64kB
create table gs (a int, b int, c text) with (autovacuum_enabled = false);
insert into gs select g % 3000, g % 7, md5(g::text) from generate_series(1, 30000) g;
set max_parallel_workers_per_gather = 0;

-- the answers in memory first, then at 64kB
create function answers() returns setof text language plpgsql as $$
begin
  -- Material under a merge join (many inner duplicates) and a nested loop
  set local enable_hashjoin = off;
  set local enable_nestloop = off;
  return next (select count(*) || ' ' || md5(string_agg(big2.t, ',' order by big2.id))
    from (select * from big where id <= 3 or id > 5000) s join big2 on s.id = big2.k % 2);
  set local enable_mergejoin = off;
  set local enable_nestloop = on;
  return next (select count(*) || ' ' || sum(big2.id)
    from (select * from big where id < 5) s join big2 on s.k < big2.k % 3);
  reset enable_hashjoin;
  reset enable_mergejoin;
  -- a CTE read twice, and by two scans at once
  return next (with c as materialized (select id, t from big)
    select (select count(*) from c) || ' ' || (select md5(string_agg(t, ',')) from c));
  return next (with c as materialized (select id, t from big)
    select count(*) || ' ' || md5(string_agg(a.t || b.t, ','))
    from c a join c b on a.id = b.id + 1);
  -- window functions over big partitions, ROWS / RANGE / GROUPS frames
  return next (select md5(string_agg(x::text, ',')) from (
    select sum(id) over (partition by k % 3 order by id rows between 5 preceding and 2 following) x
    from big) s);
  return next (select md5(string_agg(k || ':' || x, ',')) from (
    select k, sum(id) over (order by k range between 1 preceding and current row) x from big) s);
  return next (select md5(string_agg(k || ':' || x, ',')) from (
    select k, count(*) over (order by k groups between 2 preceding and 1 following) x from big) s);
  return next (select md5(string_agg(concat_ws(':', a, b, c, d, e), ',')) from (
    select lag(t, 3) over w a, lead(id, 7) over w b, first_value(t) over w c,
           last_value(id) over w d, nth_value(t, 4) over w e
    from big window w as (partition by k % 2 order by id
                          rows between 10 preceding and 10 following)) s);
  return next (select md5(string_agg(x || ' ' || y, ',')) from (
    select sum(id) over () x, row_number() over (order by t desc) y from big) s);
  return;
end;
$$;
-- (two functions: each call stays well inside the test's statement timeout)
create function answers2() returns setof text language plpgsql as $$
begin
  -- hash aggregates with many groups: GROUP BY, DISTINCT, grouping sets
  set local enable_sort = off;
  return next (select count(*) || ' ' || sum(c) || ' ' || md5(string_agg(t || c, ',' order by t))
    from (select t, count(*) c, sum(id) s from big group by t) s);
  return next (select count(*) || ' ' || md5(string_agg(x, ',' order by x))
    from (select distinct t || (id % 3) x from big) s);
  return next (select count(*) || ' ' || md5(string_agg(x, ',' order by x)) from (
    select concat_ws(':', a, c, n, s, g) x from (
      select a, c, count(*) n, sum(b) s, grouping(a, c) g from gs
      group by grouping sets ((a), (c))) q) r);
  return next (select count(*) || ' ' || md5(string_agg(x, ',' order by x)) from (
    select concat_ws(':', a, b, n, s) x from (
      select a, b, count(*) n, max(c) s from gs group by grouping sets ((a), (b), ())) q) r);
  return next (select count(*) || ' ' || md5(string_agg(x, ',' order by x)) from (
    select concat_ws(':', a, b, n) x from (
      select big.k a, big2.k b, count(*) n from big join big2 using (id)
      group by rollup (big.k, big2.k)) q) r);
  reset enable_sort;
  -- recursive CTEs: UNION ALL and UNION
  return next (with recursive r(n, s) as (
      select 1, md5('1') union all select n + 1, md5(s) from r where n < 20000)
    select count(*) || ' ' || md5(string_agg(s, ',')) from r);
  return next (with recursive r(n) as (
      select 1 union select (n * 7 + 3) % 30011 from r)
    select count(*) || ' ' || sum(n) from r);
  return;
end;
$$;
select * from answers();
select * from answers2();
set work_mem = '64kB';
select * from answers();
select * from answers2();

-- EXPLAIN ANALYZE's storage lines
set enable_hashjoin = off;
set enable_nestloop = off;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from (select * from big where id <= 3 or id > 5000) s join big2 on s.id = big2.k % 2');
set enable_mergejoin = off;
set enable_nestloop = on;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from (select * from big where id < 5) s join big2 on s.k < big2.k % 3');
reset enable_hashjoin;
reset enable_mergejoin;
reset enable_nestloop;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  with c as materialized (select id, t from big)
  select (select count(*) from c), (select count(*) from c where id < 10)');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(id) over () from big');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(id) over (partition by k) from big2 where id < 2000');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  with recursive r(n, s) as (
    select 1, md5(''1'') union all select n + 1, md5(s) from r where n < 20000)
  select count(*) from r');
set enable_sort = off;
select regexp_replace(ln, 'Batches: \d+', 'Batches: N') from explain_filter(
  'explain (analyze, costs off, timing off, summary off, buffers off)
   select t, count(*) from big group by t') ln;
select regexp_replace(regexp_replace(ln, 'cost=\S+ rows=\d+ width=\d+', 'cost', 'g'),
                      'Batches: \d+', 'Batches: N') from explain_filter(
  'explain (analyze, timing off, summary off, buffers off) select distinct t, k from big') ln;
select regexp_replace(ln, 'Batches: \d+', 'Batches: N') from explain_filter(
  'explain (analyze, costs off, timing off, summary off, buffers off)
   select a, c, count(*) from gs group by grouping sets ((a), (c))') ln;
select regexp_replace(ln, 'Batches: \d+', 'Batches: N') from explain_filter(
  'explain (analyze, costs off, timing off, summary off, buffers off)
   select a, b, count(*) from gs group by grouping sets ((a), (b), ())') ln;
reset enable_sort;
reset work_mem;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(id) over () from big2 where id < 100');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select k, count(*) from big group by k');

-- scroll cursors moving backward over spilled rows
set work_mem = '64kB';
begin;
declare c scroll cursor for select id, t from big order by t, id;
fetch 3 from c;
move forward 30000 in c;
fetch backward 3 from c;
fetch absolute 5 from c;
fetch last from c;
fetch prior from c;
fetch relative -20000 from c;
fetch first from c;
commit;
begin;
declare w scroll cursor for
  select id, sum(id) over (order by id rows between 2 preceding and current row) from big;
move last in w;
fetch backward 2 from w;
fetch absolute 20000 from w;
commit;
-- a data-modifying CTE's RETURNING rows spill, two scans read them
create table dml (id int, t text);
with ins as (insert into dml select id, t from big returning *)
select count(*), md5(string_agg(a.t, ',' order by a.id)), max(b.id)
from ins a join (select id from ins where id % 10 = 0) b using (id);
with d as (delete from dml where id % 2 = 0 returning id, t)
select (select count(*) from d), (select sum(id) from d where t > 'm'),
       (select min(t) from d);
select count(*) from dml;
select count(*) from pg_ls_tmpdir();
