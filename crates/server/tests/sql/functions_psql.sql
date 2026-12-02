-- P1-114: pg_get_function_*, pg_function_is_visible through psql's \df, \df+, \sf.
select pg_get_function_result('abs(numeric)'::regprocedure);
select pg_get_function_arguments('abs(numeric)'::regprocedure);
select pg_get_function_identity_arguments('abs(numeric)'::regprocedure);
select pg_get_functiondef('abs(numeric)'::regprocedure);
select pg_get_functiondef('generate_series(int,int)'::regprocedure);
create function pgf1(a int, b text default 'x', out c int, variadic d int[] default '{}') returns setof int language sql immutable strict parallel safe cost 5 rows 7 as $$ select 1, 2 $$ set search_path = 'pg_catalog', public set work_mem = '1MB';
create function pgf2(a int) returns table(x int, y text) language plpgsql as $$ begin return query select 1, 'a'; end $$;
create procedure pgp1(inout a int, in b text default null) language plpgsql as $$ begin end $$;
create function pgf3(a int, b int) returns int language sql return a + b;
create function pgf4(a int) returns int language sql begin atomic select a * 2; select a + 1; end;
select pg_get_functiondef('pgf1'::regproc);
select pg_get_functiondef('pgf2'::regproc);
select pg_get_functiondef('pgp1'::regproc);
select pg_get_functiondef('pgf3'::regproc);
select pg_get_functiondef('pgf4'::regproc);
select pg_get_function_result('pgf1'::regproc), pg_get_function_result('pgf2'::regproc), pg_get_function_result('pgp1'::regproc);
select pg_get_function_arguments('pgf1'::regproc), pg_get_function_identity_arguments('pgf1'::regproc);
select pg_get_function_arg_default('pgf1'::regproc, 2), pg_get_function_arg_default('pgf1'::regproc, 4), pg_get_function_arg_default('pgf1'::regproc, 1);
select pg_get_function_sqlbody('pgf3'::regproc), pg_get_function_sqlbody('pgf4'::regproc), pg_get_function_sqlbody('pgf1'::regproc);
select pg_get_functiondef(0::oid);
\df+ pgf1
\sf pgf1
\sf pgf3
\sf pgf4
\sf pgp1
\df abs
\df *generate_series*
\da percentile*
\sf pg_get_keywords
\df pgf*
\sf abs(numeric)
\sf generate_series(int,int)
