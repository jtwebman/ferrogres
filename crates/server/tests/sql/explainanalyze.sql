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
        ln := regexp_replace(ln, 'time=[0-9.]+\.\.[0-9.]+', 'time=N..N', 'g');
        ln := regexp_replace(ln, '(Planning|Execution) Time: [0-9.]+ ms', '\1 Time: N ms', 'g');
        ln := regexp_replace(ln, 'time=[0-9.]+ calls', 'time=N calls', 'g');
        ln := regexp_replace(ln, 'output=[0-9]+kB', 'output=NkB', 'g');
        ln := regexp_replace(ln, 'time=[0-9.]+ ms', 'time=N ms', 'g');
        ln := regexp_replace(ln, 'used=[0-9]+kB  allocated=[0-9]+kB', 'used=NkB  allocated=NkB', 'g');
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

-- more node types
set enable_mergejoin = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 a join ea1 b on a.a = b.a + 90 where a.a > 95');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 right join ea2 on ea1.a = ea2.c where ea2.c < 5');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 full join ea2 on ea1.a = ea2.c');
reset enable_mergejoin;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a from ea1 intersect select a from ea2');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a from ea1 except all select a from ea2');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a from ea1 union all select a from ea2 order by 1 limit 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a, sum(c) from ea2 group by a having sum(c) > 1000');
set enable_hashagg = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a, sum(c) from ea2 group by a');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select distinct a from ea2');
reset enable_hashagg;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select a, sum(c) over (partition by a order by c) from ea2 where a < 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 order by a desc limit 2 offset 3');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 limit 0');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a = any (array[1, 2, 3])');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea1 where a < 3 or a > 98');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 where a = 3 order by c');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from ea3 order by a limit 5');

-- timing and summary
set enable_mergejoin = off;
select ef('explain (analyze, costs off, buffers off) select * from ea1 where a > 98');
select ef('explain (analyze, costs off, timing off, buffers off) select * from ea1 where a > 98');
select ef('explain (analyze, costs off, summary off, buffers off) select * from ea1 join ea2 on ea1.a = ea2.a');
select ef('explain (analyze, costs off, buffers off, format json) select * from ea1 where a > 98')
  ~ '"Actual Startup Time": [0-9.]+,\n +"Actual Total Time": [0-9.]+,\n +"Actual Rows": 3.00,\n +"Actual Loops": 1,' as json_times;
select ef('explain (analyze, costs off, buffers off, format json) select * from ea1 where a > 98')
  ~ '"Planning Time": [0-9.]+,\n +"Triggers": \[\n +\],\n +"Execution Time": [0-9.]+\n' as json_summary;
select ef('explain (analyze, verbose, costs off, summary off, timing off, buffers off) select * from ea1 join ea2 on ea1.a = ea2.a where ea2.c > 195');
select ef('explain (analyze, costs off, summary off, timing off, buffers off) select * from ea1 where false');

reset enable_mergejoin;

-- triggers
create table eat (a int4 primary key, b int4);
create table eac (a int4 references eat, c int4);
create function eat_trg() returns trigger language plpgsql as $$ begin return new; end $$;
create trigger eat_ai after insert on eat for each row execute function eat_trg();
create trigger eat_bs before insert on eat for each statement execute function eat_trg();
select ef('explain (analyze, costs off, timing off, summary off, buffers off) insert into eat select i, i from generate_series(1, 5) i');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) insert into eac select i, i from generate_series(1, 5) i');
select ef('explain (analyze, costs off, timing off, summary off, buffers off, verbose) insert into eac select i, i from generate_series(1, 3) i');
select ef('explain (analyze, costs off, timing off, summary off, buffers off, format json) insert into eat values (10, 10)');
select ef('explain (analyze, costs off, summary off, buffers off) delete from eat where a = 10');

-- serialize and memory
select ef('explain (analyze, costs off, summary off, buffers off, serialize) select * from ea1 where a > 98');
select ef('explain (analyze, costs off, summary off, timing off, buffers off, serialize binary) select * from ea1 where a > 98');
select ef('explain (analyze, costs off, summary off, timing off, buffers off, serialize text, format yaml) select * from ea1 where a > 98');
select ef('explain (costs off, memory) select * from ea1 where a > 98');
select ef('explain (analyze, costs off, summary off, timing off, buffers off, memory) select * from ea1 where a > 98');

-- errors
explain (analyze, generic_plan) select 1;
explain (timing on) select 1;
explain (analyze, buffers off) select 1 / 0;
