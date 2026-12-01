select 1 = 2 = 3
select 1 < 2 > 3
select 1 is null is null
select 1 in (1) in (true)
select 1 is distinct from 2 is null
select 1 is distinct from 2 = 3
select 'a' like 'b' like 'c'
select 'a' like 'b' escape 'c' escape 'd'
select 1 between 0 and 2 between 0 and 1
select 1 between 0 and 2 = true
select true and from pg_class
select true or from pg_class
select 1 is from pg_class
select 1 between from pg_class
select 1 in from pg_class
select 1 like from pg_class
select 1 collate from pg_class
select 1 at from pg_class
select 1 operator from pg_class
select 1 not from pg_class
select 1 or 2 and from pg_class
select not 1 and from pg_class
select 1 + 2 and from pg_class
select a.*.b from pg_class a
select a.*[1] from pg_class a
select (a).b.* from pg_class a
select 1 2
select from
select
select 1 +
select (1
select ((select 1)) + 1
select ((select 1) union (select 2))
select ((select 1) union select 2)
select ((select 1) + 1)
select ((select 1), 2)
select ((select 1) x)
select * from (t)
select * from (select 1) s join (select 2) t on true
select * from ((select 1) s join (select 2) t on true)
select * from ((select 1) s)
select * from ((select 1))
select * from (pg_class a join pg_class b on true) j
select * from (pg_class a join pg_class b on true) j join pg_class c using (oid)
select * from pg_class a cross join pg_class b join pg_class c on true
select * from pg_class a join pg_class b join pg_class c on true on true
select * from pg_class a natural join pg_class b on true
select * from pg_class a join pg_class b
select * from pg_class a left outer join pg_class b on true
select * from pg_class a left inner join pg_class b on true
select 1 limit 1, 2
select 1 limit 1 limit 2
(select 1 order by 1) order by 1
(select 1 limit 1) limit 2
(select 1 offset 1) offset 2
select 1 fetch first 1 row with ties
select 1 order by 1 fetch first 1 row with ties
select 1 order by 1 fetch first row only
select 1 offset 1 rows
select 1 offset 1 + 1 rows
select 1 offset -1 rows
select 1 offset - 1 :: int rows
select 1 limit all
select 1 limit 1 order by 1
select int '1', int(5)
select int from pg_class
select between from pg_class
select left from pg_class
select left('abc', 1)
select left 'x'
select numeric(10,2) '1.5'
select numeric(1)
select float(0) '1'
select float(54) '1'
select float(1.5) '1'
select x::float(25)
select interval '1' day to second(3)
select interval (3) '1 day'
select 'x'::character varying(3), 'x'::national character(2)
select 'x'::double precision, 'x'::double
select timestamp with time zone '2000-01-01', time without time zone '00:00'
select foo(1) 'x'
select foo(a => 1) 'x'
select foo(1 order by 1) 'x'
select foo() 'x'
select a[1](2) from pg_class
select pg_catalog.int4 '1'
select a.b.c.d.e from pg_class
select * from a.b.c.d
select * from a[1]
select coalesce from pg_class
select coalesce(1, 2), nullif(1, 2), greatest(1), least(1, 2)
select extract(epoch from now()), extract('year' from now()), extract(year from now())
select position('a' in 'abc'), substring('abc' from 1 for 2), substring('abc' for 2)
select substring('abc' similar 'a' escape '#'), substring('abc', 1)
select trim(both 'x' from 'xax'), trim(leading from 'x'), trim('x')
select overlay('abc' placing 'x' from 2 for 1), overlay('abc', 'x')
select current_date, current_time(2), current_schema, current_schema(), session_user, user
select current_date()
select cast(1 as int), cast(1 as)
select case when true then 1 else 2 end, case 1 when 1 then 2 end
select case end
select array[1,2], array[[1],[2]], array[], array(select 1)
select array(1)
select exists(select 1), exists (1)
select row(1, 2), row(), (1, 2)
select row from pg_class
select 1 = any(array[1]), 1 = all(select 1), 1 like any(array['a'])
select 1 = any(1, 2)
select 1 = any((select 1))
select 1 not in (1, 2), 1 not in (select 1), 1 not between 1 and 2
select 1 between symmetric 2 and 0, 'a' not ilike 'b', 'a' similar to 'b' escape 'c'
select 'a' not similar to 'b'
select x is true, x is not false, x is unknown, x isnull, x notnull from pg_class x
select x is not distinct from x from pg_class x
select now() at time zone 'utc', now() at local
select 'a' collate "C" || 'b'
select - 1, - - 1, -1.5, - 'x', +1, -2147483648
select -x::int from pg_class x
select 1 operator(pg_catalog.+) 2, operator(pg_catalog.-) 1
select $1, $1[1], $1.a
select 'a' ~~ 'b', 'a' !~~ 'b', 'a' @> 'b'
select 1 = (select 1) = 2
select distinct 1, 2
select distinct on (1) 1
select distinct
select all
select all 1
select 1 group by 1 having true
select 1 group by all 1
select 1 group by distinct 1
select 1 order by 1 using <, 2 desc nulls first, 3 nulls last
select 1 order by 1 using
select 1 union all select 2 intersect select 3 except distinct select 4
select 1 union select 2 order by 1 limit 1
select 1 union (select 2 order by 1)
values (1, 2), (3, 4)
values (1), (2) order by 1
values
table pg_class
table only pg_class
select * from only pg_class, only (pg_class), pg_class *
select * from generate_series(1, 3) with ordinality as g(a, b)
select * from lateral (select 1) s, lateral generate_series(1, 2)
select * from pg_class as
select * from pg_class as c(a, b)
select count(*), count(distinct x), count(all x), f(variadic a), f(a, variadic b), f(x := 1, y => 2) from pg_class x
select count(* ) filter (where true)
select f(variadic a, b)
select f(distinct a, variadic b)
select f(order by a)
select f(a order by b desc)
insert into t values (1)
insert into t (a, b) values (1, 2) returning a, b as c
insert into t (a[1], b.c) select 1, 2
insert into t default values
insert into t default
insert into t as x values (1)
insert into t x values (1)
insert into t (select 1)
insert into t ((select 1))
insert into t (values) values (1)
insert into t (values (1))
insert into t
update t set a = 1, b[1] = 2 from u where t.a = u.a returning *
update t as x set a = default
update t x set a = 1
update t set set = 1
update t set a
update only t set a = 1
delete from t using u where t.a = u.a returning *
delete from t x
delete from t set
delete from only t
delete t
create table t (a int, b text not null default 'x', c varchar(10) unique, d numeric(5,2) primary key, e int check (e > 0), f int null, g text collate "C")
create table t (a int default 1 = 2 not null)
create table t (a int not nul)
create table t (a int collate "C" collate "POSIX")
create table t (a int, constraint pk primary key (a), unique (a), check (a > 0), unique nulls not distinct (a))
create table t ()
create table if not exists t (a int)
create table if (a int)
create temp table t (a int)
create local temporary table t (a int)
create global temp table t (a int)
create unlogged table t (a int)
create table t (a int) inherits (u, v)
create table t (a int,)
create table t
create table t (a)
create table t (a int[], b int array[3], c setof int)
create table a.b.c.d (a int)
drop table t
drop table if exists t, u cascade
drop table if
drop table t restrict
drop index concurrently if exists i
drop materialized view v
drop foreign table f
drop text search parser p
drop t
begin
begin work
begin transaction isolation level read committed, read write
begin isolation level serializable read only deferrable
begin not deferrable,
begin isolation level foo
start transaction
start transaction read only
commit
commit work and chain
commit and no chain
end transaction
rollback
rollback to savepoint s
rollback to s
rollback transaction to savepoint s
abort
savepoint s
release savepoint s
release s
release savepoint
prepare transaction 'x'
commit prepared 'x'
rollback prepared 'x'
set search_path to a, b
set search_path = 'a', b, default
set search_path to default
set work_mem = 64
set extra_float_digits = -3
set seq_page_cost = 1.5
set seq_page_cost = -1.5
set x.y = on
set datestyle = iso, mdy
set local work_mem = 1
set session work_mem = 1
set session = 1
set local = 1
set time zone 'utc'
set time zone local
set time zone default
set time zone interval '+1' hour
set time zone interval '+1' day
set time zone 1.5
set time zone utc
set time = 1
set names 'utf8'
set names
set names = 1
set role foo
set role = 1
set session authorization foo
set session authorization default
set session characteristics as transaction isolation level serializable
set transaction read only
set transaction snapshot 'x'
set transaction = 1
set schema 'foo'
set catalog 'foo'
set xml option document
set foo from current
set foo to null
set foo
set foo to
reset all
reset work_mem
reset time zone
reset transaction isolation level
reset session authorization
reset
show all
show work_mem
show time zone
show transaction isolation level
show session authorization
show a.b
show
select 1; select 2
select 1;; select 2;
;
select 1 select 2
select x from pg_class where x = 1 and (y or z) and not w
select * from pg_class where relname like 'pg%' and relkind in ('r', 'v') order by 1 limit 5 offset 2
SELECT 1 AS "x", 2 "y", 3 z
select 1 as
select 1 as select
select 'a' 'b'
select u&'d\0061t\+000061'
select x'1f', b'101', 1.5e3, 0x1f, 1_000
select 1::int::text
select (1)::text
select (1).x
select ((1, 2)).f1
select (select 1)[1]
select (select 1).x
select 1 is not
select 1 is not from pg_class
select 1 is
select 1 isnull from pg_class
select 1 notnull notnull
select a like b escape c from pg_class
select 1 similar from pg_class
select 1 similar to from pg_class
select 1 at time from pg_class
select 1 in (select 1) from pg_class
select 1 in
select 1 = any
select 1 = any(
select 1 = any(select 1
select x < all (select 1) from pg_class x
select 1 and
select not
select -
select ()
select (1, 2) = (1, 2)
select (1,)
select ((1, 2), 3)
select f(1,)
select f(,)
select f(a =>)
select f(*, 1)
select f(distinct)
select f(variadic)
select x.y(1) from pg_class x
select x.*(1) from pg_class x
select x[1:2], x[:2], x[1:], x[:] from pg_class x
select x[1:2:3] from pg_class x
select x[] from pg_class x
select x. from pg_class x
select x.select, x."y" from pg_class x
select 1::
select 1::int[
select 1::int[1
select 1::int array[
select 1::foo.bar.baz(1)
select 1::setof int
select 1::between
select 1::time zone
select 1::timestamp(3) with time zone
select 1::timestamp with
select 1::bit varying(3), 1::bit, 1::bit(2)
select 1::char, 1::char(3), 1::nchar varying
select 1::interval year to month, 1::interval minute to second(2), 1::interval hour to
select 1::interval second(2) to
select interval '1' year to day
select interval
select interval 'x' (3)
select bit '101', char 'x', varchar 'y', national char 'z', nchar 'w'
select n'abc'
select double from pg_class
select double(1)
select time from pg_class
select timestamp from pg_class
select interval from pg_class
select json '{}', json from pg_class
select boolean 'true', boolean from pg_class
select real from pg_class
select float from pg_class
select dec(1) '2'
select char(3)
select char varying from pg_class
select national from pg_class
select case
select case 1
select case when
select case when 1 then
select case when 1 then 2 else
select case when 1 then 2 else 3
select array[1
select array[[1], 2]
select array[1, [2]]
select array
select exists
select exists from pg_class
select row(1
select coalesce()
select nullif(1)
select greatest
select extract(foo from 1), extract(1 from 2)
select extract(year 1)
select position(1 2)
select position(1 + 2 in 3 || 4)
select substring()
select substring(x from)
select substring(x similar y)
select substring(x => 1, y => 2)
select trim()
select trim(from)
select trim(both)
select overlay(x placing y)
select cast(1)
select cast(1 as int
select current_time(
select current_time(1.5)
select collation for (1), collation from pg_class
select treat(1 as int)
select normalize('a'), normalize('a', nfkc), normalize('a', foo)
select system_user, current_catalog, current_role
select default
select 1 from pg_class where default
select a from pg_class order by
select a from pg_class order by a nulls
select a from pg_class order by a nulls first last
select a from pg_class order by a asc desc
select a from pg_class group by
select a from pg_class group
select a from pg_class having
select a from pg_class where
select a from pg_class limit
select a from pg_class offset
select a from pg_class fetch
select a from pg_class fetch first
select a from pg_class fetch first 5
select a from pg_class fetch first 5 rows
select a from pg_class fetch first -5 rows only
select a from pg_class fetch next rows only
select a from pg_class fetch first x rows only
select a from pg_class fetch first x + 1 rows only
select a from pg_class fetch first (x + 1) rows only
select a from pg_class offset 1 row fetch first 1 row only
select a from pg_class fetch first 1 row only offset 1
select a from pg_class limit 1 offset 1 limit 2
select 1 union
select 1 union all
select 1 union select
select 1 intersect distinct select 2
(select 1
(select 1))
((select 1) union (select 2)) order by 1
select * from
select * from ,
select * from pg_class,
select * from pg_class x y
select * from pg_class join
select * from pg_class cross
select * from pg_class natural
select * from pg_class natural left join pg_class b
select * from pg_class full outer join pg_class b using (oid) as j
select * from pg_class join pg_class b using
select * from pg_class join pg_class b using ()
select * from pg_class join pg_class b using (a) as
select * from pg_class join pg_class b on
select * from (pg_class a join pg_class b on true)
select * from ((pg_class a join pg_class b on true))
select * from ((pg_class a join pg_class b on true) j)
select * from ((pg_class a join pg_class b on true) j join pg_class c on true)
select * from (select 1 union select 2) s
select * from ((select 1) union (select 2)) s
select * from ((select 1) order by 1) s
select * from ((select 1) s cross join (select 2) t)
select * from lateral
select * from lateral pg_class
select * from only
select * from only (pg_class
select * from pg_class * x
select * from f() x(a, b)
select * from f(
select * from x.f(1), x.y.f(2)
select * from coalesce(1, 2)
select * from current_date
select * from left(1)
select * from left
select * from int
select * from generate_series(1,2) with
select * from generate_series(1,2) with ordinality
select * from pg_class with
insert
insert into
insert into t values
insert into t values (
insert into t values ()
insert into t select
insert into t (
insert into t ()
insert into t (a
insert into t (a,)
insert into t (a) default values
insert into t returning *
insert into t values (1) returning
update
update t
update t set
update t set a =
update t set a = 1 where
update t set a = 1,
update t set a.b = 1, c[1:2] = 2
delete
delete from
delete from t where
delete from t using
create
create table
create table t (
create table t (a int
create table t (a int,
create table t (a int default)
create table t (a int not)
create table t (a int null null not null)
create table t (a int constraint)
create table t (a int constraint c)
create table t (a int check)
create table t (a int check (a))
create table t (a int unique nulls)
create table t (a int unique nulls distinct)
create table t (a int primary)
create table t (a int collate)
create table t (primary key)
create table t (primary key ())
create table t (constraint c)
create table t (constraint c check (1) no)
create table t (a int not null no inherit, b int check (b > 0) no inherit)
create table t (a int) inherits
create table t (a int) inherits ()
create table t (a int) inherits (b
create table t (a, b)
create table t (a, b int)
create table if not t (a int)
create table if not exists
create temp
create local table t (a int)
create unlogged t (a int)
drop
drop table
drop table t,
drop table if exists
drop table t cascade restrict
drop table a.b.c
drop materialized t
drop text search
drop index concurrently
begin read
begin isolation
begin isolation level
begin isolation level read
begin read only,
begin read only read write
start
commit and
commit and no
rollback to
rollback to savepoint
savepoint
release
prepare transaction
prepare transaction x
commit prepared
set
set local
set session
set x
set x =
set x = ,
set x = 1,
set x = 1 2
set x = -
set x = - 'a'
set x.
set time zone
set time zone interval
set time zone interval '1'
set time zone interval (2) '1'
set schema
set names x
set role
set session authorization
set session characteristics
set transaction
set xml option
set xml option foo
set x from
reset
reset time
reset x.y
show time
show x.
show transaction
