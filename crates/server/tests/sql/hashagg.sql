-- P1-37 slice 1: hashed aggregation. Plans (EXPLAIN with and without
-- costs) and results of grouping chosen by cost between sorted and
-- hashed, against a stock server. Results WITHOUT ORDER BY on purpose:
-- hashed grouping returns its groups in stock's hash table order.
-- Tables are never analyzed (autovacuum off): both servers estimate
-- without statistics.

create table ha (a int4, b text, c int8, d int4) with (autovacuum_enabled = off);
insert into ha select i % 10, 'v' || (i % 7), i % 5, i from generate_series(1, 100) i;
insert into ha values (null, null, null, 0), (null, 'v1', 3, -1);
create table hb (k int4, t text) with (autovacuum_enabled = off);
insert into hb select i, 'k' || (i % 333) from generate_series(1, 3000) i;
-- one key of each type
explain select a, count(*) from ha group by a;
explain (costs off) select a, count(*) from ha group by a;
select a, count(*) from ha group by a;
select b, count(*), sum(d) from ha group by b;
select c, count(*), min(b), max(d) from ha group by c;
select a, b, count(*) from ha group by a, b;
select b, a, sum(c) from ha group by b, a;
select a + 1 as x, avg(d) from ha group by a + 1;
select k % 100, count(*) from hb group by 1;
select t, count(*) from hb group by t;
select k / 2, count(*) from hb where k < 1000 group by 1;
-- GROUP BY without aggregates, HAVING
explain (costs off) select a from ha group by a;
select a from ha group by a;
select a, count(*) from ha group by a having count(*) > 9;
explain select b, sum(d) from ha group by b having sum(d) > 700;
select b, sum(d) from ha group by b having sum(d) > 700;
-- ORDER BY: sorted grouping or a sort above hashed grouping by cost
explain (costs off) select a, count(*) from ha group by a order by a;
select a, count(*) from ha group by a order by a;
explain (costs off) select a, count(*) from ha group by a order by 2, 1;
select a, count(*) from ha group by a order by 2, 1;
explain (costs off) select t, count(*) from hb group by t order by t limit 3;
select t, count(*) from hb group by t order by t limit 3;
-- ordered aggregates can't be hashed
select a, count(distinct b) from ha group by a;
select a, string_agg(b, ',' order by b) from ha group by a;
-- enable_hashagg
set enable_hashagg = off;
explain (costs off) select a, count(*) from ha group by a;
select a, count(*) from ha group by a;
reset enable_hashagg;
set enable_sort = off;
explain select a, count(*) from ha group by a order by a;
reset enable_sort;
-- other formats
explain (format json) select a, count(*) from ha group by a;
explain (format yaml, costs off) select a, count(*) from ha group by a;
-- a join below (no eager aggregation here yet)
set enable_eager_aggregate = off;
explain (costs off) select ha.a, count(*) from ha join hb on ha.d = hb.k group by ha.a;
select ha.a, count(*) from ha join hb on ha.d = hb.k group by ha.a;
-- more groups than the estimate: the table grows
create table hc (x int4) with (autovacuum_enabled = off);
insert into hc select i from generate_series(1, 5000) i;
select x % 1000 as m, count(*) from hc group by 1 limit 20;
select x, count(*) from hc where x % 50 = 0 group by x;
-- hashed DISTINCT
explain select distinct a from ha;
select distinct a from ha;
select distinct b, c from ha;
select distinct a % 3, b from ha where d < 50;
explain select distinct a, b from ha order by a;
set enable_hashagg = off;
explain select distinct a, b from ha order by a;
reset enable_hashagg;
select distinct a, b from ha order by a, b;
explain (costs off) select distinct on (a) a, b from ha;
select distinct t from hb;
select distinct t from hb limit 5;
explain (costs off) select distinct a, count(*) from ha group by a;
select distinct a, count(*) from ha group by a;
select count(*) from (select distinct k % 77 from hb) s;
set enable_hashagg = off;
explain (costs off) select distinct a from ha;
reset enable_hashagg;
-- hashed UNION
explain select a from ha union select d from ha;
select a from ha union select d from ha where d < 20;
select b from ha union select t from hb where k < 30;
select a, b from ha union select k, t from hb where k < 15;
explain (costs off) select a from ha union select k from hb union select 7;
select a from ha union select k from hb where k < 12 union select 7;
select * from (select c from ha union select a from ha) s;
set enable_hashagg = off;
select a from ha union select d from ha where d < 15;
reset enable_hashagg;
-- hashed INTERSECT / EXCEPT
explain select a from ha intersect select d from ha;
select a from ha intersect select d from ha;
explain select a from ha except select d from ha;
select a from ha except select d from ha where d > 3;
select d % 13 from ha intersect all select d % 7 from ha;
select d % 13 from ha except all select d % 7 from ha;
explain (costs off) select k from hb intersect select d from ha;
select k from hb intersect select d from ha;
select b from ha except select t from hb;
select a, b from ha intersect select k, 'v' || k from hb;
select a from ha intersect select a from ha where false;
select a from ha where false except select a from ha;
set enable_hashagg = off;
explain (costs off) select a from ha intersect select d from ha;
reset enable_hashagg;
-- P1-185: a hash table grown from a tiny estimate lost a key (101 groups)
select setseed(130.0/400);
select min(r), max(r), count(r) from (select distinct random(-0.5, 0.49) r from generate_series(1, 2500));
