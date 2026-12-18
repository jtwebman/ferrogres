-- P5-67: GROUP BY row estimates (selfuncs.c estimate_num_groups): Vars per
-- relation, the product of ndistincts clamped to the relation, boolean
-- grouping expressions counted as 2 groups each, the restriction-selectivity
-- reduction, expressions, columns without statistics, joins.
set max_parallel_workers_per_gather = 0;
set enable_sort = off;
create table ge_i (k int, b bool, s int2, c "char", t text, f float4, q1 bool, q2 bool, q3 bool, q4 bool, q5 bool);
insert into ge_i select g % 10000, g % 2 = 0, (g % 500)::int2, chr(65 + g % 7)::"char", md5((g % 100)::text), g::float4,
  g % 3 = 0, g % 4 = 0, g % 5 = 0, g % 6 = 0, g % 7 = 0
  from generate_series(1, 30000) g;
create table ge_o (k int, b bool, s int2, n int);
insert into ge_o select g, g % 3 = 0, (g % 300)::int2, g % 40 from generate_series(1, 20000) g;
analyze ge_i;
analyze ge_o (k, b, s);
-- one table
explain select k, b, count(*) from ge_i group by k, b;
explain select count(*) from ge_i group by k, b, q1, q2, q3, q4, q5, c, s;
explain select count(*) from ge_i group by s, c;
explain select count(*) from ge_i group by b, q1, q2;
explain select count(*) from ge_i group by b;
explain select count(*) from ge_i group by s, b, t;
-- boolean expressions, other expressions
explain select count(*) from ge_i group by s > 100, c;
explain select count(*) from ge_i group by s % 7, c;
explain select count(*) from ge_i group by k + s, b;
explain select count(*) from ge_i group by random() > 0.5;
explain select count(*) from ge_i group by s, random() > 0.5;
-- with WHERE
explain select count(*) from ge_i where s < 100 group by k, b;
explain select count(*) from ge_i where k < 1000 group by s, c, b;
explain select count(*) from ge_i where b group by s, c;
-- a column without statistics
explain select count(*) from ge_o group by n;
explain select count(*) from ge_o group by n, b;
explain select count(*) from ge_o group by n, s;
-- two tables
explain select count(*) from ge_i i join ge_o o on i.k = o.k group by i.s, o.s;
explain select count(*) from ge_i i join ge_o o on i.k = o.k group by i.b, o.b, i.c, o.n;
explain select count(*) from ge_i i join ge_o o on i.s = o.s where o.k < 5000 group by i.c, o.k;
