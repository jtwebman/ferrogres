-- P2-71: a hash join in batches keeps the inner rows whose key is one of
-- the outer key's most common values in skew buckets for its first batch
-- (ExecHashBuildSkewHash): the same rows, row order and EXPLAIN ANALYZE
-- as stock, in memory and spilled. The tables are smaller than ANALYZE's
-- sample, so their statistics are the same on both servers.
create table sk_o (id int, k int, t text) with (autovacuum_enabled = off);
insert into sk_o
  select g, case when g % 10 < 3 then 0 when g % 10 = 3 then g % 7 + 1 else g % 997 end,
    md5(g::text)
  from generate_series(1, 20000) g;
create table sk_i (k int, v text) with (autovacuum_enabled = off);
insert into sk_i select g, md5((g * 3)::text) from generate_series(0, 1999) g;
-- many inner rows of the most common values: their buckets are given up
create table sk_i2 (k int, v text) with (autovacuum_enabled = off);
insert into sk_i2 select g % 50, md5(g::text) from generate_series(0, 2999) g;
analyze sk_o;
analyze sk_i;
analyze sk_i2;
select array_length(most_common_vals, 1), most_common_freqs[1:3]
  from pg_stats where tablename = 'sk_o' and attname = 'k';
set max_parallel_workers_per_gather = 0;
set enable_mergejoin = off;
set enable_nestloop = off;

-- one batch: no skew buckets
select count(*), md5(string_agg(sk_o.id || ':' || sk_i.v, ','))
  from sk_o join sk_i using (k);
explain (analyze, costs off, timing off, summary off, buffers off)
  select * from sk_o join sk_i using (k);

set work_mem = '64kB';
explain (analyze, costs off, timing off, summary off, buffers off)
  select * from sk_o join sk_i using (k);
select count(*), md5(string_agg(sk_o.id || ':' || sk_i.v, ','))
  from sk_o join sk_i using (k);
explain (analyze, costs off, timing off, summary off, buffers off)
  select * from sk_o join sk_i2 using (k);
select count(*), md5(string_agg(sk_o.id || ':' || sk_i2.v, ','))
  from sk_o join sk_i2 using (k);
-- outer and inner joins keep or return the unmatched rows, skew ones last
select count(*), md5(string_agg(coalesce(sk_o.id::text, '-') || ':' || sk_i.v, ','))
  from sk_o right join sk_i using (k);
select count(*), md5(string_agg(sk_o.id || ':' || coalesce(sk_i2.v, '-'), ','))
  from sk_o left join sk_i2 on sk_o.k = sk_i2.k + 40;
select count(*), md5(string_agg(coalesce(sk_o.id::text, '-') || ':' || coalesce(sk_i2.v, '-'), ','))
  from sk_o full join sk_i2 on sk_o.k = sk_i2.k + 40;
select count(*) from sk_o where exists (select from sk_i2 where sk_i2.k = sk_o.k);
-- not a plain column, or two keys: no skew buckets
explain (analyze, costs off, timing off, summary off, buffers off)
  select * from sk_o join sk_i on sk_o.k + 0 = sk_i.k;
select count(*), md5(string_agg(sk_o.id || ':' || sk_i.v, ','))
  from sk_o join sk_i on sk_o.k + 0 = sk_i.k;
explain (analyze, costs off, timing off, summary off, buffers off)
  select * from sk_o join sk_i on sk_o.k = sk_i.k and sk_o.id % 1 = sk_i.k % 1;
select count(*), md5(string_agg(sk_o.id || ':' || sk_i.v, ','))
  from sk_o join sk_i on sk_o.k = sk_i.k and sk_o.id % 1 = sk_i.k % 1;
reset work_mem;
