-- P1-181: subqueries that must not be flattened (prepjointree.c
-- is_simple_subquery) and set-returning / volatile columns run after the
-- Sort and Unique (planner.c make_sort_input_target): each query gives a
-- different result if its guard is missing.
create table g1 (id int primary key, k int);
create table g2 (id int, k int);
insert into g1 values (1, 1), (2, 1), (3, 2);
insert into g2 values (1, 10), (1, 11), (2, 20), (4, 40);
create sequence gsq;

-- join.sql: DISTINCT ON with an SRF that is not a DISTINCT ON column
create temp table b (id int primary key, c_id int);
create temp table d (a int, b int);
insert into b values (0, 0), (1, null);
insert into d values (1, 3), (2, 2), (3, 1);
select d.* from d left join
  (select distinct on (id) id, generate_series(1, 2) as g from b order by id) s
  on d.a = s.id
  order by 1, 2;
explain (costs off)
select distinct on (id) id, generate_series(1, 2) as g from b order by id;
select distinct on (id) id, generate_series(1, 2) as g from b order by id;
select * from (select distinct on (id) id, generate_series(1, 2) as g from b order by id) s;

-- postponed SRFs: under LIMIT, reading columns, nested, with GROUP BY,
-- windows, WITH TIES, OFFSET; an SRF sort key keeps them all below
explain (costs off) select id, generate_series(1, 3) from g1 order by id limit 2;
select id, generate_series(1, 3) from g1 order by id limit 2;
select id, generate_series(1, id) from g1 order by id desc;
explain (verbose, costs off) select id, generate_series(1, 2) + id from g1 order by id;
select id, generate_series(1, 2) + id from g1 order by id;
select id, generate_series(1, generate_series(1, 2)) from g1 order by id;
select distinct on (id) id, generate_series(1, coalesce(k, 0)) from g2 order by id, k desc;
select k, count(*), generate_series(1, 2) from g2 group by k order by k;
select id, row_number() over (order by id desc), generate_series(1, 2) from g1 order by id;
select id, generate_series(1, 2) from g1 order by id fetch first 1 rows with ties;
select id, generate_series(1, 2) g from g1 order by g, id;
select id, generate_series(1, 2), generate_series(1, 3) from g1 order by id offset 2;
select distinct id, generate_series(1, 2) from g2 order by 1, 2;
select id, generate_series(1, 2) from g1 order by id for update;
-- volatile columns run in sorted order
select nextval('gsq'), id from g1 order by id desc;
explain (verbose, costs off) select nextval('gsq'), id from g1 order by id desc;

-- is_simple_subquery: aggregates
select g1.id, s.c from g1 left join (select count(*) c from g2 where g2.id = 99) s on true order by 1;
select g1.id, s.c from g1, lateral (select count(*) c from g2 where g2.id = g1.id) s order by 1;
-- window functions
select g1.id, s.rn from g1 join (select id, row_number() over (order by k) rn from g2) s
  on s.id = g1.id order by 1, 2;
-- target list SRFs
select g1.id, s.x from g1 left join (select id, generate_series(1, 2) x from g2) s
  on s.id = g1.id order by 1, 2;
-- GROUP BY, grouping sets, HAVING
select g1.id, s.c from g1 join (select id, count(*) c from g2 group by id) s on s.id = g1.id order by 1;
select g1.id, s.id, s.c from g1 left join
  (select id, count(*) c from g2 group by grouping sets ((id), ())) s on s.id = g1.id order by 1, 2;
select g1.id, s.one from g1 left join (select 1 as one from g2 having count(*) > 100) s on true order by 1;
-- ORDER BY with LIMIT, OFFSET
select g1.id, s.k from g1 join (select id, k from g2 order by k desc limit 2) s on s.id = g1.id order by 1, 2;
select g1.id, s.k from g1 join (select id, k from g2 order by id, k offset 1) s on s.id = g1.id order by 1, 2;
select g1.id, s.id from g1 join (select id from g2 order by id, k limit 1) s on true order by 1;
-- DISTINCT
select g1.id, s.id from g1 join (select distinct id from g2) s on s.id = g1.id order by 1;
select g1.id, s.k from g1 join (select distinct on (id) id, k from g2 order by id, k desc) s
  on s.id = g1.id order by 1;
