-- P5-62: a seq scan returns the columns only its own quals read as NULL, and a
-- hash join's outer seq scan deforms the key columns first, the rest only for
-- rows that find a candidate (or are returned unmatched, or go to a batch
-- file). Same plans and rows as stock.
create table hl_o (id int, k int, q numeric, price numeric, note text, comment text)
  with (autovacuum_enabled = off);
insert into hl_o select g, case when g % 50 = 0 then null else g % 1500 end, g % 50,
    g * 1.25, md5(g::text), repeat('x', g % 30) || case when g % 9 = 0 then 'special' else 'plain' end
  from generate_series(1, 20000) g;
-- a column added later: older tuples read its default
alter table hl_o add column late text default 'late-default-value-longer-than-15';
insert into hl_o select g, g % 1500, 1, 2, 'n', 'c', 'own' from generate_series(20001, 20500) g;
create table hl_i (k int, name text, flag int) with (autovacuum_enabled = off);
insert into hl_i select g, 'name-' || g, g % 4 from generate_series(0, 999) g;
create table hl_w (k int, wide text) with (autovacuum_enabled = off);
insert into hl_w select g % 1500, repeat('w', 60) || g from generate_series(1, 3000) g;
analyze hl_o;
analyze hl_i;
analyze hl_w;
set max_parallel_workers_per_gather = 0;
set enable_mergejoin = off;
set enable_nestloop = off;

-- the filter's column isn't returned (Output lists stay stock's)
explain (verbose, costs off)
  select hl_o.id, hl_i.name from hl_o join hl_i on hl_o.k = hl_i.k
  where hl_o.comment not like '%special%';
select count(*), sum(hl_o.id), md5(string_agg(hl_i.name, ',' order by hl_o.id))
  from hl_o join hl_i on hl_o.k = hl_i.k where hl_o.comment not like '%special%';
-- Q13's shape: a right join counting per inner key
select c, count(*) from (select hl_i.k, count(hl_o.id) c from hl_i left join hl_o
    on hl_i.k = hl_o.k and hl_o.comment not like '%special%' group by hl_i.k) s
  group by c order by 2 desc, 1 desc;
-- Q17's shape: the probe's other columns only for the matches
select sum(price), sum(q), md5(string_agg(note || late, ',' order by id))
  from hl_o join hl_i on hl_o.k = hl_i.k where hl_i.flag = 1 and hl_o.q < 25;
-- unmatched and NULL-keyed outer rows come back whole
explain (costs off)
  select count(*) from hl_o left join (select * from hl_i where flag = 1) i on hl_o.k = i.k;
select count(*), sum(hl_o.price), md5(string_agg(coalesce(hl_o.note, '-') || hl_o.late || ':'
    || coalesce(i.name, '-'), ',' order by hl_o.id))
  from hl_o left join (select * from hl_i where flag = 1) i on hl_o.k = i.k;
select count(*), md5(string_agg(coalesce(hl_o.note, '-') || ':' || coalesce(hl_i.name, '-'), ','
    order by hl_o.id, hl_i.k))
  from hl_o full join hl_i on hl_o.k = hl_i.k + 700 and hl_o.q > 10;
select count(*), sum(price) from hl_o where exists (select from hl_i where hl_i.k = hl_o.k
  and hl_i.name > hl_o.note);
select count(*), sum(price) from hl_o where not exists (select from hl_i where hl_i.k = hl_o.k
  and hl_i.flag = 2);
-- in batches: the outer rows saved to batch files whole
set work_mem = '64kB';
explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from hl_o left join hl_w on hl_o.k = hl_w.k where hl_o.comment like '%plain%';
select count(*), sum(hl_o.price), md5(string_agg(hl_o.note || hl_o.late || coalesce(hl_w.wide, '-'),
    ',' order by hl_o.id, hl_w.wide))
  from hl_o left join hl_w on hl_o.k = hl_w.k where hl_o.comment like '%plain%';
reset work_mem;
-- under EXPLAIN ANALYZE (the scan's instrumentation in between)
explain (analyze, costs off, timing off, summary off, buffers off)
  select sum(price) from hl_o join hl_i on hl_o.k = hl_i.k where hl_i.flag = 1;
-- Parallel Hash
set max_parallel_workers_per_gather = 2;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
select count(*), sum(hl_o.price), md5(string_agg(hl_o.note || hl_i.name, ',' order by hl_o.id))
  from hl_o join hl_i on hl_o.k = hl_i.k where hl_o.comment not like '%special%';
select count(*), sum(hl_o.price) from hl_o left join hl_i on hl_o.k = hl_i.k + 700;
