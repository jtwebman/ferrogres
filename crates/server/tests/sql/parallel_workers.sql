-- P4-6: Gather and Gather Merge run worker threads: the same rows as
-- without workers, Workers Launched and per-worker loops in EXPLAIN
-- ANALYZE, LIMIT stopping workers early, errors and notices raised in a
-- worker (CONTEXT: parallel worker), debug_parallel_query, the
-- max_parallel_workers limit and parallel_leader_participation.
create table pbig as
  select g as a, g % 100 as b, md5(g::text) as c from generate_series(1, 100000) g;
alter table pbig set (parallel_workers = 2);
analyze pbig;
create table psmall as select g as a from generate_series(1, 10) g;
analyze psmall;
create function pexplain(q text) returns setof text language plpgsql as $$
declare ln text;
begin
  for ln in execute 'explain (analyze, costs off, timing off, summary off, buffers off) ' || q loop
    ln := regexp_replace(ln, 'Memory: \S*', 'Memory: xxx');
    return next ln;
  end loop;
end $$;
create function pnotice(int) returns bool language plpgsql parallel safe as $$
begin
  raise notice 'row %', $1;
  return true;
end $$;
-- the same rows without workers
select count(*), sum(a), sum(b), min(c), max(c) from pbig;
select b, count(*), sum(a) from pbig group by b order by b limit 5;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
-- counts and sums
explain (costs off) select count(*), sum(a), sum(b) from pbig;
select count(*), sum(a), sum(b), min(c), max(c) from pbig;
select b, count(*), sum(a) from pbig group by b order by b limit 5;
select count(*) from pbig where c like 'a%';
select count(distinct b) from pbig;
select * from pexplain('select count(*), sum(a) from pbig');
select * from pexplain('select a from pbig where b = 3');
-- Gather Merge
explain (costs off) select a, b from pbig where b < 3 order by a;
select a, b from pbig where b < 3 order by a limit 10 offset 100;
select sum(a), count(*) from (select a from pbig where b < 3 order by c) s;
select * from pexplain('select a from pbig where b = 7 order by c');
select a, c from pbig where b = 1 order by c desc limit 3;
-- LIMIT stops the workers early
select count(*) from (select a from pbig limit 5) s;
select count(*) from (select a from pbig where b = 1 limit 7) s;
select regexp_replace(ln, 'rows=[0-9.]+ ', 'rows=N ') from pexplain('select a from pbig limit 5') ln;
-- a rescanned Gather launches its workers again
set enable_hashjoin = off;
set enable_mergejoin = off;
set enable_material = off;
select count(*) from psmall s, pbig p where p.b = s.a;
select * from pexplain('select count(*) from psmall s, pbig p where p.b = s.a and s.a < 3');
reset enable_hashjoin;
reset enable_mergejoin;
reset enable_material;
-- workers spill to temporary files of their own
set work_mem = '64kB';
set enable_parallel_hash = off;
explain (costs off) select count(*) from pbig r join pbig s using (a);
select count(*) from pbig r join pbig s using (a);
select sum(a), count(*) from (select a from pbig where b < 50 order by c) s;
reset work_mem;
reset enable_parallel_hash;
-- errors and notices in a worker
set parallel_leader_participation = off;
select * from pexplain('select count(*) from pbig');
select count(*) from pbig where 1 / (a - 70000) > 0;
select count(*) from pbig where a = 5 and pnotice(a);
reset parallel_leader_participation;
-- max_parallel_workers limits them
set max_parallel_workers = 1;
select * from pexplain('select count(*) from pbig');
set max_parallel_workers = 0;
select * from pexplain('select count(*) from pbig');
select count(*), sum(a) from pbig;
reset max_parallel_workers;
-- debug_parallel_query: one worker runs the whole plan
reset min_parallel_table_scan_size;
set debug_parallel_query = on;
explain (costs off) select a from psmall;
select * from pexplain('select a from psmall');
select sum(a) from psmall;
select 1 / (a - 5) from psmall;
select (a::text || repeat('x', 3000))::int from psmall where a = 2;
select count(*) from psmall where pnotice(a) and a = 4;
set debug_parallel_query = regress;
select * from pexplain('select a from psmall');
select 1 / (a - 5) from psmall;
reset debug_parallel_query;
-- workers counted in pg_stat_database
select pg_stat_force_next_flush();
select parallel_workers_to_launch > 0 as to_launch, parallel_workers_launched > 0 as launched
  from pg_stat_database where datname = current_database();
