-- PL/pgSQL (P1-55): DO blocks, functions, procedures, the statement set,
-- RAISE, exception blocks, CONTEXT lines, extra checks. Must match stock.
-- Left out: triggers, composite values, COMMIT/ROLLBACK (exception blocks
-- that write: subxact.sql).
do $$ begin raise notice 'hello %', 1+1; end $$;
create function f1(int) returns int language plpgsql as $$ declare x int := $1; begin x := x * 2; if x > 4 then return x; else return -x; end if; end $$;
select f1(1), f1(5);
do $$ declare r record; begin for r in select g from generate_series(1,3) g loop raise notice 'r %', r.g; end loop; end $$;
do $$ begin perform 1/0; exception when division_by_zero then raise notice 'caught %', sqlerrm; end $$;
do $$ begin raise exception 'boom %', 42; end $$;
create function f2() returns int language plpgsql as $$ begin return 1/0; end $$;
select f2();
create function f3() returns int language plpgsql as $$ begin retur 1; end $$;
insert into t values (1,'x');
do $$ declare m text; d text; c text; begin perform 1/0; exception when others then get stacked diagnostics m = message_text, d = pg_exception_detail, c = pg_exception_context; raise notice 'm=% c=%', m, c; end $$;
do $$ begin raise exception using message = 'custom', detail = 'det', hint = 'hnt', errcode = '22012'; end $$;
do $$ begin raise sqlstate '22012' using message = 'x'; exception when division_by_zero then raise notice 'caught'; end $$;
do $$ begin raise division_by_zero; end $$;
do $$ begin raise notice 'a % b %', 1; end $$;
do $$ begin raise warning 'w'; raise info 'i'; raise log 'l'; raise debug 'd'; end $$;
create procedure p1(inout x int) language plpgsql as $$ begin x := x * 10; end $$;
call p1(4);
do $$ declare y int := 3; begin call p1(y); raise notice 'y=%', y; end $$;
create function sr(n int) returns setof int language plpgsql as $$ begin for i in 1..n loop return next i*i; end loop; return query select 100; end $$;
select * from sr(3);
create function o2(a int, out b int, out c text) language plpgsql as $$ begin b := a+1; c := 'z'; end $$;
select * from o2(1);
do $$ declare r record; n int; begin execute format('select %L::text as v, $1 + 1 as w', 'q') into r using 41; raise notice '% %', r.v, r.w; get diagnostics n = row_count; raise notice 'rc %', n; end $$;
do $$ <<outer>> declare i int := 0; begin loop i := i + 1; continue when i < 3; exit outer when i > 5; raise notice 'i=%', i; end loop; end $$;
do $$ declare x int := 2; begin case x when 1 then raise notice 'one'; when 2,3 then raise notice 'two-three'; else raise notice 'else'; end case; end $$;
do $$ declare x int := 9; begin case x when 1 then raise notice 'one'; end case; end $$;
do $$ declare c scroll cursor for select g from generate_series(1,5) g; v int; begin open c; fetch last from c into v; raise notice 'last %', v; fetch prior from c into v; raise notice 'prior %', v; move absolute 1 in c; fetch c into v; raise notice 'abs %', v; close c; end $$;
do $$ begin perform x; end $$;
do $$ declare x int; begin x := 'abc'; end $$;
do $$ declare x int not null := 1; begin x := null; end $$;
do $$ begin assert 1 = 2, 'assert msg'; end $$;
do $$ begin assert false; end $$;
do $$ declare a int[] := array[1,2,3]; s int := 0; x int; begin foreach x in array a loop s := s + x; end loop; raise notice 's=%', s; a[2] := 20; raise notice '%', a; end $$;
do $$ begin begin raise exception 'inner'; exception when others then raise notice 'h1 %', sqlerrm; raise; end; exception when others then raise notice 'h2 %', sqlerrm; end $$;
create function err_in(n int) returns int language plpgsql as $$ begin return 10/n; end $$;
create function err_out(n int) returns int language plpgsql as $$ declare r int; begin r := err_in(n) + 1; return r; end $$;
select err_out(0);
do $$ declare r record; begin select * into strict r from t where a = 99; end $$;
do $$ begin while false loop end loop; for i in reverse 3..1 by 1 loop raise notice 'r %', i; end loop; end $$;
do $$ begin update t set b = 'z' where a = 1; if found then raise notice 'found'; end if; end $$;
do $$ begin execute 'select 1'; raise notice 'ok'; end $$;
do $$ begin select 1; end $$;
do $$ declare q text := 'abc'; begin raise notice '%', quote_ident(q) || length(q); end $$;
create procedure p2(a int, out b int, inout c text) language plpgsql as $$ begin b := a * 2; c := c || '!'; end $$;
call p2(1, null, 'hi');
do $$ declare x int; y text := 'yo'; begin call p2(5, x, y); raise notice '% %', x, y; end $$;
do $$ declare y text := 'yo'; begin call p2(5, 1, y); end $$;
CREATE PROCEDURE test_proc10(IN a int, OUT b int, IN c int DEFAULT 11)
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE NOTICE 'a: %, b: %, c: %', a, b, c;
  b := a - c;
