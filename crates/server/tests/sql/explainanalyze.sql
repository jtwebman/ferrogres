-- P1-68: EXPLAIN ANALYZE against a stock server. Output with timing,
-- summary and costs off is deterministic except for memory sizes, which
-- the filter below masks (like the regression suite's explain_filter).
-- Tables are never analyzed, so both servers plan without statistics.

create function ef(query text) returns setof text language plpgsql as
$$
declare ln text;
begin
    for ln in execute query
    loop
        ln := regexp_replace(ln, '(Memory( Usage)?|Maximum Storage|Disk): \d+kB', '\1: NkB', 'g');
        ln := regexp_replace(ln, 'Buckets: \d+', 'Buckets: N', 'g');
        ln := regexp_replace(ln, 'Memory: \d+', 'Memory: N', 'g');
        return next ln;
    end loop;
end;
$$;

create table ea1 (a int4, b text) with (autovacuum_enabled = off);
create table ea2 (a int4, c int4) with (autovacuum_enabled = off);
insert into ea1 select i, 'x' || i from generate_series(1, 100) i;
insert into ea2 select i % 20, i from generate_series(1, 200) i;
create table ea3 (a int4, c int4) with (autovacuum_enabled = off);
insert into ea3 select i % 20, i from generate_series(1, 200) i;
create index ea3_a on ea3 (a);

-- scans and filters
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a > 90');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a > 90 and b <> ''x95''');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select 1');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 limit 5');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where false');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) values (1), (2), (3)');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from generate_series(1, 7)');

-- sort, aggregates
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 order by b');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 order by b limit 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select count(*), sum(a) from ea1');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a % 5, count(*) from ea1 group by 1');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a % 5, count(*) from ea1 group by 1 having count(*) > 100');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select distinct a % 5 from ea1');

-- joins
set enable_mergejoin = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 join ea2 on ea1.a = ea2.a');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 join ea2 on ea1.a = ea2.a and ea2.c > 150');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 left join ea2 on ea1.a = ea2.a where ea1.a > 15');
set enable_hashjoin = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1, ea2 where ea1.a < ea2.a and ea1.a < 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a < 0');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 join (select * from ea2 where c < 0) s on ea1.a < s.a');
reset enable_hashjoin;
reset enable_mergejoin;

-- index and bitmap scans
set enable_seqscan = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 where a = 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 where a = 3 and c > 100');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a from ea3 where a = 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 where a in (1, 2, 3)');
set enable_indexscan = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 where a = 3');
reset enable_indexscan;
reset enable_seqscan;

-- subplans, CTEs, set operations
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a = (select max(a) from ea2)');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a, (select count(*) from ea2 where ea2.a = ea1.a) from ea1 where a < 4');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) with c as materialized (select * from ea1 where a < 5) select * from c union all select * from c');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a from ea1 where a < 5 union select a from ea2 where a < 5');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) with recursive r(n) as (select 1 union all select n + 1 from r where n < 5) select * from r');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a, row_number() over (order by a) from ea1 where a < 5');

-- options and formats
select ef('explain (analyze, costs off, summary off, buffers off) select * from ea1 where a > 98') ~ 'time=' as has_time;
select ef('explain (analyze, costs off, timing off, summary off, buffers off, format json) select * from ea1 where a > 90');
explain (analyze, costs off, timing off, summary off, buffers off, format xml) select * from ea1 where a > 90;
select ef('explain (analyze, costs off, timing off, summary off, buffers off, format yaml) select * from ea1 where a > 90');
select ef('explain (analyze, verbose, costs off, timing off, summary off, buffers off) select a, b from ea1 where a > 97');
select ef('explain (analyze, costs on, timing off, summary off, buffers off) select * from ea1 where a > 97');
select ef('explain (analyze, costs off, timing off, summary off, buffers off, format json) select * from ea1 join ea2 on ea1.a = ea2.a where ea1.a < 2');

-- DML really runs
select ef('explain (analyze, costs off, timing off, summary off, buffers off) insert into ea1 select i, ''n'' from generate_series(1000, 1009) i');
select count(*) from ea1;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) update ea1 set b = ''u'' where a > 1005');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) delete from ea1 where a >= 1000');
select count(*) from ea1;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) insert into ea1 values (5000, ''r'') returning *');
begin;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) delete from ea1 where a = 5000');
rollback;
select count(*) from ea1 where a = 5000;

-- errors
explain (analyze, generic_plan) select 1;
explain (timing on) select 1;
explain (analyze, buffers off) select 1 / 0;
