-- P4-6: Gather and Gather Merge run worker threads: the same rows as
-- without workers, Workers Launched and per-worker loops in EXPLAIN
-- ANALYZE, LIMIT stopping workers early, errors and notices raised in a
-- worker (CONTEXT: parallel worker), debug_parallel_query, the
-- max_parallel_workers limit and parallel_leader_participation; workers
-- sharing parallel index, bitmap heap scans, Parallel Append and Parallel
-- Hash.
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
-- Parallel Index Scan and Index Only Scan share a btree position, a
-- Parallel Bitmap Heap Scan its bitmap's pages, a Parallel Append its
-- subplans and a Parallel Hash its inner rows
set min_parallel_table_scan_size = 0;
set min_parallel_index_scan_size = 0;
create index pbig_a on pbig (a);
create index pbig_b on pbig (b);
vacuum analyze pbig;
create function pworkers(q text) returns setof text language sql as $$
  select regexp_replace(ln, ' \(actual.*', '') from pexplain(q) ln
    where ln ~ 'Gather|Workers|Parallel|Append|Join' $$;
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select count(*), sum(b) from pbig where a < 50000;
select count(*), sum(b) from pbig where a < 50000;
select * from pexplain('select count(*), sum(b) from pbig where a < 50000');
select count(*), sum(a) from pbig where b between 1 and 3;
select count(*), sum(a) from pbig where a > 10;
select * from pexplain('select count(*), sum(a) from pbig where a > 10');
select count(*), sum(a) from pbig where a > 99990 or a < 3;
select count(*) from (select a from pbig where a > 100 limit 7) s;
explain (costs off) select a, c from pbig where a < 20000 order by a;
select a, c from pbig where a < 20000 order by a limit 4 offset 50;
select count(*) from (select a, lag(a) over (order by a) l from
  (select a from pbig where a < 20000 order by a) s) t where l <> a - 1;
set enable_indexscan = off;
set enable_bitmapscan = on;
explain (costs off) select count(*), sum(a) from pbig where b between 1 and 3;
select count(*), sum(a) from pbig where b between 1 and 3;
select count(*), sum(a) from pbig where b = 7 or a < 100;
select ln from pexplain('select count(*), sum(a) from pbig where b between 1 and 3') ln
  where ln !~ 'Heap Blocks';
select count(*) from (select a from pbig where b = 7 limit 9) s;
reset enable_indexscan;
reset enable_seqscan;
create table ppart (a int, b int) partition by range (a);
create table ppart1 partition of ppart for values from (0) to (30000);
create table ppart2 partition of ppart for values from (30000) to (60000);
create table ppart3 partition of ppart for values from (60000) to (100001);
insert into ppart select a, b from pbig;
vacuum analyze ppart;
explain (costs off) select count(*), sum(a) from ppart;
select count(*), sum(a) from ppart;
select * from pworkers('select count(*), sum(a) from ppart');
select count(*), sum(a) from ppart where a > 40000;
select count(*) from (select a from ppart limit 11) s;
alter table ppart1 set (parallel_workers = 0);
alter table ppart2 set (parallel_workers = 0);
alter table ppart3 set (parallel_workers = 0);
explain (costs off) select count(*), sum(a) from ppart;
select count(*), sum(a) from ppart;
select * from pexplain('select count(*), sum(a) from ppart');
select count(*), sum(b) from (select a, b from pbig union all select a, b from ppart where b < 3) s;
alter table ppart1 reset (parallel_workers);
alter table ppart2 reset (parallel_workers);
alter table ppart3 reset (parallel_workers);
explain (costs off) select count(*), sum(r.b) from pbig r join pbig s using (a);
select count(*), sum(r.b) from pbig r join pbig s using (a);
select * from pworkers('select count(*) from pbig r join pbig s using (a)');
select count(*) from pbig r where exists (select 1 from pbig s where s.a = r.a and s.b < 5);
select count(*) from pbig r where not exists (select 1 from pbig s where s.a = r.a and s.b < 5);
select count(*), sum(s.b) from pbig r left join (select * from pbig where b < 10) s using (a);
select count(*) from (select r.a from pbig r join pbig s using (a) limit 10) x;
set work_mem = '64kB';
select count(*), sum(s.a) from pbig r join pbig s using (a);
select * from pworkers('select count(*) from pbig r join pbig s using (a)');
reset work_mem;
set parallel_leader_participation = off;
select count(*), sum(s.a) from pbig r join pbig s using (a);
select count(*) from pbig r join pbig s using (a) where 1 / (s.a - 7000) > 0;
select count(*) from ppart where 1 / (a - 70000) > 0;
reset parallel_leader_participation;
-- one shared Parallel Hash table: batches spilled to shared files, outer
-- rows partitioned, match flags shared by RIGHT and FULL joins; NULL and
-- skewed keys
create table pk as select g as a,
  case when g % 7 = 0 then null when g % 3 = 0 then 42 else g * 3 end as k
  from generate_series(1, 40000) g;
