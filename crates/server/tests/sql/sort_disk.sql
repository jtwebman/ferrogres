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
-- P5-104: Q10's sort of a join's rows: int4 and two numeric(15,2) columns.
create table sdo (ok int primary key, ck int, od date);
create table sdl (ok int, price numeric(15,2), disc numeric(15,2), flag char(1));
insert into sdo select g, (g * 7919) % 15000, date '1993-10-01' + (g % 90) from generate_series(1, 30000) g;
insert into sdl select 1 + (g % 30000), ((g * 104729) % 10000000)::numeric / 100, (g % 11)::numeric / 100, case when g % 3 = 0 then 'R' else 'N' end from generate_series(1, 120000) g;
analyze sdo; analyze sdl;
select sort_stats('select o.ck, l.price, l.disc from sdo o join sdl l on l.ok = o.ok where l.flag = ''R'' order by o.ck');
select sort_stats('select o.ck, l.price, l.disc from sdo o join sdl l on l.ok = o.ok where l.flag = ''R'' order by o.ck limit 100');
select sort_stats('select o.ck, l.price * (1 - l.disc) from sdo o join sdl l on l.ok = o.ok where l.flag = ''R'' order by o.ck');
select sort_stats('select l.price, l.disc from sdl l order by l.disc');
-- P5-104: top-N heapsort and incremental sort Memory (stock leaks the tuple a
-- bounded heap replaces; ALLOWBOUNDED sorts charge AllocSet chunks without a bound).
create function sort_mem(q text) returns setof text language plpgsql as $$
declare ln text;
begin
  for ln in execute 'explain (analyze, costs off, timing off, summary off) ' || q loop
    if ln ~ 'Sort Method' then return next trim(ln); end if;
  end loop;
end $$;
select sort_mem('select ok, ck from sdo order by ck desc limit ' || n) from unnest(array[1, 20, 100, 300]) n;
select sort_mem('select o.ck, l.price, l.disc from sdo o join sdl l on l.ok = o.ok order by o.ck limit 50');
select sort_mem('select ok, ck, od, ok + 1 from sdo order by ck desc limit 20');
create index on sdo (ck);
select sort_mem('select ck, ok, od from sdo order by ck, od limit 100');
select sort_mem('select ck, ok, od from sdo order by ck, od limit 20');
