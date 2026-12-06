-- P1-284: hash join batch counts in EXPLAIN ANALYZE (private and Parallel
-- Hash, as join_hash.sql checks them), SubPlans of a Hash node's keys, and
-- select_parallel.sql's plan shapes (projection under Gather Merge,
-- hashed NOT IN under Gather, an aggregate over a correlated subquery,
-- a LATERAL subquery with an outer ORDER BY key).
create function hash_batches(query text)
returns table (original int, final int) language plpgsql as $$
declare
  p json;
  n json;
begin
  for p in execute 'explain (analyze, format ''json'') ' || query loop
    n := json_extract_path(p, '0', 'Plan');
    while n->>'Node Type' <> 'Hash' loop
      n := n->'Plans'->(json_array_length(n->'Plans') - 1);
    end loop;
    original := n->>'Original Hash Batches';
    final := n->>'Hash Batches';
    return next;
  end loop;
end;
$$;
create table hs as select generate_series(1, 20000) as id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' as t;
alter table hs set (parallel_workers = 2);
analyze hs;
create table hbig as select generate_series(1, 20000) as id, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' as t;
alter table hbig set (autovacuum_enabled = 'false', parallel_workers = 2);
analyze hbig;
update pg_class set reltuples = 1000 where relname = 'hbig';
create table hskew (id int, t text);
alter table hskew set (autovacuum_enabled = 'false', parallel_workers = 2);
analyze hskew;
insert into hskew select 42, 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' from generate_series(1, 20000);
update pg_class set reltuples = 2, relpages = pg_relation_size('hskew') / 8192
  where relname = 'hskew';
set parallel_setup_cost = 0;
set min_parallel_table_scan_size = 0;
set hash_mem_multiplier = 1.0;
set max_parallel_workers_per_gather = 0;
set work_mem = '4MB';
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hs s using (id)');
set work_mem = '128kB';
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hs s using (id)');
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hbig s using (id)');
select * from hash_batches('select count(*) from hs r join hskew s using (id)');
set max_parallel_workers_per_gather = 2;
set enable_parallel_hash = off;
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hs s using (id)');
set enable_parallel_hash = on;
set work_mem = '192kB';
explain (costs off) select count(*) from hs r join hs s using (id);
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hs s using (id)');
set max_parallel_workers_per_gather = 1;
select original > 1 as multi, final > original as grew
  from hash_batches('select count(*) from hs r join hbig s using (id)');
set work_mem = '128kB';
select * from hash_batches('select count(*) from hs r join hskew s using (id)');
reset work_mem;
reset hash_mem_multiplier;
reset parallel_setup_cost;
reset min_parallel_table_scan_size;
reset max_parallel_workers_per_gather;
-- SubPlans in the inner hash keys show under the Hash node
create table hj1 (a text, b int, id int);
create table hj2 (a bool, id int, b text, c int);
set enable_sort = off;
set from_collapse_limit = 1;
explain (costs off, verbose)
select hj1.a, hj2.a from hj1, hj2
where hj1.id = (select 1 where hj2.id = 1)
  and (select hj1.b * 5) = (select hj2.c * 5)
  and hj1.a <> hj2.b;
reset enable_sort;
reset from_collapse_limit;
-- select_parallel shapes
create table pq (ten int, two int, tenthous int, hundred int, thousand int);
insert into pq select g % 10, g % 2, g, g % 100, g % 1000 from generate_series(1, 10000) g;
analyze pq;
create table pq2 as select * from pq;
analyze pq2;
create function pq_func(v int) returns int as 'begin return v + 10; end'
  language plpgsql parallel safe;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 4;
explain (costs off, verbose)
  select ten, pq_func(ten) from pq where ten < 100 order by ten;
alter table pq2 set (parallel_workers = 0);
explain (costs off)
  select count(*) from pq where (two, ten) not in
  (select hundred, thousand from pq2 where thousand > 100);
select count(*) from pq where (two, ten) not in
  (select hundred, thousand from pq2 where thousand > 100);
explain (costs off)
  select count(*) from pq where pq.tenthous = (select max(pq2.tenthous) from pq2);
explain (costs off)
  select (select max((select p1.two from pq2 p1 where p1.tenthous = p2.tenthous)))
  from pq p2;
select (select max((select p1.two from pq2 p1 where p1.tenthous = p2.tenthous)))
  from pq p2 where p2.tenthous < 20;
explain (costs off)
select * from pq t1
    left join lateral
      (select t1.tenthous as x, * from pq2 t2 order by 1) t2
    on true
where t1.two > t2.two;