alter table pk set (parallel_workers = 2);
analyze pk;
create function pbatches(q text) returns setof text language sql as $$
  select regexp_replace(ln, '.*(Batches: \d+).*', '\1') from pexplain(q) ln
    where ln ~ 'Batches' $$;
set enable_mergejoin = off;
set enable_nestloop = off;
set work_mem = '64kB';
set hash_mem_multiplier = 1;
explain (costs off) select count(*) from pbig r full join pk s on r.a = s.k;
select count(*), sum(r.a), sum(s.a), count(r.a), count(s.a) from pbig r full join pk s on r.a = s.k;
select * from pworkers('select count(*) from pbig r full join pk s on r.a = s.k');
select * from pbatches('select count(*) from pbig r full join pk s on r.a = s.k');
explain (costs off) select count(*) from pbig r right join pk s on r.a = s.k;
select count(*), sum(r.a), sum(s.a), count(r.a) from pbig r right join pk s on r.a = s.k;
select * from pworkers('select count(*) from pbig r right join pk s on r.a = s.k');
select count(*), sum(r.a), sum(s.a) from pk s left join pbig r on r.a = s.k;
select count(*), sum(s.a) from pk s where not exists (select 1 from pbig r where r.a = s.k);
select count(*), sum(r.b) from pbig r full join pk s on r.b = s.k where r.b is null or s.k is null;
select count(*) from (select * from pbig r full join pk s on r.a = s.k limit 9) x;
select count(*), sum(r.a) from pbig r full join (select * from pk where a < 0) s on r.a = s.k;
select count(*), sum(s.a) from (select * from pbig where a < 0) r full join pk s on r.a = s.k;
set parallel_leader_participation = off;
select count(*), sum(r.a), sum(s.a), count(r.a), count(s.a) from pbig r full join pk s on r.a = s.k;
reset parallel_leader_participation;
set max_parallel_workers = 0;
select count(*), sum(r.a), sum(s.a), count(r.a), count(s.a) from pbig r full join pk s on r.a = s.k;
reset max_parallel_workers;
reset work_mem;
select count(*), sum(r.a), sum(s.a), count(r.a), count(s.a) from pbig r full join pk s on r.a = s.k;
select * from pbatches('select count(*) from pbig r full join pk s on r.a = s.k');
-- notices from workers while the leader waits for them to finish hashing
create function pnote(int) returns bool language plpgsql parallel safe as $$
begin
  raise notice 'hashing';
  return true;
end $$;
set debug_parallel_query = regress;
select count(*) from pbig r join pk s on r.a = s.k where case when s.a % 1000 = 0 then pnote(s.a) else true end;
reset debug_parallel_query;
-- Parallel TID Range Scan: the participants share the blocks in range
set enable_seqscan = off;
explain (costs off) select count(*), sum(a) from pbig where ctid > '(100,0)' and ctid < '(600,5)';
select count(*), sum(a) from pbig where ctid > '(100,0)' and ctid < '(600,5)';
select * from pworkers('select count(*) from pbig where ctid > ''(100,0)'' and ctid < ''(600,5)''');
select count(*), sum(a) from pbig where ctid >= '(0,1)';
select count(*), sum(a) from pbig where ctid > '(100000,1)';
reset enable_seqscan;
reset enable_mergejoin;
reset enable_nestloop;
reset hash_mem_multiplier;
reset min_parallel_table_scan_size;
reset min_parallel_index_scan_size;
-- workers counted in pg_stat_database
select pg_stat_force_next_flush();
select parallel_workers_to_launch > 0 as to_launch, parallel_workers_launched > 0 as launched
  from pg_stat_database where datname = current_database();
-- P5-35: InitPlans read below a Gather run once, in the leader, which hands
-- the workers their values (execParallel.c ExecInitParallelPlan initParam)
set min_parallel_table_scan_size = 0;
select * from pexplain('select count(*), sum(a) from pbig where a > (select avg(a) from pbig where b = 3)');
select count(*), sum(a) from pbig where a > (select avg(a) from pbig where b = 3);
select count(*), sum(a) from pbig where a > (select max(a) - 50 from pbig) and b < (select 5);
select count(*) from pbig where c > (select max(c) from psmall p join pbig q on p.a = q.a);
reset min_parallel_table_scan_size;
