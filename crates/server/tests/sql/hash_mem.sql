-- P5-66: hash join and hash aggregate memory/spill figures of EXPLAIN ANALYZE
-- (stored tuple sizes from the columns' typlen/typalign: bool, int2, "char").
create function hash_stats(q text, strip text default '$^') returns setof text language plpgsql as $$
declare ln text;
begin
  for ln in execute 'explain (analyze, costs off, timing off, summary off) ' || q loop
    if ln ~ 'Batches' then
      return next regexp_replace(trim(ln), strip, '');
    end if;
  end loop;
end $$;
set max_parallel_workers_per_gather = 0;
set enable_mergejoin = off;
set enable_nestloop = off;
set enable_sort = off;
create table hj_o (k int, b bool, s int2, c "char", t text, f float4, q1 bool, q2 bool, q3 bool, q4 bool, q5 bool);
insert into hj_o select g, g % 3 = 0, (g % 300)::int2, chr(65 + g % 20)::"char", md5(g::text), g::float4,
  g % 3 = 0, g % 4 = 0, g % 5 = 0, g % 6 = 0, g % 7 = 0
  from generate_series(1, 30000) g;
create table hj_i (k int, b bool, s int2, c "char", t text, f float4, q1 bool, q2 bool, q3 bool, q4 bool, q5 bool);
insert into hj_i select g % 20000, g % 2 = 0, (g % 500)::int2, chr(65 + g % 7)::"char", md5((g % 100)::text), g::float4,
  g % 3 = 0, g % 4 = 0, g % 5 = 0, g % 6 = 0, g % 7 = 0
  from generate_series(1, 60000) g;
analyze hj_o;
analyze hj_i;
-- hash join: Buckets / Batches / Memory Usage
set work_mem = '64kB';
select hash_stats('select o.k, o.b, o.s, o.c from hj_o o join hj_i i on o.k = i.k');
select hash_stats('select o.k, o.b, o.s, o.c, o.t, o.f from hj_o o join hj_i i on o.k = i.k');
select hash_stats('select i.k, i.b, i.s, i.c from hj_i o join hj_o i on o.k = i.k');
select hash_stats('select o.k, o.b, o.c from hj_o o left join hj_i i on o.k = i.k');
set work_mem = '256kB';
select hash_stats('select o.k, o.b, o.s, o.c, o.f from hj_o o join hj_i i on o.k = i.k');
select hash_stats('select o.k, o.b, o.q1, o.q2, o.q3, o.q4, o.q5 from hj_o o join hj_i i on o.k = i.k');
select hash_stats('select o.k, o.q1, o.q2, o.q3, o.q4, o.q5, o.s, o.c from hj_o o left join hj_i i on o.k = i.k');
-- hash aggregate, no spill: Memory Usage
set work_mem = '1GB';
select hash_stats('select k % 1, count(*) from hj_i group by 1');
select hash_stats('select k % 300, count(*) from hj_i group by 1');
select hash_stats('select k, s, c, count(*) from hj_i group by 1, 2, 3');
select hash_stats('select k, count(*) from hj_i group by 1');
select hash_stats('select t, count(*) from hj_i group by 1');
select hash_stats('select s, b, count(*) from hj_i group by 1, 2');
select hash_stats('select k, b, s, c, f, count(*) from hj_i group by 1, 2, 3, 4, 5');
-- hash aggregate spilling: Batches, peak Memory Usage and Disk Usage (P5-68:
-- bump blocks capped at work_mem/16, spilled tuples in the scan's physical
-- tlist shape)
set work_mem = '64kB';
select hash_stats('select k, q1, q2, q3, q4, q5, count(*) from hj_i group by 1, 2, 3, 4, 5, 6');
select hash_stats('select b, s, c, count(*) from hj_i group by b, s, c, k');
select hash_stats('select b, c, k, count(*), sum(s) from hj_i group by b, c, k');
select hash_stats('select s, count(*) from hj_i group by s, k');
select hash_stats('select k, count(*) from hj_i group by k');
select hash_stats('select k, c, f, count(*) from hj_i group by k, c, f');
select hash_stats('select distinct k, s from hj_i');
-- by-reference transition states (the aggregate context's AllocSet)
select hash_stats('select k, string_agg(t, '','') from hj_i group by k');
select hash_stats('select k % 1000, string_agg(t, '',''), array_agg(t) from hj_i group by 1');
select hash_stats('select k, array_agg(s) from hj_i group by k');
select hash_stats('select k, sum(k::numeric) from hj_i group by k');
select hash_stats('select s, sum(k::numeric * 10000 + 0.5) from hj_i group by s');
select hash_stats('select k, var_samp(k::numeric) from hj_i group by k');
select hash_stats('select k, avg(f), avg(s), sum(k::int8) from hj_i group by k');
select hash_stats('select k, min(k::numeric), max(t) from hj_i group by k');
-- bucket arrays growing in the table's AllocSet (1, 2 and 3 keys)
set work_mem = '1GB';
select hash_stats('select k, count(*) from hj_i where k % 7 = 0 and k % 3 = 0 group by k');
select hash_stats('select k, b, count(*) from hj_i where k % 70 = 0 group by k, b');
select hash_stats('select k, b, s, count(*) from hj_i where k % 7 = 0 and k % 3 = 0 group by k, b, s');
