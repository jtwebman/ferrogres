-- P1-33: set-returning functions, NULL-aware and variadic functions,
-- session functions. Compared with stock statement by statement.

-- generate_series in FROM and in the target list
select * from generate_series(1, 5);
select g, g * 2 as twice from generate_series(10, 1, -3) g;
select * from generate_series(1, 3) with ordinality as t(v, n);
select * from rows from (generate_series(1, 3), generate_series(5, 6)) as r(a, b);
select generate_series(1, 3) as a, generate_series(1, 2) as b;
select generate_series(1, generate_series(1, 3));
select a, generate_series(1, a) from generate_series(1, 3) a;
select * from generate_series(0, 1, 0.25);
select * from generate_series(-2::int8, 2::int8, 2);
select generate_series(1, 3) order by 1 desc;

-- tables built with generate_series
create table gs (a int, b text);
insert into gs select g, 'row ' || g::text from generate_series(1, 20) g;
insert into gs values (generate_series(21, 23), 'srf');
select count(*), sum(a), max(b) from gs;
select a, b from gs where a > 18 order by a;
select a % 4 as k, count(*) from gs group by 1 order by 1;
select x.a, y from gs x, generate_series(1, x.a) y where x.a < 3 order by 1, 2;
select a, generate_series(1, 2) from gs where a <= 2 order by 1, 2;
select a from gs order by a limit 3 offset 2;

-- errors
select * from gs where generate_series(1, 2) > a;
update gs set a = generate_series(1, 2);
select sum(generate_series(1, 3));
select case when true then generate_series(1, 3) end;
select * from generate_series(1, 2, 0);
select * from generate_series(1, 3) as t(a, b);

-- NULL-aware and variadic functions
select concat('x', null, 1, false), concat_ws(', ', a, b, null) from gs where a = 1;
select num_nulls(a, null, b), num_nonnulls(a, null, b) from gs where a = 1;
select format('%s has %s', b, a), format('%3$s %1$s', 1, 2, 3) from gs where a = 2;
select format('[%10s] [%-10s] [%L] [%I]', 'r', 'l', 'it''s', 'Mixed Case');
select scale(12.345), min_scale(12.340), scale('NaN'::numeric) is null;
select quote_nullable(null), quote_nullable('a''b');
select pg_typeof(a), pg_typeof(b), pg_typeof(1.0) from gs where a = 1;

-- input validation
select pg_input_is_valid('12', 'int4'), pg_input_is_valid('12x', 'int4');
select pg_input_is_valid('3000000000', 'integer'), pg_input_is_valid('3000000000', 'bigint');
select * from pg_input_error_info('12x', 'int4');
select * from pg_input_error_info('1e999', 'float8');
select * from pg_input_error_info('abcdef', 'varchar(3)');
select * from pg_input_error_info('ok', 'text');
select pg_input_is_valid('1', 'no_such_type');

-- settings
select current_setting('search_path');
select set_config('extra_float_digits', '0', false);
select 0.1::float8 + 0.2::float8;
show extra_float_digits;
reset extra_float_digits;
begin;
select set_config('search_path', 'pg_catalog', true);
select current_setting('search_path');
commit;
select current_setting('search_path');
begin;
select set_config('work_mem', '1MB', false);
rollback;
show work_mem;
select set_config('custom.thing', 'hello', false), current_setting('custom.thing');
select current_setting('custom.missing', true), current_setting('custom.thing', true);
select current_setting('no_such_setting');
select set_config('no_such_setting', 'x', false);

-- session values
select current_database(), current_schema(), current_schemas(true), current_schemas(false);
select current_user, session_user, current_catalog, current_schema;

-- random: reproducible after setseed
select setseed(0.5);
select random() from generate_series(1, 5);
select random(1, 6) from generate_series(1, 5);
select random(-2147483648, 2147483647) from generate_series(1, 3);
select random(-9223372036854775808, 9223372036854775807) from generate_series(1, 3);
select random_normal() from generate_series(1, 3);
select random(-1e30, 1e30) from generate_series(1, 4);
select random(-0.4, 0.4) from generate_series(1, 4);
select n, random(0, trim_scale(abs(1 - 10.0^(-n)))) from generate_series(-20, 20, 5) n;
select setseed(-0.25), random();
select random(5, 1);
select setseed(1.5);
select random(7, 7), random(-3::int8, -3);

-- a non-SETOF SQL function returning a composite stops at the first row
create type nsf_t as (a int, b text);
create function nsf_f(int) returns nsf_t as 'select i, ''x'' || i from generate_series(1, 3) i' language sql;
select * from nsf_f(1);
select * from nsf_f(1) with ordinality;
select * from rows from (nsf_f(1), generate_series(1, 2)) as t(a, b, c);
create function nsf_r(int) returns record as 'select i, ''x'' || i from generate_series(1, 3) i' language sql;
select * from nsf_r(1) as (a int, b text);
drop function nsf_r(int);
drop function nsf_f(int);
drop type nsf_t;

-- SQL function statements on a table with ALSO / INSTEAD rules (P1-258)
create table fr_t(f1 serial, data text);
create table fr_log(f1 int, data text);
create rule fr_also as on insert to fr_t do also insert into fr_log values (new.f1, new.data);
create function fr_ins(text) returns setof int as
$$ insert into fr_t(data) values($1), ($1 || '2') returning f1 $$ language sql;
select fr_ins('a');
select * from fr_ins('b') limit 1;
select * from fr_t order by f1;
select * from fr_log order by f1;
create function fr_ins1(text) returns void as $$ insert into fr_t(data) values($1) $$ language sql;
select fr_ins1('c');
select count(*) from fr_log;
create rule fr_inst as on update to fr_t do instead nothing;
create function fr_upd() returns void as $$ update fr_t set data = 'x'; select 1 $$ language sql;
select fr_upd();
select data from fr_t order by f1;
drop table fr_t, fr_log cascade;
drop function fr_ins(text), fr_ins1(text), fr_upd();

-- the rule's UPDATE sees the row the INSERT wrote (CommandCounterIncrement between queries)
create table fr_u(id int, n int default 0);
create rule fr_upd_also as on insert to fr_u do also update fr_u set n = 7 where id = new.id;
create function fr_ins_u(int) returns void as $$ insert into fr_u(id) values($1) $$ language sql;
select fr_ins_u(1);
select * from fr_u;
drop table fr_u cascade;
drop function fr_ins_u(int);
