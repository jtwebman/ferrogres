-- Window functions (P1-36) over tables filled by our own INSERT: OVER,
-- PARTITION BY / ORDER BY, the WINDOW clause, frames (ROWS / RANGE /
-- GROUPS, offsets, EXCLUDE), the built-in window functions, aggregates as
-- window functions, IGNORE NULLS, and the errors. Must match stock in
-- simple and extended protocol. Results are ordered on columns that make
-- each row unique. Windows sorting on tied keys are at the end (the sort
-- tie order matches stock since P1-48).
create table empsalary (depname text, empno int, salary int, bonus numeric);
insert into empsalary values
  ('develop', 10, 5200, 1.5), ('sales', 1, 5000, null), ('personnel', 5, 3500, 2),
  ('sales', 4, 4800, 0.25), ('personnel', 2, 3900, null), ('develop', 7, 4200, 3),
  ('develop', 9, 4500, null), ('sales', 3, 4800, 1), ('develop', 8, 6000, 0),
  ('develop', 11, 5200, 2.75);
create table t (i int, f float8, s text, g int);
insert into t values (1, 1.5, 'a', 1), (2, null, 'b', 1), (3, 3.25, null, 1),
  (4, 4.0, 'd', 2), (5, -1, 'e', 2), (6, null, 'f', 3), (7, 7, 'g', 3),
  (8, 8.5, 'h', 3), (9, null, null, null), (10, 10, 'j', null);
