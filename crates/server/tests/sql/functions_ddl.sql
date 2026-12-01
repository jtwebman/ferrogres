-- CREATE/ALTER/DROP FUNCTION and PROCEDURE, CALL, SQL-language function
-- execution (P1-50, P1-22). Must match stock in simple and extended
-- protocol. Left out (not supported yet): stored bodies with joins,
-- aggregates, DML; composite results outside FROM; DO; PL/pgSQL.
create table ft (a int, b text);
insert into ft values (1, 'one'), (2, 'two'), (3, 'three');
-- quoted bodies
create function add1(x int) returns int as 'select x + 1' language sql;
select add1(41), add1(null);
create function add1s(int) returns int strict immutable as $$ select $1 + 1 $$ language sql;
select add1s(1), add1s(null);
create function qual(x int) returns int language sql as 'select qual.x * 2';
select qual(21);
create function two(a int, b int default 10) returns int language sql as 'select a + b';
select two(1), two(1, 2), two(b => 5, a => 1);
create function cnt() returns bigint language sql stable as 'select count(*) from ft';
select cnt();
create function names_of(int) returns setof text language sql as 'select b from ft where a <= $1 order by a';
select * from names_of(2);
select names_of(3);
create function tab(lim int) returns table (x int, y text) language sql as 'select a, b from ft where a <= lim order by a';
select * from tab(2);
create function outs(in i int, out d int, out s text) language sql as 'select i * 2, i::text';
select * from outs(4);
create function polyout(anyelement, out a anyelement, out b int) language sql as 'select $1, 2';
select * from polyout(42);
select * from polyout('x'::text);
create function getft() returns setof ft language sql as 'select * from ft where a < 3 order by a';
select * from getft();
create function getft1(int) returns ft language sql as 'select * from ft where a = $1';
select b, a from getft1(2);
create function voidf() returns void language sql as 'select 1';
select voidf();
create function coerced() returns numeric language sql as 'select 1::int';
select coerced();
create function multi(x int) returns int language sql as 'select 1; select x + 100';
select multi(1);
create function noresult(x int) returns int language sql as 'select a from ft where a > x';
select noresult(100), noresult(1);
create function poly(anyelement) returns anyelement language sql as 'select $1';
select poly(3), poly('x'::text);
create function polyarr(anyelement) returns anyarray language sql as 'select array[$1, $1]';
select polyarr(7);
create function vol(x int) returns int language sql as 'insert into ft values (x, ''new'') returning a';
select vol(10);
select * from ft order by a;
create function nested(x int) returns int language sql as 'select add1(add1(x))';
select nested(1);
-- SQL-standard bodies
create function sb1(x int) returns int return x * 3;
select sb1(3);
create function sb2(x text) returns text strict immutable parallel safe leakproof
    return substr(encode(sha256(x::bytea), 'hex'), 1, 32);
