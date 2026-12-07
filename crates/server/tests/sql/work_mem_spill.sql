-- P2-57: sorts and hash joins past work_mem spill to temporary files:
-- the same rows (and row order) at 64kB as in memory, EXPLAIN ANALYZE's
-- sort methods and hash batch counts, temp_file_limit, and no temporary
-- files left behind, also after an error.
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
-- no statistics for big.k: a hash join's skew buckets come from the outer
-- key's most common values, and big is bigger than ANALYZE's random
-- sample, which sometimes yields enough of them (>= 1% of the rows) to use
-- skew on one server and not the other (sql/hash_skew.sql tests skew)
alter table big alter column k set statistics 0;
analyze big;
analyze big2;
set max_parallel_workers_per_gather = 0;
set log_temp_files = 0;

-- sorts: in memory, then past work_mem (external merge, several passes)
select md5(string_agg(t || id, ',')) from (select t, id from big order by t, id) s;
select md5(string_agg(k || ':' || id, ',')) from (select k, id from big order by k desc, id) s;
set work_mem = '64kB';
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from big order by t');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select id from big order by id desc');
select md5(string_agg(t || id, ',')) from (select t, id from big order by t, id) s;
select md5(string_agg(k || ':' || id, ',')) from (select k, id from big order by k desc, id) s;
select id, t from big order by t, id limit 3 offset 39990;
select id from big order by id desc limit 3 offset 30000;
-- DISTINCT and merge joins over external sorts
set enable_hashagg = off;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select distinct k, t from big');
select count(*), md5(string_agg(k || t, ',')) from (select distinct k, t from big) s;
reset enable_hashagg;
set enable_hashjoin = off;
set enable_nestloop = off;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from big join big2 using (id)');
select count(*), md5(string_agg(big.t || big2.t, ',')) from big join big2 using (id);
select count(*), sum(big.id), sum(big2.id) from big full join big2 on big.id = big2.id + 1;
reset enable_hashjoin;
reset enable_nestloop;
-- hash joins in batches through temporary files: planned, and grown
-- past an underestimate (big3 claims 100 rows); rows in stock's order
set enable_mergejoin = off;
set enable_nestloop = off;
create table big3 as select * from big2;
alter table big3 set (autovacuum_enabled = false);
analyze big3;
update pg_class set reltuples = 100, relpages = pg_relation_size('big3') / 8192
  where relname = 'big3';
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from big join big2 using (id)');
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from big join big3 using (id)');
-- a merge join's inner Sort sorts for random access: one sorted tape
set enable_hashjoin = off;
set enable_mergejoin = on;
select explain_filter('explain (analyze, costs off, timing off, summary off, buffers off)
  select * from big join big3 using (id)');
select count(*), md5(string_agg(big.t || big3.t, ',')) from big join big3 using (id);
reset enable_hashjoin;
set enable_mergejoin = off;
select count(*), md5(string_agg(big.t || big2.t, ',')) from big join big2 using (id);
select count(*), md5(string_agg(big.t || big3.t, ',')) from big join big3 using (id);
select count(*), md5(string_agg(big.k || ':' || big2.id, ','))
  from big join big2 on big.k = big2.k and big.id < 300;
select count(*), md5(string_agg(coalesce(big2.t, '-'), ','))
  from big left join big2 on big.id = big2.id;
select count(*), md5(string_agg(coalesce(big.t, '-') || coalesce(big3.t, '-'), ','))
  from big3 left join big on big.id = big3.id + 1;
select count(*), md5(string_agg(coalesce(big.t, '-') || coalesce(big2.t, '-'), ','))
  from big full join big2 on big.id = big2.id + 1;
select count(*), md5(string_agg(t, ',')) from big
  where not exists (select 1 from big2 where big2.id = big.id);
select count(*), md5(string_agg(t, ',')) from big
  where exists (select 1 from big3 where big3.id = big.id);
-- an error while probing a later batch: its files go too
select count(*) from big join big2 on big.id = big2.id and big.k / (big2.id - 30000) >= 0;
select count(*) from pg_ls_tmpdir();
reset enable_mergejoin;
reset enable_nestloop;
select count(*) from pg_ls_tmpdir();

-- temp_file_limit
set temp_file_limit = '64kB';
select count(*) from (select * from big order by t) s;
select count(*) from pg_ls_tmpdir();
select count(*) from big join big2 using (id);
select count(*) from pg_ls_tmpdir();
reset temp_file_limit;
begin;
declare c cursor for select * from big order by t, id;
fetch 2 from c;
select count(*) > 0 as spilled from pg_ls_tmpdir();
rollback;
select count(*) from pg_ls_tmpdir();
reset work_mem;
select pg_stat_force_next_flush();
select temp_files > 0 as files, temp_bytes > 0 as bytes
  from pg_stat_database where datname = current_database();

-- the same hash joins in one batch
set enable_mergejoin = off;
set enable_nestloop = off;
select count(*), md5(string_agg(big.t || big3.t, ',')) from big join big3 using (id);
select count(*), md5(string_agg(coalesce(big.t, '-') || coalesce(big2.t, '-'), ','))
  from big full join big2 on big.id = big2.id + 1;
select count(*), md5(string_agg(t, ',')) from big
  where not exists (select 1 from big2 where big2.id = big.id);