create table e (i int);
-- basics
select depname, empno, salary, sum(salary) over (partition by depname) from empsalary order by depname, empno;
select depname, empno, salary, rank() over (partition by depname order by salary) from empsalary order by depname, salary, empno;
select depname, empno, salary, rank() over (partition by depname order by salary desc), dense_rank() over (partition by depname order by salary desc) from empsalary order by depname, salary desc, empno;
select empno, row_number() over (order by empno) from empsalary order by empno;
select empno, row_number() over (order by empno desc) from empsalary order by empno;
select empno, count(*) over () from empsalary order by empno;
select empno, count(*) over w, sum(salary) over w from empsalary window w as (order by empno) order by empno;
select empno, salary, percent_rank() over (order by salary), cume_dist() over (order by salary) from empsalary order by salary, empno;
select depname, empno, percent_rank() over (partition by depname order by salary), cume_dist() over (partition by depname order by salary) from empsalary order by depname, empno;
select empno, ntile(3) over (order by empno) from empsalary order by empno;
select empno, ntile(4) over (order by empno), ntile(20) over (order by empno), ntile(1) over (order by empno) from empsalary order by empno;
select empno, ntile(null) over (order by empno) from empsalary order by empno;
select empno, ntile(0) over (order by empno) from empsalary;
select empno, ntile(-1) over (order by empno) from empsalary;
select i, ntile(case when i > 3 then 2 end) over (order by i) from t order by i;
select empno, lag(empno) over (order by empno), lead(empno) over (order by empno) from empsalary order by empno;
select empno, lag(empno, 2) over (order by empno), lead(empno, 3) over (order by empno) from empsalary order by empno;
select empno, lag(empno, 2, -1) over (order by empno), lead(empno, 3, -9) over (order by empno) from empsalary order by empno;
select empno, lag(empno, -1) over (order by empno), lead(empno, -2, 0) over (order by empno) from empsalary order by empno;
select empno, lag(empno, 0) over (order by empno), lead(empno, null) over (order by empno), lag(empno, null, 5) over (order by empno) from empsalary order by empno;
select empno, lag(salary::numeric, 1, 0.5) over (order by empno) from empsalary order by empno;
select empno, lead(empno, empno % 3) over (order by empno) from empsalary order by empno;
select depname, empno, lag(empno) over (partition by depname order by empno), lead(empno) over (partition by depname order by empno) from empsalary order by depname, empno;
select empno, first_value(empno) over (order by empno), last_value(empno) over (order by empno), nth_value(empno, 2) over (order by empno) from empsalary order by empno;
select empno, nth_value(empno, 3) over (order by empno rows between unbounded preceding and unbounded following) from empsalary order by empno;
select empno, nth_value(empno, 0) over (order by empno) from empsalary;
select empno, nth_value(empno, null) over (order by empno) from empsalary order by empno;
select empno, nth_value(empno, 11) over (order by empno range between unbounded preceding and unbounded following) from empsalary order by empno;
select depname, empno, first_value(empno) over w, last_value(empno) over w from empsalary window w as (partition by depname order by empno rows between unbounded preceding and unbounded following) order by depname, empno;
select depname, salary, first_value(salary) over (partition by depname order by salary), last_value(salary) over (partition by depname order by salary) from empsalary order by depname, salary;
-- no FROM, empty input, NULL keys
select row_number() over (), rank() over (), sum(1) over ();
select i, row_number() over () from e;
select count(*) over () from e;
select g, i, rank() over (order by g), dense_rank() over (order by g) from t order by g, i;
select g, i, rank() over (order by g nulls first) from t order by g nulls first, i;
select g, i, sum(i) over (partition by g) from t order by g, i;
select g, i, sum(i) over (partition by g order by i desc) from t order by g, i;
-- WINDOW clause and inheritance
select empno, sum(salary) over w from empsalary window w as (partition by depname order by empno) order by empno;
select empno, sum(salary) over (w order by empno) from empsalary window w as (partition by depname) order by empno;
select empno, sum(salary) over (w rows between 1 preceding and 1 following) from empsalary window w as (order by empno) order by empno;
select empno, sum(salary) over w2 from empsalary window w1 as (partition by depname), w2 as (w1 order by empno) order by empno;
select empno, sum(salary) over (w2) from empsalary window w1 as (partition by depname), w2 as (w1 order by empno) order by empno;
select empno from empsalary window w as (order by empno), w as (order by salary);
select empno, sum(salary) over (nosuch order by empno) from empsalary;
select empno, sum(salary) over nosuch from empsalary;
select empno, sum(salary) over (w partition by depname) from empsalary window w as (order by empno);
select empno, sum(salary) over (w order by salary) from empsalary window w as (order by empno);
select empno, sum(salary) over (w) from empsalary window w as (order by empno rows unbounded preceding);
select empno, sum(salary) over (w order by empno) from empsalary window w as (rows unbounded preceding);
select empno, sum(salary) over w2 from empsalary window w as (rows unbounded preceding), w2 as (w);
select empno from empsalary window w as (order by nosuch);
select empno, count(*) over w from empsalary window w as (), w2 as (order by empno) order by empno;
-- frames: ROWS
select i, sum(i) over (order by i rows between 1 preceding and 1 following) from t order by i;
select i, sum(i) over (order by i rows 2 preceding) from t order by i;
select i, sum(i) over (order by i rows between current row and 2 following) from t order by i;
select i, sum(i) over (order by i rows between 2 following and 4 following) from t order by i;
select i, sum(i) over (order by i rows between 3 preceding and 1 preceding) from t order by i;
select i, sum(i) over (order by i rows between unbounded preceding and unbounded following) from t order by i;
select i, sum(i) over (order by i rows between current row and unbounded following) from t order by i;
select i, sum(i) over (order by i rows between 0 preceding and 0 following) from t order by i;
select i, count(*) over (order by i rows between 1 preceding and 1 following exclude current row) from t order by i;
select i, sum(i) over (order by i rows between 2 preceding and 1 preceding), sum(i) over (order by i rows between 5 following and 1000 following) from t order by i;
select i, sum(i) over (order by i rows between 9223372036854775807 preceding and 9223372036854775807 following) from t order by i;
select i, first_value(i) over (order by i rows between 1 following and 3 following), last_value(i) over (order by i rows between 3 preceding and 1 preceding) from t order by i;
-- frames: RANGE
select g, i, sum(i) over (order by g range between current row and current row) from t order by g, i;
select g, i, sum(i) over (order by g range between unbounded preceding and current row) from t order by g, i;
select g, i, sum(i) over (order by g range between current row and unbounded following) from t order by g, i;
select i, sum(i) over (order by i range between 2 preceding and 1 following) from t order by i;
select i, sum(i) over (order by i desc range between 2 preceding and 1 following) from t order by i;
select i, sum(i) over (order by i range between 1 following and 3 following) from t order by i;
select i, sum(i) over (order by i range between 3 preceding and 2 preceding) from t order by i;
select g, i, sum(i) over (order by g range between 1 preceding and 1 following) from t order by g, i;
select g, i, sum(i) over (order by g nulls first range between 1 preceding and 1 following) from t order by g, i;
select g, i, sum(i) over (order by g desc range between 1 preceding and current row) from t order by g, i;
select g, i, sum(i) over (order by g desc nulls last range between current row and 1 following) from t order by g, i;
select f, i, sum(i) over (order by f range between 1.5 preceding and 1 following) from t order by f, i;
select f, i, sum(i) over (order by f desc range between 'infinity' preceding and 1 following) from t order by f, i;
select i, sum(i) over (order by i::int2 range between 1 preceding and 1::int2 following) from t order by i;
select i, sum(i) over (order by i::int8 range between 2 preceding and 2 following) from t order by i;
select bonus, empno, sum(salary) over (order by bonus range between 1 preceding and 0.5 following) from empsalary order by bonus, empno;
select empno, sum(salary) over (order by empno range between -1 preceding and 1 following) from empsalary;
select empno, sum(salary) over (order by empno range between 1 preceding and -1 following) from empsalary;
select empno, row_number() over (order by empno range between -1 preceding and current row) from empsalary;
-- frames: GROUPS
select g, i, sum(i) over (order by g groups between 1 preceding and 1 following) from t order by g, i;
select g, i, sum(i) over (order by g groups between current row and 1 following) from t order by g, i;
select g, i, sum(i) over (order by g groups between 2 following and 5 following) from t order by g, i;
select g, i, sum(i) over (order by g groups between 2 preceding and 1 preceding) from t order by g, i;
select g, i, sum(i) over (order by g groups between unbounded preceding and current row) from t order by g, i;
select g, i, count(*) over (order by g groups between 0 preceding and 0 following exclude ties) from t order by g, i;
select g, i, first_value(i) over w, last_value(i) over w, nth_value(i, 2) over w from t window w as (order by g groups between 1 preceding and current row) order by g, i;
select i, sum(i) over (groups between 1 preceding and 1 following) from t;
-- EXCLUDE
select g, i, sum(i) over (order by g rows between unbounded preceding and unbounded following exclude current row) from t order by g, i;
select g, i, sum(i) over (order by g range between unbounded preceding and unbounded following exclude group) from t order by g, i;
select g, i, sum(i) over (order by g range between unbounded preceding and unbounded following exclude ties) from t order by g, i;
select g, i, sum(i) over (order by g range between unbounded preceding and unbounded following exclude no others) from t order by g, i;
select g, i, sum(i) over (order by g range between current row and unbounded following exclude current row) from t order by g, i;
select g, i, sum(i) over (partition by g order by i rows between 1 preceding and 1 following exclude current row) from t order by g, i;
select g, i, first_value(i) over w, last_value(i) over w, nth_value(i, 2) over w from t window w as (order by g, i rows between 2 preceding and 2 following exclude current row) order by g, i;
select g, i, first_value(i) over w, last_value(i) over w, nth_value(i, 2) over w from t window w as (order by g range between 1 preceding and 1 following exclude group) order by g, i;
select g, i, first_value(i) over w, last_value(i) over w from t window w as (order by g rows between 1 preceding and 1 following exclude ties) order by g, i;
select i, count(*) over (rows between unbounded preceding and unbounded following exclude group) from t order by i;
select i, count(*) over (rows between unbounded preceding and unbounded following exclude ties) from t order by i;
select i, sum(i) over (order by i rows between unbounded preceding and current row exclude current row) from t order by i;
-- aggregates as window functions
select g, i, avg(i) over w, min(i) over w, max(i) over w, count(f) over w from t window w as (partition by g order by i) order by g, i;
select g, i, sum(f) over (partition by g order by i), avg(f) over (partition by g) from t order by g, i;
select g, i, string_agg(s, ',') over (partition by g order by i) from t order by g, i;
select g, i, array_agg(i) over (partition by g order by i rows between 1 preceding and 1 following) from t order by g, i;
select i, bool_and(i > 2) over (order by i rows 1 preceding), bool_or(i > 8) over (order by i rows between current row and 1 following) from t order by i;
select i, stddev(i) over (order by i rows between 2 preceding and 2 following), variance(f) over () from t order by i;
select empno, sum(bonus) over (order by empno rows between 1 preceding and 1 following), avg(bonus) over (order by empno rows 2 preceding) from empsalary order by empno;
select empno, sum(salary) filter (where salary > 4500) over (order by empno), count(*) filter (where bonus is null) over () from empsalary order by empno;
select empno, count(*) over (order by empno rows between 2 following and 1 following) from empsalary order by empno;
select i, sum(i) over (order by i rows between 1 preceding and 1 following), sum(i) over (order by i rows between current row and 2 following) from t order by i;
-- with GROUP BY, HAVING, ORDER BY, DISTINCT, LIMIT
select depname, sum(salary), rank() over (order by sum(salary) desc) from empsalary group by depname order by depname;
select depname, sum(salary), sum(sum(salary)) over (), sum(salary) * 100 / sum(sum(salary)) over () from empsalary group by depname order by depname;
select depname, count(*), row_number() over (order by depname) from empsalary group by depname having count(*) > 2 order by depname;
select g, max(i), lag(max(i)) over (order by g) from t group by g order by g;
select depname, empno, sum(salary) over (partition by depname) from empsalary where salary > 4000 order by depname, empno;
select empno, rank() over (order by salary desc, empno) as r from empsalary order by r limit 3;
select distinct depname, sum(salary) over (partition by depname) from empsalary order by 1;
select empno, row_number() over (order by empno) from empsalary order by empno desc limit 4 offset 1;
select depname, row_number() over (partition by depname order by empno) rn, empno from empsalary order by rn, depname;
select * from (select depname, empno, rank() over (partition by depname order by salary desc, empno) as r from empsalary) s where r < 3 order by depname, r;
select empno, salary, (select count(*) from empsalary e2 where e2.salary > e1.salary) as above, rank() over (order by salary desc) from empsalary e1 order by empno;
select empno, sum(salary) over (order by empno rows between (select 1) preceding and current row) from empsalary order by empno;
select x, generate_series(1, x) as y, row_number() over (order by x) from (values (1), (2), (3)) v(x) order by x, y;
select empno, row_number() over (order by empno) + rank() over (order by salary, empno) * 100 from empsalary order by empno;
select empno, sum(salary) over (order by empno), sum(salary) over (order by empno desc), max(salary) over (partition by depname order by empno) from empsalary order by empno;
select empno, sum(salary + 1) over (partition by depname order by empno), sum(salary + 1) over (partition by depname order by empno) from empsalary order by empno;
select empno, sum(salary) over (partition by depname order by empno), rank() over (partition by depname order by empno), count(*) over (partition by depname) from empsalary order by empno;
select s, count(*) over (order by s nulls first) from t order by s nulls first;
select lower(depname) d, empno, rank() over (partition by lower(depname) order by empno) from empsalary order by d, empno;
select depname, empno, sum(empno) over (order by depname, empno) from empsalary order by depname, empno;
-- IGNORE NULLS / RESPECT NULLS
select i, f, lag(f) over w, lag(f) respect nulls over w, lag(f) ignore nulls over w, lead(f) ignore nulls over w from t window w as (order by i) order by i;
select i, f, lag(f, 2) ignore nulls over w, lead(f, 2, -1) ignore nulls over w, lag(f, -1) ignore nulls over w, lag(f, 0) ignore nulls over w from t window w as (order by i) order by i;
select i, f, first_value(f) ignore nulls over w1, last_value(f) ignore nulls over w1, nth_value(f, 2) ignore nulls over w1, first_value(f) ignore nulls over w2, nth_value(f, 2) ignore nulls over w2, last_value(f) ignore nulls over w2 from t window w1 as (order by i rows between unbounded preceding and unbounded following), w2 as (order by i rows between 2 preceding and 2 following) order by i;
select i, f, first_value(f) ignore nulls over w, last_value(f) ignore nulls over w, nth_value(f, 2) ignore nulls over w, lead(f, 1) ignore nulls over w, lag(f, 1) ignore nulls over w from t window w as (order by i rows between 2 preceding and 2 following exclude current row) order by i;
select g, i, f, first_value(f) ignore nulls over w, last_value(f) ignore nulls over w from t window w as (partition by g order by i rows between 1 preceding and 1 following) order by g, i;
select x, first_value(x) ignore nulls over w, nth_value(x, 2) ignore nulls over w from (values (1), (null), (3)) v(x) window w as (rows between unbounded preceding and unbounded following exclude group) order by x;
select x, first_value(x) ignore nulls over w, nth_value(x, 2) ignore nulls over w from (values (1), (null), (3)) v(x) window w as (range between current row and unbounded following exclude ties) order by x;
select abs(1) ignore nulls;
select sum(i) ignore nulls from t;
select sum(i) respect nulls over () from t;
select row_number() ignore nulls over () from t;
select rank() respect nulls over () from t;
select ntile(1) ignore nulls over () from t;
select row_number() ignore nulls over () from e;
-- analysis errors
select row_number() from t;
select rank(i) over () from t;
select sum(i) over (order by i) over () from t;
select i from t where row_number() over () > 1;
select i from t group by i having rank() over () > 1;
select count(*) from t group by row_number() over ();
select i from t order by row_number() over ();
select i from t join t t2 on row_number() over () = 1;
select sum(row_number() over ()) from t;
select row_number() over (order by sum(i) over ()) from t;
select row_number() over (partition by rank() over ()) from t;
select sum(i) over (order by i rows between sum(1) preceding and current row) from t;
select sum(i) over (order by i range between count(*) preceding and current row) from t;
select sum(i) over (order by i groups between max(1) preceding and current row) from t;
select lag(sum(i) over ()) over () from t;
select row_number() over (order by generate_series(1, 2)) from t;
select sum(generate_series(1, 2)) over () from t;
select count(distinct i) over () from t;
select sum(i order by i) over () from t;
select row_number() filter (where i > 1) over () from t;
select count() over () from t;
select percentile_cont(0.5) within group (order by i) over () from t;
select rank() within group (order by i) over () from t;
select abs(i) over () from t;
select sum(i) over (order by i rows between i preceding and current row) from t;
select sum(i) over (order by i rows between 'x' preceding and current row) from t;
select sum(i) over (order by i range between 'x' preceding and current row) from t;
select sum(i) over (order by s range between 1 preceding and current row) from t;
select sum(i) over (order by i, g range between 1 preceding and current row) from t;
select sum(i) over (range between 1 preceding and current row) from t;
select sum(i) over (order by i range between 1.5 preceding and current row) from t;
select sum(i) over (order by f range between 1 preceding and current row) from t;
select sum(i) over (order by i rows between null preceding and current row) from t;
select sum(i) over (order by i rows between current row and null following) from t;
select sum(i) over (order by i rows between -1 preceding and current row) from t;
select sum(i) over (order by i groups between current row and -1 following) from t;
select sum(i) over (order by i rows between unbounded following and current row) from t;
select sum(i) over (order by i rows between 1 following and current row) from t;
select sum(i) over (order by i rows between current row and 1 preceding) from t;
select sum(i) over (order by i rows between 1 following and 1 preceding) from t;
select sum(i) over (order by i rows unbounded following) from t;
select sum(i) over (order by i rows between current row and unbounded preceding) from t;
select i, row_number() over () from (values (1)) v(i) window w as (order by nosuch);
insert into e select row_number() over () from t;
update e set i = row_number() over ();
select i from (values (1), (2)) v(i) where i in (select row_number() over () from t);
values (row_number() over ());
select * from generate_series(1, row_number() over ());
-- window functions in a subquery, CTE, set operation
select * from (select g, i, row_number() over (partition by g order by i) rn from t) s where rn = 1 order by g;
with w as (select i, sum(i) over (order by i) cs from t) select * from w where cs > 20 order by i;
select i, row_number() over (order by i) from t where i < 3 union all select i, rank() over (order by i desc) from t where i > 8 order by 1, 2;
select (select max(i) over () from e), (select row_number() over () from (values (1)) v);
select i, (select sum(x) over () from (values (1), (2)) v(x) limit 1) from t where i = 1;
-- in_range over numeric types (window.sql's numerics)
create table numerics (id int, f_float4 float4, f_float8 float8, f_numeric numeric);
insert into numerics values (0, '-infinity', '-infinity', '-infinity'), (1, -3, -3, -3),
  (2, -1, -1, -1), (3, 0, 0, 0), (4, 1.1, 1.1, 1.1), (5, 1.12, 1.12, 1.12), (6, 2, 2, 2),
  (7, 100, 100, 100), (8, 'infinity', 'infinity', 'infinity'), (9, 'NaN', 'NaN', 'NaN');
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 1 preceding and 1 following) order by id;
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 1 preceding and 1.1::float4 following) order by id;
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 'inf' preceding and 'inf' following) order by id;
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 'inf' preceding and 'inf' preceding) order by id;
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 'inf' following and 'inf' following) order by id;
select id, f_float4, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float4 range between 1.1 preceding and 'NaN' following) order by id;
select id, f_float8, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float8 range between 1 preceding and 1 following) order by id;
select id, f_float8, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float8 desc range between 1 preceding and 1.1::float8 following) order by id;
select id, f_float8, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float8 range between 'inf' preceding and 'inf' following) order by id;
select id, f_float8, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float8 nulls first range between 'inf' following and 'inf' following) order by id;
select id, f_float8, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_float8 range between 1.1 preceding and 'NaN' following) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric range between 1 preceding and 1 following) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric range between 1 preceding and 1.1::numeric following) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric range between 1 preceding and 1.1::float8 following) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric desc range between 'inf' preceding and 'inf' following) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric range between 'inf' preceding and 'inf' preceding) order by id;
select id, f_numeric, first_value(id) over w, last_value(id) over w from numerics window w as (order by f_numeric range between 1.1 preceding and 'NaN' following) order by id;
select id, f_numeric, sum(f_numeric) over (order by f_numeric rows between 1 preceding and 1 following), avg(f_float8) over (order by id rows between 1 preceding and 1 following) from numerics order by id;
-- in_range over time, interval, timestamp
create table datetimes (id int, f_time time, f_interval interval, f_timestamp timestamp);
insert into datetimes values (0, '10:00', '-infinity', '-infinity'), (1, '11:00', '1 year', '2000-10-19 10:23:54'),
  (2, '12:00', '2 years', '2001-10-19 10:23:54'), (3, '13:00', '3 years', '2001-10-19 10:23:54'),
  (4, '14:00', '4 years', '2002-10-19 10:23:54'), (5, '15:00', '5 years', '2003-10-19 10:23:54'),
  (6, '15:00', '5 years', '2004-10-19 10:23:54'), (7, '17:00', '7 years', '2005-10-19 10:23:54'),
  (8, '18:00', '8 years', '2006-10-19 10:23:54'), (9, '19:00', '9 years', '2007-10-19 10:23:54'),
  (10, '20:00', '10 years', '2008-10-19 10:23:54'), (11, '21:00', 'infinity', 'infinity');