END;
$$;
CALL test_proc10(10, null);
CALL test_proc10(10, null, 3);
CALL test_proc10(10, b => null);
CALL test_proc10(b => null, a => 10);
CREATE PROCEDURE test_proc12(a anyelement, INOUT b anyelement, INOUT c anyarray)
LANGUAGE plpgsql
AS $$
BEGIN
  RAISE NOTICE 'a: %, b: %, c: %', a, b, c;
  b := a;
  c := array[a];
END;
$$;
CALL test_proc12(1, 2, '{3}'::int[]);
DO $$
DECLARE _a int; _b int; _c int[];
BEGIN
  _a := 10;
  CALL test_proc12(_a, _b, _c);
  RAISE NOTICE '_a: %, _b: %, _c: %', _a, _b, _c;
END
$$;
set plpgsql.extra_warnings to 'shadowed_variables';
create function shadowtest(in1 int) returns table (out1 int) as $$
declare
in1 int;
out1 int;
begin
end
$$ language plpgsql;
select shadowtest(1);
set plpgsql.extra_errors to 'shadowed_variables';
create or replace function shadowtest2(f1 int) returns boolean as $$
declare f1 int; begin return 1; end $$ language plpgsql;
reset plpgsql.extra_errors;
reset plpgsql.extra_warnings;
set plpgsql.extra_warnings to 'too_many_rows,strict_multi_assignment';
do $$ declare x int; y int; begin select v from generate_series(1,2) g(v) into x; select 1,2,3 into x, y; end $$;
reset plpgsql.extra_warnings;
set plpgsql.print_strict_params to true;
create table st (f1 int, f2 text);
insert into st values (1, 'a'), (2, 'b'), (2, 'c');
create function stricttest(p1 int, p3 text) returns void language plpgsql as $$
declare x record; begin select * from st where f1 = p1 and f2 <> p3 into strict x; end $$;
select stricttest(2, 'foo');
select stricttest(7, 'foo');
do $$ declare x record; begin execute 'select * from st where f1 = $1' using 2 into strict x; end $$;
reset plpgsql.print_strict_params;
create function inner_func(int) returns int language plpgsql as $$
declare _context text; begin get diagnostics _context = pg_context; raise notice '***%***', _context; return 2 * $1; end $$;
create function outer_func(int) returns int language plpgsql as $$
declare myresult int; begin myresult := inner_func($1); return myresult; end $$;
select outer_func(10);
do $$ declare x int[]; begin foreach x slice 1 in array array[[1,2],[3,4]] loop raise notice '%', x; end loop; end $$;
create function rttest() returns setof int language plpgsql as $$ begin return query execute 'select 10 into no_such_table'; end $$;
select * from rttest();
do $$ begin perform 1/0; end $$;

-- P1-195: each statement of an EXECUTEd string is analyzed right before it runs
do $$ begin execute 'create table exec_multi (a int); insert into exec_multi values (1)'; end $$;
select * from exec_multi;
drop table exec_multi;
create table sq_multi(a int); insert into sq_multi values (1);
select * from sq_multi;
drop table sq_multi;

-- P8-11j: a trigger whose UPDATE fires itself again, the nested call
-- planning it again (no plan borrow held across execution); error context
-- frames popped after errors; simple expressions planned under a Gather
create table rlink (name text primary key, link text);
insert into rlink values ('a', ''), ('b', '');
create function rlink_set(myname text, blname text) returns int language plpgsql as $$
begin
  if blname = '' then return 0; end if;
  -- (a catalog change: the nested call plans the UPDATE again)
  create or replace function rlink_dummy() returns int language sql as 'select 1';
  update rlink set link = myname where name = blname and link <> myname;
  if not found and not exists (select 1 from rlink where name = blname) then
    raise exception '% does not exist', blname;
  end if;
  return 0;
end $$;
create function rlink_trig() returns trigger language plpgsql as $$
declare dummy int;
begin
  if new.link <> old.link then
    dummy := rlink_set(new.name, new.link);
  end if;
  return new;
end $$;
create trigger rlink_t after update on rlink for each row execute function rlink_trig();
update rlink set link = 'b' where name = 'a';
select * from rlink order by name;
update rlink set link = 'zz' where name = 'a';
create function ctx_show() returns text language plpgsql as $$
declare c text;
begin
  get diagnostics c = pg_context;
  return c;
end $$;
select ctx_show();
-- a simple expression under debug_parallel_query (planned under a Gather)
create function zdiv() returns int language plpgsql parallel safe as $$
declare v int := 1/0;
begin return v; end $$;
create function ztrap() returns text language plpgsql as $$
begin
  perform zdiv();
  return 'no error';
exception when division_by_zero then return 'division_by_zero';
end $$;
create function mkrec(n int) returns record language plpgsql parallel safe as $$
begin
  return case n when 1 then row(1) else row(1, 2) end;
end $$;
begin;
set local debug_parallel_query = 1;
select ztrap();
select mkrec(x) from generate_series(1, 2) x order by x;
rollback;
