-- P5-65: EXPLAIN ANALYZE's external sort Disk: figure matches stock.
create function sort_stats(q text) returns setof text language plpgsql as $$
declare ln text;
begin
  for ln in execute 'explain (analyze, costs off, timing off, summary off) ' || q loop
    if ln ~ 'Sort Method' then
      return next regexp_replace(trim(ln), 'Memory: .*', 'Memory');
    end if;
  end loop;
end $$;
set work_mem = '64kB';
set max_parallel_workers_per_gather = 0;
create table sd (i int, j bigint, t text, w text, n numeric, b bool, d date, s int2, c "char", f float4);
insert into sd select (g * 7919) % 1000003, (g::bigint * 2000000011) % 1000000000000,
  md5(g::text), repeat('x', (g % 400)::int) || md5(g::text), g::numeric / 7, g % 3 = 0, date '2000-01-01' + (g % 5000), (g % 300)::int2, chr(65 + g % 20)::"char", g::float4
  from generate_series(1, 100000) g;
select sort_stats('select i from sd order by i');
select sort_stats('select i, j from sd order by j');
select sort_stats('select t from sd order by t');
select sort_stats('select i, j, t, w, n, d from sd order by t');
select sort_stats('select i, j, t, w, n, d from sd order by w');
select sort_stats('select i, j, t, w, n, d from sd order by n desc');
select sort_stats('select i, j, t, w, n, d from sd order by i limit 10');
select sort_stats('select a.i from (select i from sd order by i) a join (select i from sd order by i) b on a.i = b.i');
select sort_stats('select array_agg(t order by t) from sd');
select sort_stats('select array_agg(i order by i) from sd');
select sort_stats('select percentile_disc(0.5) within group (order by t) from sd');
select sort_stats('select percentile_disc(0.5) within group (order by n) from sd');
select sort_stats('select a.t from (select t from sd order by t) a join (select t from sd order by t) b on a.t = b.t');
select sort_stats('select i from generate_series(1, 1000000) g, lateral (select (g * 7919) % 1000003 as i) s order by i');
select sort_stats('select n from sd order by n desc');
select sort_stats('select n from sd order by n');
select sort_stats('select i, n from sd order by n');
select sort_stats('select n, t from sd order by n');
select sort_stats('select t, n from sd order by t');
select sort_stats('select n from sd order by n+0');
select sort_stats('select i, b from sd order by i');
select sort_stats('select i, b, s, c, t from sd order by t');
select sort_stats('select b, s, c, d, f, i from sd order by i');
select sort_stats('select s, b from sd order by s');
select sort_stats('select c, b, s, j from sd order by j');
select sort_stats('select i, b, s, c, w from sd order by i limit 20');
select sort_stats('select i, b, s, c, f from sd order by b, i');
