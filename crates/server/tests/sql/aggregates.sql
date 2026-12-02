-- Aggregates (P1-17) over tables filled by our own INSERT: count/sum/avg/
-- min/max/stddev/variance/string_agg/bool_and with GROUP BY, HAVING,
-- DISTINCT, ORDER BY in the call, FILTER, NULLs and empty input, and the
-- parse_agg.c errors. Must match stock in simple and extended protocol.
-- Every grouped query has an ORDER BY: stock may hash its groups.
create table t (g int, i2 int2, i4 int4, i8 int8, f4 float4, f8 float8, n numeric, s text, b bool);
-- empty input
select count(*), count(g), sum(i4), avg(i4), min(i4), max(s) from t;
select sum(i8), avg(i8), sum(f4), avg(f8), sum(n), avg(n) from t;
select stddev(i4), var_pop(i8), stddev_samp(f8), variance(n), string_agg(s, ','), bool_and(b) from t;
select g, count(*) from t group by g;
select count(*) from t having count(*) > 0;
insert into t values
  (1, 1, 10, 100, 1.5, 2.5, 1.25, 'a', true),
  (1, 2, 20, 200, 2.5, 3.5, 2.50, 'b', true),
  (1, null, null, null, null, null, null, null, null),
  (2, 3, 30, 300, -1, -2, 3.125, 'c', false),
  (2, 3, 30, 9223372036854775807, 0, 0, 0, 'c', true),
  (3, -32768, -2147483648, -9223372036854775808, 'NaN', 'Infinity', 'NaN', 'z', null),
  (null, 5, 50, 500, 5, 5, 5, null, false);
-- plain aggregation
select count(*), count(g), count(i2), count(s), count(b) from t;
select sum(i2), sum(i4), sum(i8), sum(f4), sum(f8), sum(n) from t;
select avg(i2), avg(i4), avg(i8), avg(f4), avg(f8), avg(n) from t;
select min(i2), max(i2), min(i8), max(i8), min(f4), max(f8), min(n), max(n), min(s), max(s) from t;
select sum(n), avg(n), avg(i4), avg(i8) from t where g < 3;
select stddev(i2), stddev(i4), stddev(i8), stddev(f4), stddev(f8), stddev(n) from t where g < 3;
select variance(i2), var_pop(i4), var_samp(i8), var_pop(f4), var_samp(f8), var_pop(n) from t where g < 3;
select stddev_pop(i4), stddev_samp(n), stddev(f8) from t where g = 1;
select stddev_samp(i4), stddev_pop(i4), var_samp(f8), var_pop(f8) from t where g = 2 and i8 = 300;
select stddev(f8), variance(f4), stddev(n) from t;
select bool_and(b), bool_or(b), every(b) from t;
select bool_and(b), bool_or(b) from t where b;
select string_agg(s, ',') from (select s from t where s is not null order by s) x;
select string_agg(s, '-' order by s desc), string_agg(s, null order by s) from t;
select string_agg(distinct s, ',' order by s) from t;
select count(distinct g), count(distinct s), sum(distinct i4), avg(distinct i2), count(distinct b) from t;
select max(g) + min(g), count(*) * 2, sum(i4) / count(i4) from t;
select count(*) from t where g = 1;
select sum(i4) from t where false;
-- GROUP BY
select g, count(*), sum(i4), avg(i8), max(s) from t group by g order by g;
select g, count(*) from t group by g order by g desc nulls last;
select g as k, count(*) from t group by k order by k;
select g, count(*) from t group by 1 order by 1;
select g, count(*) from t group by g, g order by 1;
select g, b, count(*) from t group by g, b order by g, b;
select i4 + 1, count(*) from t group by i4 + 1 order by 1;
select (i4 + 1) * 2 from t group by i4 + 1 order by 1;
select g, stddev(i4), variance(i8), stddev_pop(f8), var_samp(n) from t where g < 3 group by g order by g;
select g, string_agg(s, '-' order by s desc) from t group by g order by 1;
select g, bool_and(b), bool_or(b) from t group by g order by g;
select g, count(distinct s), string_agg(distinct s, '|' order by s) from t group by g order by g;
select s, count(*) from t group by s order by s;
select b, min(i4) from t group by b order by b;
select count(*) from t group by g order by count(*), 1;
select g, sum(i4) from t group by g having sum(i4) > 25 order by g;
select g, sum(i4) from t group by g having g is not null order by 2;
select g from t group by g having count(*) > 1 and max(i4) < 100 order by 1;
select count(*) from t having count(*) > 3;
select 1 from t having false;
select g, count(*) from (select g from t where i4 > 0) s group by g order by g;
select count(*) from (select g from t group by g) s;
select t1.g, count(*) from t t1 join t t2 on t1.g = t2.g group by t1.g order by 1;
select g, sum(i4) from t where i4 > 10 group by g order by g limit 2;
select g, count(*) filter (where b), sum(i4) filter (where i2 > 1), string_agg(s, ',' order by s) filter (where s <> 'b') from t group by g order by g;
select count(distinct s) filter (where g is not null), avg(n) filter (where n <> 'NaN') from t;
-- varchar and char
create table v (c varchar(5), d char(3), k int);
insert into v values ('bb', 'x', 1), ('a', 'yy', 1), ('ccc', 'z', 2), (null, null, 2);
select max(c), min(c), max(d), min(d), string_agg(c, ',' order by c) from v;
select k, max(c), count(d) from v group by k order by k;
select c, count(*) from v group by c order by c;
select d, count(*) from v group by d order by d;
-- INSERT ... SELECT with an aggregate
insert into v (k) select count(*) from t;
select k, count(*) from v group by k order by k;
-- overflow
select sum(i4 * 1000000) from t;
select sum(x) from (values (1e308::float8), (1e308)) v(x);
select var_pop(x) from (values (1e308::float8), (-1e308)) v(x);
select avg(x) from (values ('Infinity'::float8), ('-Infinity')) v(x);
-- errors
select g, s from t group by g;
select i4 from t group by i4 + 1;
select g, count(*) from t group by g order by i4;
select g from t group by g having i4 > 0;
select count(*) from t where count(*) > 0;
select avg(s) from t;
select sum(b) from t;
select max(count(*)) from t;
select g from t group by count(*);
select count(*) as c from t group by c;
update t set i4 = count(*);
insert into t (g) values (count(*));
insert into t (g) values (1) returning count(*);
delete from t where sum(i4) > 0;
select count(*) from t limit sum(i4);
select 1 from t join v on count(*) > 0;
create table d (a int default count(*));
select string_agg(distinct s, ',' order by g) from t;
select count(i4, g) from t;
drop table t;
drop table v;

-- grouped expressions are matched before constant folding, and grouped
-- subqueries where they appear again (P1-99)
select not a from (values(true), (false)) t(a) group by not a having not not a;
select not a, not not a from (values(true), (false)) t(a) group by not a order by 1;
select (select a) as s, (select a) + 1 from (values (1), (2), (2)) t(a)
  group by (select a) order by 1;
select (select a) + 1, count(*), (select (select a)) from (values (1), (2), (2)) t(a)
  group by (select a) having (select a) > 1;