select sb2('abc');
create function sb3(x int) returns setof int begin atomic select a from ft where a > x order by a desc limit 2; end;
select * from sb3(0);
create function sb4() returns int begin atomic select 1; select 2; end;
select sb4();
create function sb5() returns void begin atomic end;
select sb5();
create procedure sbp(x int) begin atomic insert into ft values (x, 'sbp'); end;
call sbp(30);
create function sbi(x int) returns int begin atomic insert into ft values (x + 1, 'sbi') returning a * 2; end;
select sbi(40);
select * from ft where a >= 30 order by a;
-- built-in SQL functions
select 'x' || 1, 2 || 'y', quote_nullable(5), quote_literal(5);
-- CREATE OR REPLACE
create or replace function add1(x int) returns int as 'select x + 2' language sql;
select add1(1);
create function add1(x int) returns int as 'select x' language sql;
create or replace function add1(x int) returns text as 'select x::text' language sql;
create or replace function add1(y int) returns int as 'select y' language sql;
create or replace function two(a int, b int) returns int language sql as 'select a';
create or replace function two(a int, b int default 1.5) returns int language sql as 'select a';
create or replace function outs(in i int, out d int, out t text) language sql as 'select i, ''x''';
create or replace procedure add1(x int) as 'select 1' language sql;
-- errors
create function bad1(int) returns int language sql as 'select ''not an integer''';
create function bad2(int) returns int language sql as 'not even sql';
create function bad3(int) returns int language sql as 'select 1, 2';
create function bad4(int) returns int language sql as 'select $2';
create function bad5(int) returns int language sql as 'select nosuchcol';
create function bad6(int) returns int language sql as '';
create function bad7(int) returns int language sql as 'a', 'b';
create function bad8(int) returns int language sql;
create function bad9(int) returns int as 'select 1';
create function bad10(int) returns int language nosuchlang as 'select 1';
create function bad11(nosuchtype) returns int language sql as 'select 1';
create function bad12(int) returns nosuchtype language sql as 'select 1';
create function bad13(anyelement) returns int language sql return 1;
create function bad14() returns anyelement language sql as 'select 1';
create function bad15(x int, x int) returns int language sql as 'select 1';
create function bad16(x int default 1, y int) returns int language sql as 'select 1';
create function bad17(out x int) returns text language sql as 'select 1';
create function bad18(int) returns int language sql immutable volatile as 'select 1';
create function bad19(int) returns int language sql rows 10 as 'select 1';
create function bad20(int) returns int language sql cost -1 as 'select 1';
create function bad21(variadic int) returns int language sql as 'select 1';
create function bad22(int) returns int language sql immutable as 'insert into ft values (1)';
create function bad23() returns internal language sql as 'select 1';
create function bad24() returns int language internal as 'nosuchbuiltin';
create function bad25(setof int) returns int language sql as 'select 1';
create function bad26() returns setof int language sql as 'select 1' window;
create procedure badp(int) language sql immutable as 'select 1';
-- runtime errors (not inlinable: two statements)
create function divz(x int) returns int language sql as 'select 1; select 1 / x';
select divz(0);
-- inlined (stock: no SQL function context on errors)
create function inl(x int) returns int language sql immutable as 'select x * 10';
select inl(a) from ft order by a;
create function inldiv(x int) returns int language sql as 'select 10 / x';
select inldiv(a - a) from ft where a = 1;
select 'a' || a from ft order by a;
-- internal-language functions
create function myint4pl(int, int) returns int language internal strict as 'int4pl';
select myint4pl(2, 3);
-- procedures and CALL
create procedure p1(x int) language sql as 'insert into ft values (x, ''p1'')';
call p1(20);
select * from ft where b = 'p1';
create procedure p2(inout x int, out y text) language sql as 'select x * 2, ''y''';
call p2(5, null);
call p1(1, 2);
call add1(1);
call nosuchproc();
select p1(1);
-- ALTER
alter function add1(int) immutable strict cost 5;
select provolatile, proisstrict, procost from pg_proc where proname = 'add1';
alter function add1(int) rename to add1_renamed;
select add1_renamed(1);
alter function add1_renamed(int) rename to two;
alter procedure p1(int) rename to p1r;
alter function p1r(int) immutable;
alter function nosuch(int) stable;
-- catalog rows
select proname, prokind, provolatile, proisstrict, proretset, pronargs, pronargdefaults,
       prorettype::regtype, proargtypes, proallargtypes, proargmodes, proargnames, prosrc, probin,
       procost, prorows, provariadic::regtype, proparallel, prosecdef, proleakproof
  from pg_proc where pronamespace = 2200 order by proname, proargtypes::text;
-- DROP
drop function add1_renamed(int);
drop function add1_renamed(int);
drop function if exists add1_renamed(int);
drop function if exists nosuchschema.f(int);
drop function if exists f(nosuchtype);
drop function nested;
drop function two;
drop function two(int, int), sb1(int);
drop procedure p1r;
drop procedure two(int);
drop function p2;
drop routine p2;
drop function poly(anyelement), polyarr(anyelement);
create function dep1() returns int return 1;
create function dep2(x int default dep1()) returns int return x;
drop function dep1();
drop function dep1() cascade;
select count(*) from pg_proc where proname in ('dep1', 'dep2');
