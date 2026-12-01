-- Mixed statements for the stock-vs-stock test: rows, types, errors,
-- notices, parameter changes, COPY, psql meta-commands, odd lexing.
\set ON_ERROR_STOP 0
create table t (a int primary key, b text, c numeric(10,2), d varchar(5));
insert into t values (1, 'one', 1.5, 'x'), (2, NULL, 2.25, 'yy'), (3, 'th;ree', NULL, NULL);
select * from t order by a;
select b, count(*) from t group by b;
select 'a'::varchar(5) as v, 1.0::numeric(4,1), 0.1::float8 + 0.2 as f, now() is not null;
select $f$dollar ; quoted$f$, $$x$$ /* comment ; here */ ;
select 1 / 0;
select * from no_such_table;
selec 1;
select 123abc;
select "" from t;
select E'\u12';
drop table if exists no_such_table;
do $$ begin raise notice 'hello %', 42; raise warning 'careful' using hint = 'a hint', detail = 'some detail'; end $$;
set datestyle = 'SQL, DMY';
select '2024-03-01'::date;
reset datestyle;
set application_name = 'other';
begin;
insert into t values (4, 'four', 4, 'z');
select 1 / 0;
select 1;
rollback;
select count(*) from t;
copy t (a, b) from stdin;
10	ten
11	\N
\.
copy (select a, b from t order by a) to stdout;
select 1 as x \; select 2 as y;
select a from t where a > 2 \gset
select :'a';
\echo meta command lines are skipped
values (3), (1), (2);
explain (costs off) select * from t where a = 1;
;
select pg_typeof(c) from t limit 1
