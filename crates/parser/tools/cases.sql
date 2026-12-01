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
create table t (constraint c check (1) no)
drop materialized t
ALTER TABLE t ALTER COLUMN
INSERT INTO t VALUES (1) ON
CREATE MATERIALIZED VIEW v AS SELECT 1 WITH and DATA
CREATE constraint dropfk (a int REFERENCES droppk)
ALTER TABLE t DROP COLUMN
CREATE TABLE t (id int UNIQUE using NULL)
create temp table p1 partition of p for values in (1) on
alter domain dom drop key c restrict
COMMENT ON CONSTRAINT c ON DOMAIN IS 'x'
alter table t drop column , add column id int
create constraint d_fail as anyelement
INSERT INTO r1 VALUES (10) on (20)
DROP CAST IF
create or replace temp view v1 with security_barrier = true) as select 1
CREATE PUBLICATION p FOR TABLE t (a), t2 WITH publish = 'insert')
ALTER TYPE planets ADD VALUE IF EXISTS 'mercury'
explain ( values off) select 1
create schema s1 create table abc ( int)
ALTER TABLE t ADD FOREIGN KEY (a, b) REFERENCES pk ON primary SET DEFAULT
CREATE TABLE t (a int) PARTITION BY RANGEa)
CREATE USER MAPPING regress_addr_user SERVER "integer"
CREATE USER MAPPING ; public SERVER s6
select first_value(id) over w from t window w as (order by f range between ::interval following and 'infinity'::interval following)
GRANT SELECT ON t TO GROUP
DROP USER MAPPING IF
GRANT USAGE ON FOREIGN = test_server TO u
GRANT USAGE ON FOREIGN
set constraints .fkey deferred
drop procedure ptest10int, int, int)
SELECT JSON_OBJECT(1: 1, '1': NULL NULL
SELECT NULL::jd5 IS JSON WITH as KEYS
CREATE STATISTICS s (dependencies) ON is , b FROM t
CREATE UNIQUE INDEX i ON t (id1, is )
PREPARE TRANSACTION (
ALTER FOREIGN DATA WRAPPER test_fdw NO
create trigger aaa after insert on t for each row execute procedure trigger_notice(, 1)
create table t (a timestamp) partition by range ( is )
SELECT x, sum(x) over w FROM t WINDOW w AS (ORDER BY x groups between preceding and 1 following)
CREATE PUBLICATION testpub4 FOR ONLY t
UPDATE t SET a = 1 RETURNING with
WITH RECURSIVE (n) AS (VALUES (1)) SELECT 1
ALTER TEXT SEARCH CONFIGURATION c DROP MAPPING IF FOR a, b
SELECT xmlelement(name foo, xmlattributes and 'x' as funny)
SELECT * FROM XMLTABLE (ROW () PASSING null COLUMNS v1 timestamp __pg__is_not_null
alter operator family .ctype_hash_ops using hash set schema alter2
ALTER DATABASE d OWNER regress_datdba_after
ANALYZE (nonexistent-arg) does_not_exist
COPY y TO stdout WITH CSV FORCE QUOTE col2 ESCAPE E'\\'
with ordinality as (select 1 as x) select * from ordinality
select (1, 2) overlaps (3, 4)
select (1, 2, 3) overlaps (3, 4)
select (1, 2) overlaps (3)
select 1 is json with unique keys is null
select x is not document, x is nfc normalized, x is not normalized
select unique (select 1)
create table t (a int generated by default as (1))
create table t (a int, check (a > 0) deferrable)
create table t (a int, unique (a) not valid)
alter table t alter constraint c not valid
create function f() returns int language sql begin atomic select 1; end
create function f() returns int language sql begin atomic select 1; begin; end
create procedure p() returns int language sql
create function f(out a int) returns table (b int) language sql as 'x'
select sum(x) within group (order by y) filter (where z) from t
select count(distinct x) within group (order by y) from t
select rank() over (rows unbounded following) from t
select rank() over (rows between current row and 1 preceding) from t
select rank() over (rows between unbounded preceding and unbounded preceding) from t
select rank() over (rows 1 following) from t
select * from t for update of t skip locked fetch first 1 rows with ties
create or replace constraint trigger t after insert on x for each row execute function f()
create constraint trigger t after insert on x not valid for each row execute function f()
create trigger t after insert or insert on x execute function f()
CREATE ASSERTION a CHECK (1)
create aggregate a (int order by variadic int) (sfunc = f, stype = int)
create aggregate a (variadic int order by int) (sfunc = f, stype = int)
create aggregate a (out int) (sfunc = f, stype = int)
create table t partition of p for values with (modulus 1, modulus 2)
create table t partition of p for values with (modulus 1)
create table t partition of p for values with (remainder 1)
create table t partition of p for values with (x 1)
create role public
create role none
create role current_user
create role r unknownoption
create user u unencrypted password 'x'
alter table t alter column 0 set statistics 1
alter table t alter column x set restart
alter table t alter column x set owned by y
select 1 from t tablesample bernoulli (1) repeatable (2)
select * from rows from (f() as (a int), g()) with ordinality as x (a, b)
select * from f() as (a int, b text)
select * from f() as x (a, b)
insert into t overriding system value select 1
insert into t (a) overriding user value values (1)
update t set (a, b) = (select 1, 2) where current of c
merge into t using s on t.a = s.a when matched and x then update set a = 1 when not matched then insert values (1) returning *
merge into t using s on true when not matched by source then delete when not matched by target then do nothing
merge into t using s on true when matched then insert values (1)
select json_object('a' value 1 absent on null with unique keys returning text)
select json_array(select 1 format json returning jsonb)
select json_query(j, '$' returning text with conditional wrapper keep quotes on scalar string null on empty error on error)
select json_value(j, '$' passing 1 as x default 0 on empty)
select json_exists(j, '$' true on error)
select * from json_table(j, '$' as p columns (a int path '$.a', nested path '$.b' as q columns (c int), d for ordinality, e text exists))
select * from json_table(j, 1 columns (a int))
select xmlserialize(document x as text indent), xmlparse(content x preserve whitespace)
select xmlroot(x, version no value, standalone yes)
select * from xmltable(xmlnamespaces('x' as a, default 'y'), '/' passing x by ref columns a int path 'a' default 1 not null, b for ordinality)
select * from xmltable('/' passing x columns a int path 'a' path 'b')
copy t from program stdin
copy t to stdout where a > 1
copy (select 1) to program stdout
create extension e from x
create index on t using gist (a opclass (x = 1) desc nulls last) include (b) with (fillfactor = 1) where a > 0
create view v with (check_option = local) as select 1 with local check option
create recursive view v (a) as select 1 with check option
alter table t add column if not exists a int, drop column if exists b cascade, alter a type int using a::int
grant all privileges (a) on t to public with grant option granted by current_user
revoke admin option for r from s cascade
alter default privileges in schema s for role r grant select on tables to public
explain (analyze, format json) select 1
vacuum (verbose, analyze) t (a), u
cluster verbose i on t
reindex (verbose) table concurrently t
fetch backward 2 from c
move last in c
declare c binary scroll cursor with hold for select 1
lock table t in share row exclusive mode nowait
