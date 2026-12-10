-- P1-131: deep recursion fails with check_stack_depth's error instead of
-- overflowing the session thread's stack (which aborts the whole server).
-- The CONTEXT of a recursion error repeats once per level, and our levels
-- use more stack than stock's, so recursive calls catch the error and
-- report only its code and message.
create function infinite_recurse() returns int as
'select infinite_recurse()' language sql;
create function catch_deep(q text) returns text language plpgsql as $$
begin
  execute q;
  return 'ok';
exception when statement_too_complex then
  return sqlstate || ': ' || sqlerrm;
end $$;
select catch_deep('select infinite_recurse()');
create function plpgsql_recurse(n int) returns int language plpgsql as $$
begin
  return plpgsql_recurse(n + 1);
end $$;
select catch_deep('select plpgsql_recurse(1)');
-- a recursive trigger
create table trig_recurse (a int);
create function trig_recurse() returns trigger language plpgsql as $$
begin
  insert into trig_recurse values (new.a + 1);
  return new;
end $$;
create trigger trig_recurse before insert on trig_recurse
  for each row execute function trig_recurse();
select catch_deep('insert into trig_recurse values (1)');
select count(*) from trig_recurse;
-- deeply nested expressions: parse analysis recursion
select 1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1+1;
select catch_deep('select 1' || repeat('+1', 200));
select catch_deep('select 1' || repeat('+1', 100000));
select catch_deep('select x' || repeat('+x', 100000) || ' from (values (1)) v(x)');
-- P1-184: every recursive path errors instead of overflowing the thread
-- stack (nesting of 100000 is far past stock's 2MB, and ours)
create table deep_t (x int);
insert into deep_t values (1);
-- Parenthesized nesting overflows stock's grammar stack ("memory exhausted",
-- a syntax error) before check_stack_depth; either error counts here.
create function catch_nested(q text) returns text language plpgsql as $$
begin
  execute q;
  return 'ok';
exception when statement_too_complex or syntax_error then
  return 'handled';
end $$;
-- nested sublinks, EXISTS, function calls, CASE, boolean operators
select catch_nested('select ' || repeat('(select ', 100000) || '1' || repeat(')', 100000));
select catch_nested('select 1 where ' || repeat('exists (select 1 where ', 100000) || 'true' || repeat(')', 100000));
select catch_nested('select ' || repeat('abs(', 100000) || '1' || repeat(')', 100000));
select catch_nested('select ' || repeat('case when true then ', 100000) || '1' || repeat(' end', 100000));
select catch_nested('select x from deep_t where ' || repeat('(x = 1 and ', 100000) || 'true' || repeat(')', 100000));
select catch_nested('select x from deep_t where ' || repeat('not ', 100000) || 'true');
-- the planner and EXPLAIN VERBOSE (deparse) of deep trees
select catch_nested('explain verbose select ' || repeat('abs(', 100000) || 'x' || repeat(')', 100000) || ' from deep_t');
select catch_nested('explain verbose select x from deep_t where ' || repeat('(x = 1 and ', 100000) || 'true' || repeat(')', 100000));
select catch_deep('select x from deep_t ' || repeat('join deep_t using (x) ', 100000));
select catch_deep('select x from deep_t ' || repeat('union select x from deep_t ', 100000));
select catch_nested('select x from ' || repeat('(select x from ', 100000) || 'deep_t' || repeat(') q', 100000));
select catch_nested('explain verbose select x from ' || repeat('(select x from ', 100000) || 'deep_t' || repeat(') q', 100000));
select catch_nested('with recursive w as (select 1) select ' || repeat('(with w as (select 1) select ', 100000) || '1' || repeat(')', 100000));
-- deparsing a view that parse analysis accepted
create function deep_view(n int) returns text language plpgsql as $$
begin
  execute 'create or replace view deep_v as select x from ' || repeat('(select x from ', n) || 'deep_t' || repeat(') q', n);
  return left(pg_get_viewdef('deep_v'), 20);
end $$;
select deep_view(10);
-- PL/pgSQL nesting: parser and executor
select catch_nested('do $d$ begin ' || repeat('begin ', 100000) || 'null;' || repeat(' end;', 100000) || ' end $d$');
select catch_nested('do $d$ begin ' || repeat('if true then ', 100000) || 'null;' || repeat(' end if;', 100000) || ' end $d$');
select catch_nested('do $d$ begin ' || repeat('loop ', 100000) || 'exit;' || repeat(' end loop;', 100000) || ' end $d$');
-- jsonpath
select catch_nested('select ''' || repeat('(', 100000) || '$.a' || repeat(')', 100000) || '''::jsonpath');
select 1 as still_here_2;
-- the error itself, outside a function
do $$ begin execute 'select 1' || repeat('+1', 100000); end $$;
-- the hint shows max_stack_depth
set max_stack_depth = '200kB';
do $$ begin execute 'select 1' || repeat('+1', 100000); end $$;
select catch_deep('select infinite_recurse()');
reset max_stack_depth;
-- the session (and the server) keep working
select 1 as still_here;
-- composite types can't contain themselves (heap.c CheckAttributeType):
-- such a type made every comparison of records or arrays recurse forever
create table recur1 (f1 int);
alter table recur1 add column f2 recur1;
alter table recur1 add column f2 recur1[];
create domain array_of_recur1 as recur1[];
alter table recur1 add column f2 array_of_recur1;
create table recur2 (f1 int, f2 recur1);
alter table recur1 add column f2 recur2;
alter table recur1 add column f2 int;
alter table recur1 alter column f2 type recur2;
create type two_ints as (a int, b int);
create type two_ints_range as range (subtype = two_ints);
alter type two_ints add attribute c two_ints_range;
alter type two_ints alter attribute b type two_ints_range;
select row(1, 2)::two_ints < row(1, 3)::two_ints;
select array[row(1, 2)::two_ints] < array[row(1, 3)::two_ints];
select x from (values (array[row(2, 1)::two_ints]), (array[row(1, 2)::two_ints])) v(x) order by 1;
-- P1-372: the same in a parallel worker thread: the error, with its HINT,
-- instead of a crash of the whole server
create function infinite_recurse_p() returns int as
'select infinite_recurse_p()' language sql parallel safe;
create function catch_deep_hint(q text) returns text language plpgsql as $$
declare h text;
begin
  execute q;
  return 'ok';
exception when statement_too_complex then
  get stacked diagnostics h = pg_exception_hint;
  return sqlstate || ': ' || sqlerrm || ' / ' || h;
end $$;
set debug_parallel_query = on;
select catch_deep_hint('select infinite_recurse_p()');
reset debug_parallel_query;
select 1;
