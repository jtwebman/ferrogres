-- P1-146: TABLESAMPLE, JOIN USING aliases, composite SQL-function
-- parameter fields, LATERAL function references inside a JOIN.
create table ts (id int, name text) with (fillfactor = 10);
insert into ts select i, repeat(i::text, 200) from generate_series(0, 9) s(i);
select t.id from ts as t tablesample system (50) repeatable (0);
select id from ts tablesample system (100.0/11) repeatable (0);
select id from ts tablesample bernoulli (50) repeatable (0);
select id from ts tablesample bernoulli (5.5) repeatable (0);
select count(*) from ts tablesample system (100);
select count(*) from ts tablesample system (100) repeatable (1+2);
select count(*) from ts tablesample bernoulli (0);
create view ts_v1 as select id from ts tablesample system (10*2) repeatable (2);
select pg_get_viewdef('ts_v1'::regclass);
select * from ts_v1;
explain (costs off) select * from ts_v1;
explain (costs off) select id from ts tablesample bernoulli (50) repeatable (2) where id > 3;
select * from (values (0), (100)) v(pct),
  lateral (select count(*) from ts tablesample bernoulli (pct)) ss;
select * from (values (0), (100)) v(pct),
  lateral (select count(*) from ts tablesample system (pct)) ss;
-- P1-171: sample size estimates (SampleScanGetSampleSize), LATERAL pulled up
explain select id from ts tablesample system (50);
explain select id from ts tablesample bernoulli (20) where id > 3;
explain select id from ts tablesample bernoulli (null::float4);
explain select * from (values (0), (100)) v(pct),
  lateral (select id from ts tablesample bernoulli (pct)) ss;
explain select pct, count(id) from
  ((values (0)) v(pct) full join (values (100)) w(pct) using (pct)),
  lateral (select * from ts tablesample bernoulli (pct)) ss
  group by pct order by pct;
create table ts_p (a int) partition by list (a);
create table ts_p1 partition of ts_p for values in (1);
create table ts_p2 partition of ts_p for values in (2);
insert into ts_p values (1), (2), (1);
explain (costs off) select * from ts_p tablesample bernoulli (100);
select * from ts_p tablesample bernoulli (100) order by a;
select id from ts tablesample foobar (1);
select id from ts tablesample system (null);
select id from ts tablesample system (50) repeatable (null);
select id from ts tablesample bernoulli (-1);
select id from ts tablesample system (200);
select id from ts tablesample system (1, 2);
select id from ts_v1 tablesample bernoulli (1);
insert into ts_v1 values (1);
with q as (select * from ts) select * from q tablesample bernoulli (5);
-- JOIN USING aliases
create table j1 (i int, j int, t text);
create table j2 (i int, k int);
insert into j1 values (1, 4, 'one'), (2, 3, 'two'), (3, 2, 'three');
insert into j2 values (1, -1), (2, 2), (5, -5);
select * from j1 join j2 using (i) as x where x.i = 1;
select x.* from j1 join j2 using (i) as x order by 1;
select row(x.*), row_to_json(x.*) from j1 join j2 using (i) as x order by 1;
select * from j1 join j2 using (i) as x where x.t = 'one';
select * from (j1 join j2 using (i) as x) as xx where x.i = 1;
select * from j1 a1 join j2 a2 using (i) as a1;
select x.i, j1.t from j1 left join j2 using (i) as x order by 1;
-- fields of composite SQL-function parameters
create function j1_t(r j1) returns text as $$ select r.t $$ language sql;
create function j1_t2(r j1) returns text as $$ select j1_t2.r.t || r.j $$ language sql;
create function j1_row(r j1) returns j1 as $$ select j1_row.r.* $$ language sql;
create function j1_bad(r j1) returns text as $$ select r.nosuch $$ language sql;
select j1_t(j1), j1_t2(j1), j1_row(j1) from j1 order by i;
-- LATERAL function references inside a JOIN
create function j2_of(x int) returns setof j2 as $$ select * from j2 where i = x $$ language sql;
select * from j1 where i in (select i from j2_of(j1.i) z where z.k = j1.i * -1 or z.k = 2) order by 1;
select * from j1 join lateral j2_of(j1.i) z on true order by 1;
select * from j1 left join (j2 cross join lateral generate_series(1, j2.i) g) on j1.i = j2.i order by 1, g;
