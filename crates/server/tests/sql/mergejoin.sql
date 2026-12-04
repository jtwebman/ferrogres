-- P1-84 slice 1: merge joins. Plans (EXPLAIN with and without costs),
-- EXPLAIN ANALYZE counters and results of joins chosen by cost among
-- nested loops, hash joins and merge joins, against a stock server.
-- Tables are never analyzed (autovacuum off): both servers estimate
-- without statistics. Results without ORDER BY are in the merge order.

create table mj1 (a int4, b text) with (autovacuum_enabled = off);
create table mj2 (a int4, c int4) with (autovacuum_enabled = off);
create table mj3 (c int4, d text) with (autovacuum_enabled = off);
create table mj4 (a int8, e int4) with (autovacuum_enabled = off);
insert into mj1 select i, 'x' || i from generate_series(1, 1000) i;
insert into mj1 values (null, 'null a'), (5, 'dup 5'), (5, 'dup 5 again');
insert into mj2 select i % 500, i from generate_series(1, 2000) i;
insert into mj2 values (null, -1), (1001, -2), (null, -3);
insert into mj3 select i, 'y' || i from generate_series(1, 300) i;
insert into mj4 select i, i % 7 from generate_series(1, 50) i;
-- two tables
explain select * from mj1 join mj2 on mj1.a = mj2.a;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a;
select count(*), sum(mj1.a), sum(mj2.c) from mj1 join mj2 on mj1.a = mj2.a;
select mj1.a, mj1.b, mj2.c from mj1 join mj2 on mj1.a = mj2.a where mj1.a < 8;
explain select * from mj1 join mj2 on mj1.a = mj2.a and mj1.b < mj2.c::text;
select count(*) from mj1 join mj2 on mj1.a = mj2.a and mj1.b < mj2.c::text;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a where mj2.c > 1990;
select * from mj1 join mj2 on mj1.a = mj2.a where mj2.c > 1990;
-- cross-type, text and expression keys
explain select * from mj1 join mj4 on mj1.a = mj4.a;
select mj1.a, mj4.e from mj1 join mj4 on mj1.a = mj4.a where mj4.e = 3;
explain (costs off) select * from mj1 join mj3 on mj1.b = 'x' || mj3.d;
select count(*) from mj1 join mj3 on substr(mj1.b, 2) = substr(mj3.d, 2);
explain (costs off) select * from mj1 join mj2 on mj1.a + 1 = mj2.a - 1;
select mj1.a, mj2.a, mj2.c from mj1 join mj2 on mj1.a + 1 = mj2.a - 1 where mj2.c < 12;
-- outer joins: NULL keys, unmatched rows on either side
explain select * from mj1 left join mj2 on mj1.a = mj2.a;
select count(*), count(mj2.a), count(mj1.a) from mj1 left join mj2 on mj1.a = mj2.a;
select mj1.a, mj1.b, mj2.c from mj1 left join mj2 on mj1.a = mj2.a where mj1.a > 997 or mj1.a is null
  order by 1, 3;
explain (costs off) select * from mj1 right join mj2 on mj1.a = mj2.a;
select count(*), count(mj2.a), count(mj1.a) from mj1 right join mj2 on mj1.a = mj2.a;
select mj1.b, mj2.a, mj2.c from mj1 right join mj2 on mj1.a = mj2.a where mj1.a is null
  order by 2, 3;
explain select * from mj1 full join mj2 on mj1.a = mj2.a;
select count(*), count(mj2.a), count(mj1.a) from mj1 full join mj2 on mj1.a = mj2.a;
select mj1.a, mj1.b, mj2.a, mj2.c from mj1 full join mj2 on mj1.a = mj2.a
  where mj1.a is null or mj2.a is null;
explain (costs off) select * from mj1 left join mj2 on mj1.a = mj2.a and mj2.c > 1500;
select count(*), count(mj2.a) from mj1 left join mj2 on mj1.a = mj2.a and mj2.c > 1500;
explain (costs off) select * from mj1 full join mj2 on mj1.a = mj2.a and mj1.b < mj2.c::text;
select count(*), count(mj1.a), count(mj2.a) from mj1 full join mj2 on mj1.a = mj2.a and mj1.b > 'x5';
explain (costs off) select * from mj1 full join mj3 on mj1.b = mj3.d || '';
select count(*), count(mj1.a), count(mj3.c) from mj1 full join mj3 on mj1.b = 'x' || mj3.d;
select * from mj4 full join mj3 on true where mj3.c < 3 and mj4.a < 3;
explain (costs off) select * from mj1 left join mj2 on mj1.a = mj2.a where coalesce(mj2.c, 0) < 5;
select mj1.a, mj2.c from mj1 left join mj2 on mj1.a = mj2.a where coalesce(mj2.c, 0) < 5 and mj1.a < 10;
-- three and four tables
explain select * from mj1 join mj2 on mj1.a = mj2.a join mj3 on mj2.c = mj3.c;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a join mj3 on mj1.a = mj3.c;
select count(*), sum(mj3.c) from mj1 join mj2 on mj1.a = mj2.a join mj3 on mj1.a = mj3.c;
explain (costs off) select * from mj1, mj2, mj3, mj4
  where mj1.a = mj2.a and mj2.c = mj3.c and mj3.c = mj4.e;
