-- P5-50: a Hash keeps only its target list's columns (the inner relation's
-- columns needed above the join, in stock's order), not the ones only the
-- inner scan's quals or the joins below read: the same Memory Usage and
-- Batches as stock, and the same rows. The tables are smaller than
-- ANALYZE's sample, so their statistics are the same on both servers.
create table ht_a (id int, k int, f int, pad text, note text) with (autovacuum_enabled = off);
insert into ht_a select g, g % 1000, g % 7, repeat('a', 40), md5(g::text)
  from generate_series(1, 20000) g;
create table ht_b (k int, j int, flag int, wide text, v text) with (autovacuum_enabled = off);
insert into ht_b select g, g % 300, g % 3, repeat('b', 60), md5((g * 7)::text)
  from generate_series(0, 2999) g;
create table ht_c (j int, name text, junk text) with (autovacuum_enabled = off);
insert into ht_c select g, 'c' || g, repeat('c', 80) from generate_series(0, 299) g;
analyze ht_a;
analyze ht_b;
analyze ht_c;
set max_parallel_workers_per_gather = 0;
set enable_mergejoin = off;
set enable_nestloop = off;

-- the inner scan's filter columns and wide columns stay out of the table
explain (analyze, costs off, timing off, summary off, buffers off)
  select ht_a.id, ht_b.v from ht_a join ht_b on ht_a.k = ht_b.k
  where ht_b.flag = 1 and ht_b.wide like 'b%';
select count(*), md5(string_agg(ht_a.id || ':' || ht_b.v, ',' order by ht_a.id, ht_b.v))
  from ht_a join ht_b on ht_a.k = ht_b.k where ht_b.flag = 1 and ht_b.wide like 'b%';
-- a Hash over a join: the join columns only the lower join reads are dropped,
-- the rest in the join relation's order
explain (analyze, costs off, timing off, summary off, buffers off)
  select ht_a.id, ht_c.name, ht_b.v from ht_a join (ht_b join ht_c on ht_b.j = ht_c.j)
    on ht_a.k = ht_b.k;
select count(*), md5(string_agg(ht_a.id || ':' || ht_c.name || ':' || ht_b.v, ','
    order by ht_a.id, ht_c.name, ht_b.v))
  from ht_a join (ht_b join ht_c on ht_b.j = ht_c.j) on ht_a.k = ht_b.k;
-- a partitioned inner side: the Append's columns needed above
create table ht_p (k int, x int, wide text) partition by range (k);
create table ht_p1 partition of ht_p for values from (0) to (500);
create table ht_p2 partition of ht_p for values from (500) to (1000);
insert into ht_p select g % 1000, g % 5, repeat('p', 50) from generate_series(1, 4000) g;
analyze ht_p;
explain (analyze, costs off, timing off, summary off, buffers off)
  select ht_a.id, ht_p.k from ht_a join ht_p on ht_a.id = ht_p.k where ht_p.x = 1;
select count(*), sum(ht_a.id), sum(ht_p.k)
  from ht_a join ht_p on ht_a.id = ht_p.k where ht_p.x = 1;
-- in batches, with skew buckets
set work_mem = '64kB';
explain (analyze, costs off, timing off, summary off, buffers off)
  select ht_a.note, ht_b.v from ht_a join ht_b on ht_a.k = ht_b.k where ht_b.flag < 2;
select count(*), md5(string_agg(ht_a.note || ':' || ht_b.v, ',' order by ht_a.note, ht_b.v))
  from ht_a join ht_b on ht_a.k = ht_b.k where ht_b.flag < 2;
-- outer joins return the unmatched inner rows with the kept columns in place
select count(*), md5(string_agg(coalesce(ht_c.name, '-') || ':' || coalesce(ht_b.v, '-') || ':'
    || coalesce(ht_b.k::text, '-'), ',' order by ht_c.name, ht_b.v, ht_b.k))
  from ht_c right join ht_b on ht_c.j = ht_b.j + 200 where ht_b.flag = 0;
select count(*), md5(string_agg(coalesce(ht_c.name, '-') || ':' || coalesce(ht_b.v, '-'), ','
    order by ht_c.name, ht_b.v))
  from ht_c full join ht_b on ht_c.j = ht_b.j + 200 and ht_b.flag = 0;
reset work_mem;
-- a WHERE clause above a full join reads the inner columns at the join
explain (costs off)
  select count(*) from ht_b full join ht_c on ht_b.j = ht_c.j - 100
  where coalesce(ht_b.v, '0') < '5';
select count(*) from ht_b full join ht_c on ht_b.j = ht_c.j - 100
  where coalesce(ht_b.v, '0') < '5';
explain (costs off)
  select count(*) from ht_a full join (ht_b join ht_c on ht_b.j = ht_c.j) on ht_a.k = ht_b.k + 500
  where coalesce(ht_c.name, 'c0') < 'c2';
select count(*) from ht_a full join (ht_b join ht_c on ht_b.j = ht_c.j) on ht_a.k = ht_b.k + 500
  where coalesce(ht_c.name, 'c0') < 'c2';
-- a Parallel Hash keeps the same columns
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 2;
select count(*), md5(string_agg(ht_a.id || ':' || ht_b.v, ',' order by ht_a.id, ht_b.v))
  from ht_a join ht_b on ht_a.k = ht_b.k where ht_b.flag = 1;
