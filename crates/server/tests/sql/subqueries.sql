-- DISTINCT, set operations, sublinks, LATERAL and WITH (P1-18) over
-- tables filled by our own INSERT: NULLs, duplicates and empty inputs.
-- Must match stock in simple and extended protocol. Every multi-row
-- result has an ORDER BY: stock may hash.
create table a (i int, s text, g int);
create table b (i int, t text);
create table e (i int);
insert into a values (1, 'one', 1), (2, 'two', 1), (2, 'two', 2), (3, 'three', 2), (null, 'null', 3), (4, null, null);
insert into b values (2, 'b2'), (3, 'b3'), (3, 'b3'), (null, 'bnull'), (5, 'b5');
-- DISTINCT
select distinct i from a order by 1;
select distinct i, s from a order by 1, 2;
select distinct g from a order by g desc;
select distinct on (g) g, i, s from a order by g, i desc;
select distinct on (g) g, i from a order by g nulls first, i;
select distinct on (g, i) g, i from a order by g, i;
select distinct on (i) i, s from a order by i, s;
select distinct on (g) i from a order by i;
select distinct i from a order by s;
select distinct i from e;
select distinct * from b order by 1, 2;
select count(*) from (select distinct i from a) s;
-- set operations
select i from a union select i from b order by 1;
select i from a union all select i from b order by 1;
select i from a intersect select i from b order by 1;
select i from a intersect all select i from b order by 1;
select i from a except select i from b order by 1;
select i from a except all select i from b order by 1;
select i from b except all select i from a order by 1;
select i, s from a union select i, t from b order by 1, 2;
select i from a union select i from e order by 1;
select i from e intersect select i from a;
select i from a except select i from e order by 1;
select i from a union select 2.5 order by 1;
select s from a union select 'x' order by 1;
select i from a union select s from a;
select i, s from a union select i from b;
select i as x from a union select i from b order by x desc limit 3;
select i from a union select i from b order by i offset 2;
(select i from a order by i limit 2) union all (select i from b order by i desc limit 1) order by 1;
select i from a union (select i from b intersect select i from a) order by 1;
select i from a where i > 1 union all select i from b where i < 4 union select 9 order by 1;
select x from (select i from a union select i from b) s(x) where x > 2 order by 1;
-- scalar sublinks
select i, (select t from b where b.i = a.i limit 1) from a order by i;
select i, (select t from b where b.i = a.i) from a order by i;
select i, (select count(*) from b where b.i = a.i) from a order by i;
select i, (select max(b.i) from b where b.i < a.i) from a order by i;
select (select i from e);
select (select i, t from b);
select i from a where i = (select min(i) from b) order by 1;
select i from a where s = (select 'two') order by 1;
-- EXISTS
select i from a where exists (select 1 from b where b.i = a.i) order by 1;
select i from a where not exists (select 1 from b where b.i = a.i) order by 1;
select exists (select 1 from e), not exists (select * from e);
select i, exists (select 1 from b where b.i > a.i) from a order by i;
-- IN / NOT IN with NULLs
select i from a where i in (select i from b) order by 1;
select i from a where i not in (select i from b) order by 1;
select i from a where i not in (select i from b where i is not null) order by 1;
select i, i in (select i from b), i not in (select i from b) from a order by 1;
select i, i in (select i from e), i not in (select i from e) from a order by 1;
select i from a where (i, s) in (select i, 'two' from b) order by 1;
select i from a where (i, s) not in (select i, t from b) order by 1;
select i from a where i in (select i, t from b);
-- ANY / ALL
select i, i = any (select i from b), i > all (select i from b where i is not null), i < any (select i from b) from a order by 1;
select i, i <> all (select i from b) from a order by 1;
select i from a where i > all (select i from e) order by 1;
select i from a where i = any (select i from e);
select i from a where s = any (select t from b);
-- correlated in several places
select g, (select count(*) from a a2 where a2.g = a.g) from a group by g order by 1;
select g from a group by g having (select count(*) from b where b.i = a.g) > 0 order by 1;
select g, (select i from a a2 where a2.g = a.g order by i limit 1) from a group by g order by 1;
select g, (select s) from a group by g;
select (select max(i) from b where b.i < max(a.i)) from a;
select (select count(*) + max(a.i) from b) from a;
select g, (select sum(a.i) from b limit 1) from a group by g order by 1;
select i, (select (select t from b where b.i = a.i limit 1)) from a order by 1;
select i, (select x from (select a.i * 10 as x) s) from a order by 1;
select i from a order by (select max(b.i) from b where b.i <= a.i), i;
select a.i, b.t from a join b on b.i = (select max(i) from b where i <= a.i) order by 1, 2;
select array(select i from b order by i), array(select t from b where i > 100);
select i, array(select t from b where b.i = a.i order by t) from a order by 1;
-- LATERAL
select a.i, s.x from a, lateral (select a.i + 100 as x) s order by 1;
select a.i, s.t from a, lateral (select t from b where b.i = a.i) s order by 1, 2;
select a.i, s.t from a left join lateral (select t from b where b.i = a.i limit 1) s on true order by 1;
select a.i, s.c from a cross join lateral (select count(*) as c from b where b.i <= a.i) s order by 1;
select * from a, (select a.i) s;
-- WITH
with x as (select i from a where i > 1) select * from x order by 1;
with x(n) as (select i from b), y as (select n * 2 as m from x) select n, m from x join y on m = n * 2 order by 1;
with x as (select * from a) select (select count(*) from x), (select max(i) from x);
with x as not materialized (select i from b) select * from x where i > 2 order by 1;
with x as materialized (select i from b) select * from x x1, x x2 where x1.i = x2.i order by 1;
with recursive r(n) as (select 1 union all select n + 1 from r where n < 10) select sum(n), count(*) from r;
with recursive r(n) as (select i from b union select n + 1 from r where n < 6) select n from r order by 1;
with recursive r(i, depth) as (select i, 0 from a where i = 1 union all select a.i, depth + 1 from a, r where a.i = r.i + 1 and depth < 5) select * from r order by 1, 2;
with recursive r(n) as (select 1 union all select n + 1 from r) select n from r limit 3;
with recursive r(n) as (select 1 union all select n + 1 from r where n < 3) select * from r r1, r r2 order by 1, 2;
with recursive r(n) as (select 1 union all select n + 1.5 from r where n < 3) select * from r;
select (with w as (select a.i * 2 as d) select d from w) from a order by 1;
with recursive r(n) as (select 1 union all select n + 1 from r where n < 3) select n from r union select 10 order by 1;
with x as (select 1 as v) select v from x union all select v + 1 from x order by 1;
with recursive r(n) as (select n from r union all select 1) select 1;
with recursive r(n) as (select 1 union all select n + 1 from r, r r2) select 1;
with recursive r(n) as (select 1 union all select n::bigint + 1 from r) select 1;
with x as (select 1), x as (select 2) select 1;
with x as (select * from y), y as (select 1) select 1;
select distinct i from a union select distinct i from b order by 1;
select distinct on (g) g, (select count(*) from b where b.i = a.i) from a order by g, i;
select i from a where i in (select i from a intersect select i from b) order by 1;
select i from a where exists (select 1 from b where b.i = a.i union all select 1 from e where e.i = a.i) order by 1;
select i, (select string_agg(t, ',' order by t) from b where b.i >= a.i) from a order by 1;
select count(*) from a where i not in (select i from e);
with recursive r(n) as (select 1 union all select count(*) from r) select * from r;
select i from a union select i from b for update;
select i, (with c(x) as (select 1) select count((select a.i from c))) from a order by 1;
select i, (with c(x) as (select 1) select count((select x from c))) from a order by 1;