select count(*) from mj1, mj2, mj3, mj4 where mj1.a = mj2.a and mj2.c = mj3.c and mj3.c = mj4.e;
explain (costs off) select * from mj1 left join (mj2 join mj3 on mj2.c = mj3.c) on mj1.a = mj2.a;
select count(*), count(mj3.d) from mj1 left join (mj2 join mj3 on mj2.c = mj3.c) on mj1.a = mj2.a;
explain (costs off) select * from mj3 full join mj4 on mj3.c = mj4.e full join mj1 on mj1.a = mj3.c;
select count(*), count(mj1.a), count(mj3.c), count(mj4.e)
  from mj3 full join mj4 on mj3.c = mj4.e full join mj1 on mj1.a = mj3.c;
-- forcing plans
set enable_hashjoin = off;
set enable_nestloop = off;
explain select * from mj3 join mj4 on mj3.c = mj4.e;
select mj3.c, mj3.d, mj4.a from mj3 join mj4 on mj3.c = mj4.e where mj4.a < 10;
explain (costs off) select * from mj1 join mj2 on mj1.a < mj2.a;
reset enable_nestloop;
set enable_material = off;
explain select * from mj1 join mj2 on mj1.a = mj2.a;
reset enable_material;
set enable_mergejoin = off;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a;
explain select * from mj1 full join mj2 on mj1.a = mj2.a;
reset enable_mergejoin;
set enable_sort = off;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a;
reset enable_sort;
reset enable_hashjoin;
-- presorted inputs: index scans
-- (no unique indexes: unique-inner costing is a later slice)
create table mj5 (k int4, v text) with (autovacuum_enabled = off);
create index mj5_k on mj5 (k);
create table mj6 (k int4, w int4) with (autovacuum_enabled = off);
create index mj6_k on mj6 (k);
insert into mj5 select i, 'v' || i from generate_series(1, 3000) i;
insert into mj6 select i % 1500, i from generate_series(1, 4000) i;
insert into mj6 values (null, 0);
explain select * from mj5 join mj6 on mj5.k = mj6.k;
select count(*), sum(mj6.w) from mj5 join mj6 on mj5.k = mj6.k;
explain (costs off) select * from mj5 join mj6 on mj5.k = mj6.k where mj6.w < 100;
explain (costs off) select * from mj5 full join mj6 on mj5.k = mj6.k;
select count(*), count(mj5.k), count(mj6.k) from mj5 full join mj6 on mj5.k = mj6.k;
set enable_hashjoin = off;
explain select * from mj5 join mj6 on mj5.k = mj6.k;
explain (costs off) select * from mj5 join mj6 on mj5.k = mj6.k join mj1 on mj1.a = mj6.w;
select count(*) from mj5 join mj6 on mj5.k = mj6.k join mj1 on mj1.a = mj6.w;
explain (costs off) select * from mj5 left join mj6 on mj5.k = mj6.k where mj5.k < 50;
select mj5.k, mj6.w from mj5 left join mj6 on mj5.k = mj6.k where mj5.k < 6;
reset enable_hashjoin;
-- ORDER BY over a join: a merge join's order can satisfy it
explain select * from mj1 join mj2 on mj1.a = mj2.a order by mj1.a;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a order by mj2.a;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a order by mj2.c;
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a order by mj1.a desc;
explain (costs off) select * from mj1 left join mj2 on mj1.a = mj2.a order by mj1.a;
explain (costs off) select * from mj1 left join mj2 on mj1.a = mj2.a order by mj2.a;
explain (costs off) select * from mj5 join mj6 on mj5.k = mj6.k order by mj5.k;
explain (costs off) select * from mj5 join mj1 on mj5.k = mj1.a order by mj5.v;
explain (costs off) select mj1.b, mj2.c from mj1 join mj2 on mj1.a = mj2.a order by mj1.a;
select mj1.a, mj1.b, mj2.c from mj1 join mj2 on mj1.a = mj2.a where mj2.c < 30 order by mj1.a desc;
select mj5.k, mj6.w from mj5 join mj6 on mj5.k = mj6.k where mj6.w < 20 order by mj5.k;
-- vacuumed tables: real sizes
vacuum mj1;
vacuum mj2;
vacuum mj3;
vacuum mj5;
vacuum mj6;
explain select * from mj1 join mj2 on mj1.a = mj2.a;
-- (EXPLAIN recomputes a join's rows from its inputs: costs off over 2 joins)
explain (costs off) select * from mj1 join mj2 on mj1.a = mj2.a join mj3 on mj2.c = mj3.c;
explain select * from mj1 full join mj3 on mj1.a = mj3.c;
select count(*), count(mj1.a), count(mj3.c) from mj1 full join mj3 on mj1.a = mj3.c;
explain select * from mj5 join mj6 on mj5.k = mj6.k;
explain (costs off) select * from mj1 join mj5 on mj1.a = mj5.k join mj6 on mj6.w = mj5.k + 0;
-- EXPLAIN ANALYZE: inner rows read again after a restore count again
create function ef(q text) returns setof text language plpgsql as $$
declare r text;
begin
  for r in execute q loop
    return next regexp_replace(r, 'Memory: \d+kB', 'Memory: NkB');
  end loop;
end $$;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj3 join mj4 on mj3.c = mj4.e');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj4 join mj3 on mj4.e = mj3.c');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj4 full join mj3 on mj4.e = mj3.c and mj4.a < 30');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj4 a join mj4 b on a.e = b.e and a.a < b.a');
set enable_hashjoin = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj5 join mj6 on mj5.k = mj6.k where mj6.w < 50');
reset enable_hashjoin;
-- empty sides
create table mje (a int4, z int4) with (autovacuum_enabled = off);
select * from mj4 join mje on mj4.e = mje.a;
select count(*) from mj4 left join mje on mj4.e = mje.a;
select count(*) from mje right join mj4 on mj4.e = mje.a;
select count(*) from mj4 full join mje on mj4.e = mje.a;
set enable_hashjoin = off;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mj4 join mje on mj4.e = mje.a');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mje join mj4 on mj4.e = mje.a');
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mje right join mj4 on mj4.e = mje.a');
reset enable_hashjoin;
-- P1-234: a merge join reads its inner side past the end only once
-- (Material's eof_underlying): a FULL JOIN ... ON true over a join
-- restores to its mark and runs off the kept rows again, and must not
-- read the (finished) inner join a second time.
create table mjf (a int unique, b int, c int unique) with (autovacuum_enabled = off);
insert into mjf values (1, null, 2), (null, 2, null), (2, 1, 1);
create table mjx (v int) with (autovacuum_enabled = off);
insert into mjx values (1), (5);
explain (costs off) select * from mjx full join (mjf a1 left join mjx x2 on x2.v = a1.b) on true;
select ef('explain (analyze, costs off, timing off, summary off, buffers off) select * from mjx full join (mjf a1 left join mjx x2 on x2.v = a1.b) on true');
select * from mjx full join (mjf a1 left join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5;
select * from (mjf a1 left join mjx x2 on x2.v = a1.b) full join mjx on true order by 1, 2, 3, 4, 5;
select * from mjx full join (mjf a1 join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5;
select * from mjx full join (mjf a1 right join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5;
select * from mjx full join (mjf a1 full join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5;
select * from mjx full join (mjf a1 left join mjx x2 on x2.v = a1.b) on mjx.v = a1.a order by 1, 2, 3, 4, 5;
select * from mjx full join (mjf a1 left join mjx x2 on x2.v = a1.b) on mjx.v = x2.v order by 1, 2, 3, 4, 5;
select * from mjx full join (select * from mjf a1 where not exists (select 1 from mjx x2 where x2.v = a1.b)) s on true order by 1, 2, 3, 4;
select * from mjx right join (mjf a1 left join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5;
select * from mjx full join (mjx y full join (mjf a1 left join mjx x2 on x2.v = a1.b) on true) on true order by 1, 2, 3, 4, 5, 6;
select * from mjx full join ((mjf a1 join mjf a2 on a1.a = a2.a and a1.b > 0) left join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5, 6, 7, 8;
set enable_self_join_elimination = off;
select * from mjx full join ((mjf a1 join mjf a2 on a1.a = a2.a and a1.b > 0) left join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from mjx full join ((mjf a1 join mjf a2 on a1.a = a2.a) left join mjx x2 on x2.v = a1.b) on true order by 1, 2, 3, 4, 5, 6, 7, 8;
select * from mjx full join ((mjf a1 join mjf a2 on a1.a = a2.a) left join mjx x2 on x2.v = a2.b) on mjx.v = a2.c order by 1, 2, 3, 4, 5, 6, 7, 8;
reset enable_self_join_elimination;
drop function ef(text);
