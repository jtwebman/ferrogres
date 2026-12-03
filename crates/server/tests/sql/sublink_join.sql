-- P1-67 slice 1: IN / EXISTS / NOT EXISTS sublinks in WHERE pulled up
-- into semi and anti joins (pull_up_sublinks), planned as nested loop,
-- hash and merge joins, with the inner side made unique. Tables are
-- never analyzed (autovacuum off): both servers estimate without
-- statistics. Results are ordered.

create table sj1 (a int4, b text) with (autovacuum_enabled = off);
create table sj2 (a int4, c int4) with (autovacuum_enabled = off);
create table sj3 (c int4, d text) with (autovacuum_enabled = off);
create table sj4 (a int8, e int4) with (autovacuum_enabled = off);
insert into sj1 select i, 'x' || i from generate_series(1, 1000) i;
insert into sj1 values (null, 'null a'), (5, 'dup 5');
insert into sj2 select i % 500, i from generate_series(1, 2000) i;
insert into sj2 values (null, -1), (1001, -2);
insert into sj3 select i, 'y' || i from generate_series(1, 300) i;
insert into sj4 select i, i % 7 from generate_series(1, 50) i;
-- IN
explain select * from sj1 where a in (select a from sj2);
explain (costs off) select * from sj1 where a in (select a from sj2);
select count(*), sum(a) from sj1 where a in (select a from sj2);
explain select * from sj1 where a in (select a from sj2 where a < 10);
explain (costs off) select * from sj1 where a in (select a from sj2 where a < 10);
select * from sj1 where a in (select a from sj2 where a < 10) order by a, b;
explain select * from sj1 where a in (select a from sj2 where a < 400);
select count(*) from sj1 where a in (select a from sj2 where a < 400);
explain select * from sj3 where c in (select c from sj2);
select count(*) from sj3 where c in (select c from sj2);
explain select * from sj1 where a = any (select a from sj4);
select * from sj1 where a = any (select a from sj4 where e = 3) order by a;
select count(*) from sj1 where a in (select a + 1 from sj2);
explain (costs off) select * from sj1 where (a, b) in (select c, d from sj3);
select count(*) from sj1 where (a, b) in (select c, 'x' || c from sj3);
explain (costs off) select * from sj1 where a in (select a from sj2) and b like 'x1%';
select count(*) from sj1 where a in (select a from sj2) and b like 'x1%';
-- EXISTS
explain select * from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a);
explain (costs off) select * from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a);
select count(*), sum(a) from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a);
explain select * from sj3 where exists (select * from sj2 where sj2.c = sj3.c and sj2.c > 100);
select count(*) from sj3 where exists (select * from sj2 where sj2.c = sj3.c and sj2.c > 100);
explain (costs off) select * from sj1 where exists (select 1 from sj4 where sj4.a = sj1.a and sj4.e < sj1.a);
select * from sj1 where exists (select 1 from sj4 where sj4.a = sj1.a and sj4.e < sj1.a) order by a limit 5;
explain (costs off) select * from sj1 where exists (select 1 from sj2 where sj2.a < sj1.a and sj2.c = 7);
select count(*) from sj1 where exists (select 1 from sj2 where sj2.a < sj1.a and sj2.c = 7);
-- NOT EXISTS
explain select * from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
explain (costs off) select * from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
select * from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a) order by a limit 5;
select count(*) from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
explain select * from sj3 where not exists (select 1 from sj4 where sj4.e = sj3.c);
select * from sj3 where not exists (select 1 from sj4 where sj4.e = sj3.c) order by c limit 3;
explain (costs off) select * from sj2 where not exists (select 1 from sj3 where sj3.c = sj2.c and sj3.d <> 'y1');
select count(*) from sj2 where not exists (select 1 from sj3 where sj3.c = sj2.c and sj3.d <> 'y1');
-- with other joins
explain (costs off) select * from sj1 join sj3 on sj1.a = sj3.c where sj1.a in (select a from sj2);
select count(*) from sj1 join sj3 on sj1.a = sj3.c where sj1.a in (select a from sj2);
explain (costs off) select * from sj1, sj3 where exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c = sj3.c);
select count(*) from sj1, sj3 where exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c = sj3.c);
explain (costs off) select * from sj3 where not exists (select 1 from sj2 where sj2.c = sj3.c) and c in (select a from sj1);
select count(*) from sj3 where not exists (select 1 from sj2 where sj2.c = sj3.c) and c in (select a from sj1);
-- not pulled up
select count(*) from sj1 where a in (select a from sj2) or b = 'x1';
select count(*) from sj1 where not (a in (select a from sj2));
explain (costs off) select * from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a limit 1);
explain (costs off) select * from sj1 where a in (select a from sj2 where sj2.c > sj1.a);
select count(*) from sj1 where a in (select a from sj2 where sj2.c > sj1.a);
-- anti join below a clauseless join of its LHS
explain (costs off) select * from sj1, sj3 where not exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c = sj3.c);
select count(*) from sj1, sj3 where sj3.c < 20 and not exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c = sj3.c);
-- empty inner
select * from sj1 where not exists (select 1 from sj2 where false) order by a limit 2;
-- right semi / right anti hash joins
explain (costs off) select * from sj3 where c in (select a from sj1);
select count(*) from sj3 where c in (select a from sj1);
explain (costs off) select * from sj3 where not exists (select 1 from sj1 where sj1.a = sj3.c);
select * from sj3 where not exists (select 1 from sj1 where sj1.a = sj3.c) order by c;
explain (costs off) select * from sj1 where not exists (select 1 from sj3 where sj3.c = sj1.a);
select count(*) from sj1 where not exists (select 1 from sj3 where sj3.c = sj1.a);
-- merge joins and nested loops
set enable_hashjoin = off;
explain select * from sj1 where a in (select a from sj2);
select count(*), sum(a) from sj1 where a in (select a from sj2);
explain select * from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a);
select count(*), sum(a) from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a);
explain select * from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
select count(*) from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
explain (costs off) select * from sj3 where not exists (select 1 from sj1 where sj1.a = sj3.c);
select count(*) from sj3 where not exists (select 1 from sj1 where sj1.a = sj3.c);
explain (costs off) select * from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c > sj1.a);
select count(*) from sj1 where exists (select 1 from sj2 where sj2.a = sj1.a and sj2.c > sj1.a);
set enable_mergejoin = off;
explain select * from sj1 where a in (select a from sj2);
select count(*), sum(a) from sj1 where a in (select a from sj2);
explain select * from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
select count(*) from sj1 where not exists (select 1 from sj2 where sj2.a = sj1.a);
explain select * from sj1 where exists (select 1 from sj4 where sj1.a = sj4.a);
select count(*) from sj1 where exists (select 1 from sj4 where sj4.a = sj1.a);
reset enable_hashjoin;
reset enable_mergejoin;
-- unique-ified RHS by sorting
set enable_hashagg = off;
explain select * from sj1 where a in (select a from sj2 where a < 10);
select * from sj1 where a in (select a from sj2 where a < 10) order by a, b;
reset enable_hashagg;
-- P1-120: hashed SubPlans (IN under OR / NOT IN), three-valued results
explain select * from sj1 where a in (select a from sj2) or b = 'x1';
select count(*) from sj1 where a in (select a from sj2) or b = 'x1';
explain select * from sj1 where a not in (select a from sj2);
select count(*) from sj1 where a not in (select a from sj2);
select count(*) from sj1 where a not in (select a from sj2 where a is not null);
select count(*) from sj1 where a not in (select a from sj2 where a < 10);
explain select * from sj1 where a not in (select a from sj2 where a < 10);
select a, a in (select a from sj2 where a < 5 or a is null) from sj1 order by a limit 8;
select a, a in (select a from sj2 where a < 5) as x from sj1 where a < 8 or a is null order by a;
select a, a not in (select a from sj2 where a < 5) as x from sj1 where a < 8 or a is null order by a;
select count(*) from sj1 where (a, b) not in (select c, d from sj3);
explain select * from sj1 where (a, b) not in (select c, d from sj3);
explain select * from sj1 where a not in (select a from sj4);
select count(*) from sj1 where a not in (select a from sj4);
select count(*) from sj1 where a in (select a from sj4 where false) or b is null;
explain (verbose, costs off) select * from sj1 where a not in (select a from sj2);
explain select * from sj1 where a in (select a from sj2 where sj2.c > sj1.a) or b = 'x1';

