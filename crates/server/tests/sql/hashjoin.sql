-- P1-26 slice 1: hash joins. Plans (EXPLAIN with and without costs) and
-- results of joins chosen by cost among nested loops and hash joins,
-- against a stock server (merge joins too, since P1-84).
-- Tables are never analyzed (autovacuum off): both servers estimate
-- without statistics. Results without ORDER BY are sorted by the test
-- unless the row order is stock's too.

create table hj1 (a int4, b text) with (autovacuum_enabled = off);
create table hj2 (a int4, c int4) with (autovacuum_enabled = off);
create table hj3 (c int4, d text) with (autovacuum_enabled = off);
create table hj4 (a int8, e int4) with (autovacuum_enabled = off);
insert into hj1 select i, 'x' || i from generate_series(1, 1000) i;
insert into hj1 values (null, 'null a');
insert into hj2 select i % 500, i from generate_series(1, 2000) i;
insert into hj2 values (null, -1), (1001, -2);
insert into hj3 select i, 'y' || i from generate_series(1, 300) i;
insert into hj4 select i, i % 7 from generate_series(1, 50) i;
-- two tables
explain select * from hj1 join hj2 on hj1.a = hj2.a;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a;
select count(*), sum(hj1.a), sum(hj2.c) from hj1 join hj2 on hj1.a = hj2.a;
explain (costs off) select * from hj1, hj2 where hj1.a = hj2.a;
explain (costs off) select * from hj2, hj1 where hj2.a = hj1.a;
explain (costs off) select hj1.b, hj2.c from hj1 join hj2 on hj1.a = hj2.a
  where hj1.a < 10 order by 2;
select hj1.b, hj2.c from hj1 join hj2 on hj1.a = hj2.a where hj1.a < 10 order by 2;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a
  and hj1.b < hj2.c::text;
select count(*) from hj1 join hj2 on hj1.a = hj2.a and hj1.b < hj2.c::text;
explain (costs off) select * from hj1 join hj2 on hj1.a + 1 = hj2.a;
select count(*), min(hj2.c) from hj1 join hj2 on hj1.a + 1 = hj2.a;
explain select * from hj1 join hj2 on hj1.a = hj2.a and hj1.b = hj2.c::text;
select count(*) from hj1 join hj2 on hj1.a = hj2.a and hj1.b = hj2.c::text;
-- cross-type and text keys
explain (costs off) select * from hj1 join hj4 on hj1.a = hj4.a;
select hj1.a, hj4.e from hj1 join hj4 on hj1.a = hj4.a where hj4.e = 3 order by 1;
explain (costs off) select * from hj1 join hj3 on hj1.b = 'x' || hj3.d;
select count(*) from hj1 join hj3 on substr(hj1.b, 2) = substr(hj3.d, 2);
-- outer joins
explain (costs off) select * from hj1 left join hj2 on hj1.a = hj2.a;
select count(*), count(hj2.a), count(hj1.a) from hj1 left join hj2 on hj1.a = hj2.a;
explain (costs off) select * from hj1 right join hj2 on hj1.a = hj2.a;
select count(*), count(hj2.a), count(hj1.a) from hj1 right join hj2 on hj1.a = hj2.a;
explain (costs off) select * from hj1 full join hj2 on hj1.a = hj2.a;
select count(*), count(hj2.a), count(hj1.a) from hj1 full join hj2 on hj1.a = hj2.a;
select hj1.a, hj2.a, hj2.c from hj1 full join hj2 on hj1.a = hj2.a
  where hj1.a is null or hj2.a is null order by 1, 2, 3;
explain (costs off) select * from hj1 left join hj2 on hj1.a = hj2.a and hj2.c > 1500;
select count(*), count(hj2.a) from hj1 left join hj2 on hj1.a = hj2.a and hj2.c > 1500;
explain (costs off) select * from hj1 left join hj2 on hj1.a = hj2.a and hj1.b > 'x5';
select count(*), count(hj2.a) from hj1 left join hj2 on hj1.a = hj2.a and hj1.b > 'x5';
explain (costs off) select * from hj1 left join hj2 on hj1.a = hj2.a where hj2.c is null;
select hj1.* from hj1 left join hj2 on hj1.a = hj2.a where hj2.c is null order by 1;
explain (costs off) select * from hj1 full join hj2 on hj1.a = hj2.a and hj1.b < 'x3';
select count(*), count(hj1.a), count(hj2.a)
  from hj1 full join hj2 on hj1.a = hj2.a and hj1.b < 'x3';
-- three tables
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a join hj3 on hj2.c = hj3.c;
select count(*), sum(hj3.c) from hj1 join hj2 on hj1.a = hj2.a join hj3 on hj2.c = hj3.c;
explain (costs off) select * from hj3, hj2, hj1 where hj1.a = hj2.a and hj2.c = hj3.c;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a
  left join hj3 on hj2.c = hj3.c;