select id, f_time, first_value(id) over w, last_value(id) over w from datetimes window w as (order by f_time, id rows between 1 preceding and 1 following) order by id;
select id, f_time, first_value(id) over w, last_value(id) over w from datetimes window w as (order by f_time range between '70 min'::interval preceding and '2 hours'::interval following) order by id;
select id, f_time, count(*) over w from datetimes window w as (order by f_time desc range between '70 min' preceding and '2 hours' following) order by id;
select id, f_time, count(*) over w from datetimes window w as (order by f_time desc range between '-70 min' preceding and '2 hours' following) order by id;
select id, f_time, count(*) over w from datetimes window w as (order by f_time range between 'infinity'::interval preceding and 'infinity'::interval following) order by id;
select id, f_interval, count(*) over w from datetimes window w as (order by f_interval range between '1 year' preceding and '1 year' following) order by id;
select id, f_interval, count(*) over w from datetimes window w as (order by f_interval desc range between '-1 year' preceding and '1 year' following) order by id;
select id, f_timestamp, count(*) over w from datetimes window w as (order by f_timestamp range between '1 year' preceding and '1 year' following) order by id;
select id, f_timestamp, count(*) over w from datetimes window w as (order by f_timestamp desc range between 'infinity'::interval preceding and '1 year' following) order by id;
select id, f_timestamp, count(*) over w from datetimes window w as (order by f_timestamp range between 1 preceding and 2 following) order by id;
select id, count(*) over w from datetimes window w as (order by id range between '1 year'::interval preceding and '2 years'::interval following) order by id;
-- more placement errors and corner cases
select rank() over (order by 1), count(*) from empsalary group by 1;
select rank() over (order by rank() over (order by empno)) from empsalary;
delete from empsalary where (rank() over (order by empno)) > 10;
delete from empsalary returning rank() over (order by empno);
select generate_series(1, 3) over () from empsalary;
select * from rank() over (order by empno);
select rank() over (partition by depname, order by empno) from empsalary;
select sum(salary) over (rows between unbounded.x preceding and unbounded.x following) from empsalary, (values (1)) as unbounded(x);
select empno, sum(salary) over (order by empno rows between 1 preceding and 1 following exclude ties), sum(salary) over (order by salary range between 300 preceding and 300 following exclude group) from empsalary order by empno;
select depname, sum(sum(salary)) over (order by depname), count(*) over (), rank() over (order by count(*), depname) from empsalary group by depname order by depname;
select depname, empno, sum(salary) over (partition by depname order by empno rows between 1 preceding and 1 following), sum(salary) over (order by empno) from empsalary order by depname, empno;
select empno, row_number() over w, rank() over w, dense_rank() over w from empsalary window w as (order by empno range between 1 preceding and 1 following) order by empno;
select empno, row_number() over w, count(*) over w from empsalary window w as (order by empno range between 1 preceding and 1 following) order by empno;
select depname, max(empno) over (partition by depname), empno from empsalary where empno > (select min(empno) from empsalary) order by depname, empno;
select empno, sum(salary) over (order by empno) from empsalary where false;
select i, row_number() over (order by i), row_number() over (order by i desc) from t where i < 4 order by i;
select distinct on (depname) depname, empno, rank() over (partition by depname order by salary desc, empno) from empsalary order by depname, salary desc, empno;
select i, s, last_value(s) over (order by s rows between unbounded preceding and unbounded following), min(s) over (), max(s) over () from t order by i;
select i, lag(i, 1, 'x') over (order by i) from t;
select i, lag(i, 1, 1.5) over (order by i) from t order by i;
select i, lead(s, 1, 0) over (order by i) from t;
select x, count(*) over (order by x range between unbounded preceding and 1 preceding) from (values (1), (1), (2), (null), (null), (4)) v(x) order by x;
select x, count(*) over (order by x nulls first range between 1 following and unbounded following) from (values (1), (1), (2), (null), (null), (4)) v(x) order by x;
select x, count(*) over (order by x desc range between 1 preceding and 1 following exclude current row) from (values (1), (1), (2), (null), (null), (4)) v(x) order by x;
select depname, rank() over (order by empno) from empsalary group by depname;
select sum(salary), sum(sum(salary)) over (), count(*) over () from empsalary;
select sum(salary) over (), max(salary) from empsalary;
select i, (select max(i + x) over () from (values (1), (2)) v(x) limit 1) from t order by i;
select i, sum((select 10)) over (order by i), rank() over (partition by (select t.g) order by i) from t order by i;
select g, i, sum(i) over (partition by g order by i range between unbounded preceding and current row exclude current row) from t order by g, i;
select i, count(*) over (order by i rows between current row and current row), first_value(i) over (order by i rows between current row and current row exclude current row) from t order by i;
-- placement in other statements, argument coercion
create table x1 (a int default row_number() over ());
create table x2 (a int);
insert into x2 values (row_number() over ());
insert into x2 values (1), (rank() over ());
update x2 set a = 1 where rank() over () > 1;
select count(*) filter (where row_number() over () > 1) from x2;
select * from x2 join x2 y using (a) where false;
select a from x2 group by a having sum(a) over () > 1;
select a, sum(a) over (order by a) from x2 limit row_number() over ();
select a from x2 offset rank() over ();
select sum(a) over (order by a rows between (select a from x2 limit 1) preceding and current row) from x2;
select row_number() over (order by a) from x2 group by a order by row_number() over (order by a) desc;
select a, row_number() over (partition by a order by a) from x2 group by a;
select lag(a, 1, 'x') over () from x2;
select nth_value(a, 1.5) over () from x2;
select first_value(*) over () from x2;
select count(*) over (), count(*) over () from x2;
select rank() over (order by a) filter (where a > 1) from x2;
select sum(a) over (order by a range between unbounded preceding and unbounded following exclude ties) from x2;
select (select rank() over (order by x2.a)) from x2;
select (select sum(x2.a) over ()) from x2;
select row_number() over (order by a nulls first, a desc) from x2;
select row_number() over (partition by a, a order by a, a desc) from x2;
-- a window over a WITH query read inside a recursive term (rows reset each round)

