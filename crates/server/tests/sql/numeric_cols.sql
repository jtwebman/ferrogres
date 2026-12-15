-- Numeric columns (P1-27): typmods, coercion on write, overflow, ordering,
-- grouping, aggregates, indexes, ALTER COLUMN TYPE, COPY, casts.
create table n (id int, a numeric, b numeric(10,2), c numeric(5), d decimal(6,3), e decimal);
select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'n'::regclass and attnum > 0 order by attnum;
insert into n values (1, 1.5, 1.005, 12.5, 1.2345, 0.1), (2, -3, 99999999.994, 99999, 123.4567, 1e10), (3, 'NaN', 0, 0, 0, 'Infinity'), (4, null, null, null, null, null), (5, 1.50, 2.675, 13.5, 1.0, 1.10), (6, 0.00, -0.004, -0.5, -0.0005, 0);
select * from n order by id;
insert into n (id, b) values (7, 100000000);
insert into n (id, c) values (7, 100000);
insert into n (id, d) values (7, 1000);
insert into n (id, c) values (7, 'NaN');
insert into n (id, b) values (7, 'Infinity');
update n set b = b * 2 where id = 1;
update n set c = c + 90000 where id = 2;
select id, b, c from n where id in (1, 2) order by id;
select id, a from n order by a, id;
select id, a from n order by a desc nulls first, id;
select a, count(*), sum(b), min(d), max(d) from n group by a order by a;
select sum(a), avg(a), sum(b), avg(c), min(e), max(e), count(a), stddev(d), variance(b) from n where a <> 'NaN';
select a + b, a * d, b / nullif(d, 0), a - c, -a, abs(b), round(d, 1), trunc(d), ceil(d), floor(d) from n where id in (1, 5, 6) order by id;
select id from n where a = 1.5 order by id;
select id from n where b between 1 and 3 order by id;
select distinct a from n order by a;
select a::int, a::float8, b::float4, c::bigint, d::text from n where id in (1, 5) order by id;
select 1.5::numeric(4,2), 123.456::numeric(5,1), '12.345'::numeric(4,1);
create table ov (x int);
insert into ov values (100);
select x::numeric(2,0) from ov;
select x::numeric(5,6) from ov;
select x::numeric(1,2) from ov;
select 1::numeric(0);
select 1::numeric(1001);
select 1::numeric(5,-1), 12345::numeric(3,-2);
select 1::numeric(5,2,3);
create table n2 (x numeric(1001));
create table n3 (x numeric(5,6));
alter table n alter column c type numeric(8,3);
select id, c from n order by id;
alter table n alter column a type numeric(3,1);
alter table n alter column a type numeric(2,1);
alter table n alter column d type int;
select id, d from n order by id;
alter table n alter column e type text;
select id, e from n order by id;
alter table n alter column e type numeric using e::numeric;
select id, e from n order by id;
select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'n'::regclass and attnum > 0 order by attnum;
create index n_a on n (a);
create index n_b on n (b desc);
set enable_seqscan = off;
select id, a from n where a > 1 order by a, id;
select id, b from n where b = 5.34 order by id;
reset enable_seqscan;
create unique index n_u on n (id, a);
insert into n (id, a) values (1, 1.50);
create table c1 (a numeric(6,2), b numeric);
copy c1 from stdin;
1.005	3.14159
-1234.5	\N
NaN	NaN
99999	1e100
\.
select * from c1 order by a;
copy c1 from stdin;
10000	1
\.
copy c1 from stdin;
abc	1
\.
copy c1 to stdout;
select a from c1 union select 1.5 order by 1;
select a, b from c1 where b is not null order by b desc;
select scale(b), min_scale(b) from c1 where b is not null order by 1;
select * from generate_series(1.0, 2.0, 0.25::numeric);
create table c2 as select a, a::numeric(4,1) as a1 from c1 where a < 1000;
select * from c2 order by a;
select attname, format_type(atttypid, atttypmod) from pg_attribute where attrelid = 'c2'::regclass and attnum > 0 order by attnum;
-- P5-11: sum/avg buckets: mixed scales and signs, digits carried across many adds, NaN/Infinity
create table s (g int, x numeric);
insert into s select i % 5, case i % 9 when 0 then (i * 1.25)::numeric when 1 then -(i * 7.3333) when 2 then 9999.9999 when 3 then (i::numeric * 1e12 + 0.000001) when 4 then -(i::numeric / 7)::numeric(30,20) when 5 then 0.000 when 6 then 99999999999999999999.99 when 7 then -1e-20 else i end from generate_series(1, 20000) i;
select g, sum(x), avg(x), count(x), sum(-x), avg(x * 3 - 1.5), sum(x * x) from s group by g order by g;
select sum(x), avg(x), var_samp(x), stddev_pop(x) from s;
insert into s values (7, 'NaN'), (8, 'Infinity'), (9, '-Infinity'), (9, 1.5), (10, 'Infinity'), (10, '-Infinity');
select g, sum(x), avg(x) from s where g >= 7 group by g order by g;
select g, sum(x) over (order by x rows between 3 preceding and current row) from s where g < 2 and x::text like '1%' order by x limit 15;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
set max_parallel_workers_per_gather = 2;
select g, sum(x), avg(x), sum(x - 0.5), avg(x * 1.0001) from s where g < 5 group by g order by g;
select sum(x), avg(x), sum(x * 2) from s where g < 5;
reset parallel_setup_cost;
reset parallel_tuple_cost;
reset min_parallel_table_scan_size;
reset max_parallel_workers_per_gather;