-- FOR UPDATE, WITH, set operations
select g1.id, s.id from g1 join (select id from g2 for update) s on s.id = g1.id order by 1;
select g1.id, s.c from g1 join (with w as (select id, count(*) c from g2 group by id) select * from w) s
  on s.id = g1.id order by 1;
select g1.id, s.id from g1 join (select id from g2 union select id from g2) s on s.id = g1.id order by 1;
-- LATERAL: an output of an outer level under an outer join (a
-- PlaceHolderVar), and one reading a relation above the lowest outer join
select a.id, ss.bid, ss.x from g1 a left join lateral (select b.id bid, a.k as x from g2 b) ss
  on ss.bid = a.id order by 1, 2;
select a.id, ss2.* from g1 a, lateral
  (select b.id bid, ss.x from g2 b left join lateral (select a.k as x) ss on b.k > 15) ss2
  order by 1, 2, 3;
-- volatile outputs, also inside a sublink and under an outer join
select g1.id, s.r = s.r from g1 left join (select id, random() r from g2) s on s.id = g1.id order by 1, 2;
select g1.id, s.r = s.r from g1 join (select id, (select random() where g2.k > 0) r from g2) s
  on s.id = g1.id order by 1, 2;
select s.n = s.n from (select nextval('gsq') n from g2) s;
-- the same guards for IN sublinks flattened to semi joins
select * from g1 where id in (select id from g2 order by id desc limit 1) order by 1;
select * from g1 where id in (select id from g2 order by id offset 2) order by 1;
select * from g1 where k in (select count(*) from g2 group by id) order by 1;
select * from g1 where id in (select generate_series(1, 2)) order by 1;
select * from g1 where id in (select distinct on (k) id from g2 order by k desc) order by 1;
select * from g1 where id in (select row_number() over () from g2 where k > 15) order by 1;
select * from g1 where id in (select id from g2 where g2.k > g1.k * 10 limit 1) order by 1;
select * from g1 where id = any (select id from g2 order by k desc limit 1) order by 1;
select * from g1 where id not in (select id from g2 limit 1) order by 1;
select * from g1 where k in (select min(k) from g2) order by 1;
select * from g1 where (id, k) in (select id, count(*) from g2 group by id) order by 1;
-- EXISTS: LIMIT 0, OFFSET, aggregates, HAVING, SRFs, windows, UNION ALL
select * from g1 where exists (select 1 from g2 where g2.id = g1.id limit 0) order by 1;
select * from g1 where exists (select 1 from g2 where g2.id = g1.id offset 1) order by 1;
select * from g1 where exists (select 1 from g2 where g2.id = g1.id limit (select 0)) order by 1;
select * from g1 where exists (select count(*) from g2 where g2.id = g1.id) order by 1;
select * from g1 where exists (select 1 from g2 where g2.id = g1.id having false) order by 1;
select * from g1 where not exists
  (select 1 from g2 where g2.id = g1.id group by k having count(*) > 1) order by 1;
select * from g1 where exists (select generate_series(1, 0) from g2 where g2.id = g1.id) order by 1;
select * from g1 where not exists (select generate_series(1, 0) from g2 where g2.id = g1.id) order by 1;
select * from g1 where exists (select row_number() over () from g2 where g2.id = g1.id) order by 1;
select * from g1 where exists
  (select 1 from g2 where g2.id = g1.id union all select 1 where false) order by 1;
-- outputs that need PlaceHolderVars above the outer join
select g1.id, s.* from g1 left join (select g2.k, (select g1.k) as gk from g2 where g2.id = 1) s
  on true order by 1, 2;
select g1.id, s.* from g1 full join (select id, 'x'::text as t from g2) s on s.id = g1.id order by 1, 2;
select g1.id, s.* from g1 left join (select id, coalesce(k, 0) + 1 as c, 5 as five from g2) s
  on s.id = g1.id order by 1, 2;
select g1.id, s.* from g1 left join (select id, k is null as n from g2) s on s.id = g1.id order by 1, 2;
-- a childless Result under Materialize: EXPLAIN VERBOSE once recursed forever
explain (verbose, costs off) select 1 = all (select (select 1));
select 1 = all (select (select 1));