WITH RECURSIVE
  tab(id_key,link) AS (VALUES (1,17), (2,17), (3,17), (4,17), (6,17), (5,17)),
  iter (id_key, row_type, link) AS (
      SELECT 0, 'base', 17
    UNION ALL (
      WITH remaining(id_key, row_type, link, min) AS (
        SELECT tab.id_key, 'true'::text, iter.link, MIN(tab.id_key) OVER ()
        FROM tab INNER JOIN iter USING (link)
        WHERE tab.id_key > iter.id_key
      ),
      first_remaining AS (
        SELECT id_key, row_type, link
        FROM remaining
        WHERE id_key=min
      ),
      effect AS (
        SELECT tab.id_key, 'new'::text, tab.link
        FROM first_remaining e INNER JOIN tab ON e.id_key=tab.id_key
        WHERE e.row_type = 'false'
      )
      SELECT * FROM first_remaining
      UNION ALL SELECT * FROM effect
    )
  )
SELECT * FROM iter ORDER BY 1;

WITH RECURSIVE
  tab(id_key,link) AS (VALUES (1,17), (2,17), (3,17), (4,17), (6,17), (5,17)),
  iter (id_key, row_type, link) AS (
      SELECT 0, 'base', 17
    UNION (
      WITH remaining(id_key, row_type, link, min) AS (
        SELECT tab.id_key, 'true'::text, iter.link, MIN(tab.id_key) OVER ()
        FROM tab INNER JOIN iter USING (link)
        WHERE tab.id_key > iter.id_key
      ),
      first_remaining AS (
        SELECT id_key, row_type, link
        FROM remaining
        WHERE id_key=min
      ),
      effect AS (
        SELECT tab.id_key, 'new'::text, tab.link
        FROM first_remaining e INNER JOIN tab ON e.id_key=tab.id_key
        WHERE e.row_type = 'false'
      )
      SELECT * FROM first_remaining
      UNION ALL SELECT * FROM effect
    )
  )