-- P1-120: join clauses of an equivalence class: orientation, one per class
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (costs off) select * from sj1, sj3 where sj3.c = sj1.a and sj3.d = 'y1';
explain (costs off) select * from sj1, sj3 where sj3.c = sj1.a and sj1.b = 'x1';
explain (costs off) select * from sj1, sj3 where sj3.c = sj1.a and sj1.a = sj3.c;
explain (costs off) select * from sj1, sj3 where sj3.c + 1 = sj1.a + 2;
explain (costs off) select * from sj3 join sj1 on sj1.a = sj3.c;
explain (costs off) select * from sj1 join sj3 on sj3.c > sj1.a and sj1.a = sj3.c and sj1.b = sj3.d;
reset enable_hashjoin;
reset enable_mergejoin;
explain select sj1.a from sj1 join sj3 on sj1.a = sj3.c where sj1.b like 'x%' and sj3.d <> 'y1';
explain select * from sj1 join sj3 on sj1.a = sj3.c where sj1.b like 'x%';
explain select * from sj1, sj2 where sj2.a = sj1.a and sj2.c > 3;
explain (costs off) select * from sj1 join sj3 on sj1.a = sj3.c join sj2 on sj2.a = sj3.c;

-- P1-123: equivalence classes: a correlated IN's equality filters the
-- subquery's table, a 3-way join by derived clauses
explain select * from sj1 where a in (select c from sj2 where sj2.a = sj1.a);
select count(*) from sj1 where a in (select c from sj2 where sj2.a = sj1.a);
explain select * from sj1 where a in (select a from sj2 where sj2.c = sj1.a);
explain select * from sj1 join sj3 on sj1.a = sj3.c join sj2 on sj2.a = sj3.c;
select count(*) from sj1 join sj3 on sj1.a = sj3.c join sj2 on sj2.a = sj3.c;