select count(*), count(hj3.c) from hj1 join hj2 on hj1.a = hj2.a
  left join hj3 on hj2.c = hj3.c;
explain (costs off) select * from hj3 left join (hj1 join hj2 on hj1.a = hj2.a)
  on hj2.c = hj3.c;
select count(*), count(hj1.a) from hj3 left join (hj1 join hj2 on hj1.a = hj2.a)
  on hj2.c = hj3.c;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a join hj4 on hj4.a = hj1.a;
select count(*) from hj1 join hj2 on hj1.a = hj2.a join hj4 on hj4.a = hj1.a;
-- self join, four tables, a correlated subquery in a join clause
explain (costs off) select * from hj1 x join hj1 y on x.a = y.a + 1;
select count(*) from hj1 x join hj1 y on x.a = y.a + 1;
explain (costs off) select * from hj1, hj2, hj3, hj4
  where hj1.a = hj2.a and hj2.c = hj3.c and hj3.c = hj4.e;
select count(*) from hj1, hj2, hj3, hj4
  where hj1.a = hj2.a and hj2.c = hj3.c and hj3.c = hj4.e;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a
  and hj2.c > (select min(c) from hj3 where hj3.c > hj1.a);
select count(*) from hj1 join hj2 on hj1.a = hj2.a
  and hj2.c > (select min(c) from hj3 where hj3.c > hj1.a);
-- UPDATE ... FROM, DELETE ... USING
explain (costs off) update hj4 set e = e + 1 from hj3 where hj3.c = hj4.a;
update hj4 set e = e + 1 from hj3 where hj3.c = hj4.a;
select sum(e) from hj4;
explain (costs off) delete from hj2 using hj4 where hj2.c = hj4.a;
delete from hj2 using hj4 where hj2.c = hj4.a;
select count(*) from hj2;
-- small inputs: nested loops
explain (costs off) select * from hj1 join (values (1), (2)) v(x) on hj1.a = v.x;
select * from hj1 join (values (1), (2)) v(x) on hj1.a = v.x order by 1;
explain (costs off) select * from hj3, hj4 where hj3.c < hj4.e;
select count(*) from hj3, hj4 where hj3.c < hj4.e;
explain (costs off) select * from hj3 cross join hj4;
-- joins with subqueries
explain (costs off) select * from hj1 join (select a, c from hj2 order by c limit 300) s
  on s.a = hj1.a;
select count(*), sum(c) from hj1 join (select a, c from hj2 order by c limit 300) s
  on s.a = hj1.a;
-- hash join off; nested loops off
set enable_hashjoin = off;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a;
select count(*) from hj1 join hj2 on hj1.a = hj2.a;
reset enable_hashjoin;
set enable_nestloop = off;
explain (costs off) select * from hj1 join (values (1), (2)) v(x) on hj1.a = v.x;
explain (costs off) select * from hj3, hj4 where hj3.c < hj4.e;
reset enable_nestloop;
-- row order of a hash join without ORDER BY: the outer side's, matches newest first
explain (costs off) select hj2.c, hj4.a from hj2 join hj4 on hj2.c = hj4.e;
select hj2.c, hj4.a from hj2 join hj4 on hj2.c = hj4.e;
-- (a Sort's input lists the columns in reltarget order: not yet)
set enable_mergejoin = off;
explain (verbose, costs off) select hj1.a, hj1.b, hj2.c from hj1 left join hj2 on hj1.a = hj2.a
  where hj2.c is distinct from 7;
reset enable_mergejoin;
select * from hj1 full join hj2 on hj1.a < hj2.a;
explain (costs off) select * from hj1 join hj3 on hj1.a = hj3.c
  join hj4 on hj4.e = hj1.a + 0;
-- other formats
explain (format json, costs off) select * from hj1 join hj2 on hj1.a = hj2.a;
explain (format yaml) select * from hj1 left join hj2 on hj1.a = hj2.a;
-- empty inner side
create table hj_empty (a int4) with (autovacuum_enabled = off);
select * from hj1 join hj_empty on hj1.a = hj_empty.a;
select count(*) from hj1 left join hj_empty on hj1.a = hj_empty.a;
-- after VACUUM (sizes known)
vacuum hj1, hj2, hj3, hj4;
explain select * from hj1 join hj2 on hj1.a = hj2.a;
explain (costs off) select * from hj1 join hj2 on hj1.a = hj2.a join hj3 on hj2.c = hj3.c;
explain (costs off) select * from hj3 join hj4 on hj3.c = hj4.e;
