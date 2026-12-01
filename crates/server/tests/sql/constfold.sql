-- P1-25: constant folding at plan time (eval_const_expressions). Constant
-- errors come from planning (before the row description), constant arms
-- of CASE/COALESCE/AND/OR go, EXPLAIN shows the folded expressions.
-- Compared with stock statement by statement.

-- errors while planning
select 1/0;
select true::text::int4;
select 'abc'::int;
values (1/0);
select x from (select 1/0 as x) s where false;
select 1 where 1/0 = 1 and false;
select 1 where false and 1/0 = 1;
select case when false then 1/0 else 1 end;
select case 0 when 0 then 1 else 1/0 end;
select case 1 when 0 then 1/0 else 2 end;
select coalesce(1, 1/0);
select greatest(1, 2, null), least(1/1, 3);
select 'abc'::varchar(2);
select nullif(1, 1), nullif(1, null), nullif(null::int, 1);
select 1 is distinct from 2, null::int is distinct from null, 1 is distinct from null;

create table cf (a int, b text, c bool);
insert into cf values (1, 'x', true), (2, null, false), (null, 'y', null);
select case when a > 0 then 1/0 end from cf;
select a from cf where 1/0 = 1;
select coalesce(null, a, 1/0) from cf;
select 1/0 from cf where false;
insert into cf values (1/0, 'z', true);
select * from cf where a = 1::bigint + 0;
select * from cf where false;
select count(*) from cf where false;
select * from cf where c = true order by a;
select * from cf where c <> true order by a;
select * from cf where not (a > 1) order by a;
select * from cf where a is distinct from null order by a;

-- EXPLAIN shows folded constants
explain (costs off) select * from cf where a = any('{1,2,3}');
explain (costs off) select * from cf where a = any(array[1,2,3]);
explain (costs off) select * from cf where a in (1, 2);
explain (costs off) select * from cf where a = 1 + 1;
explain (costs off) select * from cf where a > 1 and true;
explain (costs off) select * from cf where not (a > 1);
explain (costs off) select * from cf where not (a > 1 and b = 'x');
explain (costs off) select * from cf where not (a = any('{1,2}'));
explain (costs off) select * from cf where not (a is null) and not (c is true);
explain (costs off) select * from cf where not not c;
explain (costs off) select * from cf where c = true;
explain (costs off) select * from cf where c <> true;
explain (costs off) select * from cf where (a > 1 or false) and (null::bool or a < 5);
explain (costs off) select * from cf where (a = 1 and b = 'x') or (a = 1 and c);
explain (costs off) select * from cf where (a = 1 and b = 'x') or a = 1;
explain (costs off) select * from cf where a = 1 or null;
explain (costs off) select * from cf where a is distinct from null;
explain (costs off) select * from cf where a is not distinct from 1;
explain (costs off) select * from cf where 1 is distinct from 2;
explain (costs off) select * from cf where coalesce(a, 2) > 1 and coalesce(null, a) > 1;
explain (costs off) select * from cf where nullif(a, null) > 1;
explain (costs off) select * from cf where (a > 1) is true;
explain (costs off) select * from cf where null::int is null;
explain (costs off) select * from cf where b collate "C" > 'x';
explain (costs off) select * from cf where now() is null;
explain (costs off, verbose) select 1 + 2, upper('abc'), length('abc'::varchar(3)), now() is null, (1)::numeric, 'a' collate "C", '1'::text::int;
explain (costs off, verbose) select a + (2 * 3), case when 1 = 1 then a end, case a when 1 then 'one' else 'other' end from cf;
explain (costs off, verbose) select array[1,2]::text[], '{1,2}'::int[]::bigint[], 'abc'::varchar(2) from cf;
explain (costs off, verbose) select make_interval(1), length(b) from cf;
explain (costs off, verbose) select 3 where 1 = 1;

-- a constant FALSE qual empties the scan or join
explain (costs off) select * from cf where false;
explain (costs off) select * from cf where a > 1 and (1 = 0);
explain (costs off) select * from cf where a > 1 and null::bool;
explain (costs off) select * from cf t1, cf t2 where false;
explain (costs off) select * from cf t1 join cf t2 on false;
explain (costs off) select * from cf t1, cf t2 where t1.a = t2.a and null::bool;
explain (costs off, verbose) select a, b from cf t1 where false;
explain (costs off) select * from cf where false order by a;
explain (costs off) select 1 where false;
explain select * from cf where false;
explain select * from cf t1 join cf t2 on false;
