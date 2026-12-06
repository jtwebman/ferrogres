-- P2-57: more of the executor bounded by work_mem: scroll and WITH HOLD
-- cursors' stores, function scans, window partitions read lazily and
-- trimmed, sorts inside aggregates, incremental sorts; the same rows at
-- 64kB as in memory, EXPLAIN ANALYZE's lines, no temporary files left.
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
analyze big;
set max_parallel_workers_per_gather = 0;
set work_mem = '64kB';

-- a scroll cursor over a big result, backward and forward
begin;
declare c scroll cursor for select id, t from big where id % 3 <> 0;
fetch 2 from c;
move forward 20000 in c;
fetch backward 2 from c;
fetch absolute 3 from c;
fetch last from c;
fetch relative -15000 from c;
move backward all in c;
fetch next from c;
fetch absolute -1 from c;
commit;
-- WITH HOLD cursors survive commit: NO SCROLL and SCROLL
begin;
declare h no scroll cursor with hold for select id, t from big order by t;
declare hs scroll cursor with hold for select id, k from big where k < 500 order by id desc;
fetch 3 from h;
fetch 2 from hs;
commit;
fetch 2 from h;
move forward 30000 in h;
fetch all from h;
fetch backward 2 from h;
fetch last from hs;
fetch absolute 10000 from hs;
fetch backward 3 from hs;
fetch first from hs;
close h;
close hs;

-- set-returning functions in FROM keep their rows in tuplestores
create function srf(n int) returns setof text language plpgsql as $$
begin
  for i in 1..n loop
    return next md5(i::text);
  end loop;
end;
$$;
select count(*), sum(g), md5(string_agg(g::text, ',')) from generate_series(1, 200000) g;
select count(*), sum(a), sum(b), sum(o), md5(string_agg(concat(a, b, o), ','))
  from rows from (generate_series(1, 30000), generate_series(1, 50000, 2)) with ordinality as x(a, b, o);
select count(*), md5(string_agg(s, ',')) from srf(30000) s;
select count(*), sum(x.g) from (select k from big where id <= 30) s,
  lateral (select g from generate_series(1, 3000) g where g % 1000 = s.k % 1000) x;
select count(*), sum(x.g) from (select k from big where id <= 30) s,
  lateral generate_series(s.k, 20000, 7) x(g);
select * from generate_series(1, 100000) g order by g desc limit 3;

-- window partitions read as far as the frames need, trimmed behind them
create function wanswers() returns setof text language plpgsql as $$
begin
  return next 'w1 ' || (select md5(string_agg(concat_ws(':', a, b, c, d, e, f, g), ',')) from (
    select row_number() over w a, rank() over w b, dense_rank() over w c,
           lag(t) over w d, lead(id, 2) over w e, sum(id) over w f,
           first_value(id) over w g
    from big window w as (order by k, id rows between 3 preceding and 1 following)) s);
  return next 'w2 ' || (select md5(string_agg(concat_ws(':', a, b, c, d), ',')) from (
    select sum(id) over w a, count(*) over w b, last_value(t) over w c,
           nth_value(id, 2) over w d
    from big window w as (partition by k % 4 order by k range between 2 preceding and 1 following)) s);
  return next 'w3 ' || (select md5(string_agg(concat_ws(':', a, b, c), ',')) from (
    select sum(id) over w a, min(t) over w b, first_value(t) over w c
    from big window w as (order by k groups between 1 preceding and 2 following exclude ties)) s);
  return next 'w4 ' || (select md5(string_agg(concat_ws(':', a, b, c, d), ',')) from (
    select percent_rank() over w a, cume_dist() over w b, ntile(7) over (partition by k % 3 order by k, id) c,
           sum(id) over (partition by k % 3 order by id rows between unbounded preceding and current row) d
    from big window w as (partition by k % 3 order by k)) s);
  return next 'w5 ' || (select md5(string_agg(concat_ws(':', a, b, c), ',')) from (
    select lag(id, k % 5) over w a, sum(id) over w b, last_value(id) over w c
    from big window w as (order by id rows between 2 preceding and 2 following exclude current row)) s);
  return next 'w6 ' || (select count(*) || ' ' || md5(string_agg(concat_ws(':', id, rn), ',')) from (
    select id, row_number() over (partition by k % 5 order by id) rn from big) s where rn <= 3);
  return next 'w7 ' || (select count(*) || ' ' || sum(c) from (
    select id, count(*) over (order by id) c from big) s where c <= 100);
  return;
end;
$$;
reset work_mem;
select * from wanswers();
set work_mem = '64kB';
select * from wanswers();
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(id) over (order by id rows between 3 preceding and 1 following) from big');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select row_number() over (partition by k % 2 order by id), lag(t, 2) over (partition by k % 2 order by id) from big');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(id) over (order by k range between 1 preceding and current row) from big');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select ntile(3) over (order by id) from big');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from (select id, row_number() over (order by id) rn from big) s where rn <= 3');

-- sorts inside aggregates: ORDER BY / DISTINCT arguments, ordered-set
-- and hypothetical-set aggregates
create function aanswers() returns setof text language plpgsql as $$
begin
  return next 'a1 ' || (select md5(string_agg(t, ',' order by t desc)) || ' ' || count(distinct t) from big);
  return next 'a2 ' || (select md5(string_agg(x, ';')) from (
    select k % 10 g, string_agg(t, ',' order by t) || array_agg(distinct id % 97 order by id % 97)::text x
    from big group by k % 10 order by 1) s);
  return next 'a3 ' || (select concat_ws(':',
      percentile_disc(0.37) within group (order by t),
      percentile_cont(0.5) within group (order by id),
      percentile_cont(array[0.25, 0.75, null, 0.5]) within group (order by id * 1.5),
      percentile_disc(array[0.99, 0.01]) within group (order by t),
      percentile_cont(0.3) within group (order by make_interval(secs => id)),
      mode() within group (order by k),
      rank('m') within group (order by t),
      dense_rank(500) within group (order by k),
      percent_rank(20000) within group (order by id),
      cume_dist('8') within group (order by t)) from big);
  return next 'a4 ' || (select md5(string_agg(x, ';')) from (
    select k % 7, concat_ws(':', percentile_disc(0.5) within group (order by t),
                            mode() within group (order by id % 13),
                            dense_rank(3) within group (order by k % 5)) x
    from big group by k % 7 order by 1) s);
  return next 'a5 ' || (select md5(string_agg(x, ';')) from (
    select concat_ws(':', a, b, n) x from (
      select k % 3 a, k % 5 b, count(distinct t) n from big group by rollup (k % 3, k % 5)) q
    order by 1) r);
  return;
end;
$$;
reset work_mem;
select * from aanswers();
set work_mem = '64kB';
select * from aanswers();

-- incremental sorts at small work_mem: big presorted groups spill
create table inc as
  select g / 5000 as a, (g * 7919) % 40000 as b, md5(g::text) as t from generate_series(1, 40000) g;
create index on inc (a);
analyze inc;
select count(*), md5(string_agg(concat(a, ':', b, ':', t), ','))
  from (select * from inc order by a, b) s;
select a, b, t from inc order by a, b limit 3 offset 6990;
select regexp_replace(ln, 'Groups: \d+', 'Groups: N') from explain_filter(
  'explain (analyze, costs off, timing off, summary off, buffers off)
   select * from inc order by a, b') ln;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from inc order by a, b limit 7000');
reset work_mem;
select count(*), md5(string_agg(concat(a, ':', b, ':', t), ','))
  from (select * from inc order by a, b) s;
select count(*) from pg_ls_tmpdir();