SELECT * FROM iter ORDER BY 1;
-- tied window sort keys (tie order must match stock's sort)
select depname, empno, salary, row_number() over (order by salary) from empsalary order by empno;
select depname, empno, salary, row_number() over (partition by depname order by salary) from empsalary order by empno;
select empno, salary, lag(empno) over (order by salary), lead(empno) over (order by salary desc) from empsalary order by empno;
select empno, salary, first_value(empno) over (order by salary rows between unbounded preceding and current row), last_value(empno) over (order by salary rows between current row and unbounded following) from empsalary order by empno;
select g, i, row_number() over (order by g), nth_value(i, 2) over (order by g rows between unbounded preceding and unbounded following) from t order by i;
select g, i, array_agg(i) over (order by g rows between unbounded preceding and current row) from t order by i;
select g, i, ntile(3) over (order by g nulls first) from t order by i;
select depname, empno, string_agg(empno::text, ',') over (partition by depname order by salary rows between unbounded preceding and current row) from empsalary order by empno;
-- P1-328: count(text) in a moving frame (int8dec_any ignores its by-ref input); the statement after it gets only its own rows
create temp table wbr(n numeric(10,2), s text, i int);
insert into wbr values (1,'a',1),(1,null,2),(2,'b',3),(null,'c',4),(null,null,5),(3,'d',6);
select n, s, count(s) over (order by n range between current row and unbounded following) from wbr order by i;
select 1.00 from (select count(s) over (order by n range between current row and unbounded following) from wbr) q;
select 1;
select i, count(s) over (order by i rows between current row and unbounded following) from wbr order by i;
