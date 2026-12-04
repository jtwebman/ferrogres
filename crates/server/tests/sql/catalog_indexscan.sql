-- P1-205: index scans on system catalogs. Plans (stock's initdb stats,
-- before any DDL, so costs too) and results, which must equal a seq scan's:
-- HOT chains from initdb, DDL in the same transaction, rollback,
-- savepoints, shared catalogs, direct catalog DML, REINDEX, VACUUM FULL.
explain select * from pg_proc where proname = 'abs';
explain select * from pg_type where typname = 'int4';
explain select oid from pg_class where relname = 'pg_proc';
explain select * from pg_depend where refobjid = 1259;
explain select oid::regclass from pg_class where oid in (1259, 1255, 1247) order by 1;
explain select count(*) from pg_attribute a join pg_class c on c.oid = a.attrelid
  where c.relkind = 'r';
explain select * from pg_class c join pg_namespace n on n.oid = c.relnamespace
  where c.relname like 'pg_c%';
-- regex / LIKE prefixes on name columns: text bounds, default collation
explain (costs off) select * from pg_proc where proname ~ '^abc';
explain (costs off) select * from pg_proc where proname ~ '^abc$';
explain (costs off) select * from pg_proc where proname ~ '^(abc)(def)';
explain (costs off) select * from pg_proc where proname ~ '^(abc)?d';
explain (costs off) select proname from pg_proc where proname like 'int4p%';
select proname from pg_proc where proname like 'int4p%' order by 1;
explain (costs off) select proname from pg_proc where proname ~ '^int4p' collate "C";
select proname from pg_proc where proname ~ '^int4p' collate "C" order by 1;
explain (costs off) select relname from pg_class where relname ~ '^pg_class$' collate "POSIX";
explain (costs off) select relname from pg_class where relname like 'pg\_class' collate "POSIX";
select relname from pg_class where relname like 'pg\_class' collate "POSIX";
explain (costs off) select relname from pg_class where relname ilike 'pg_cl%';
explain (costs off) select proname from pg_proc where proname >= 'int4' and proname < 'int5';
explain (costs off) select proname from pg_proc where proname = 'int4pl'::text;
explain (costs off) select proname from pg_proc where proname::text = 'int4pl';
-- a domain over name, pulled up from a subquery
explain (costs off)
select tname, attname from (
select relname::information_schema.sql_identifier as tname, * from
  (select * from pg_class c) ss1) ss2
  right join pg_attribute a on a.attrelid = ss2.oid
where tname = 'pg_class' and attnum = 1;
select tname, attname from (
select relname::information_schema.sql_identifier as tname, * from
  (select * from pg_class c) ss1) ss2
  right join pg_attribute a on a.attrelid = ss2.oid
where tname = 'pg_class' and attnum = 1;
-- rows updated by initdb are HOT chains: index scans follow them
explain (costs off) select relname from pg_class
  where relname in ('pg_proc', 'pg_class', 'pg_attribute', 'pg_type');
select relname, relnamespace from pg_class
  where relname in ('pg_proc', 'pg_class', 'pg_attribute', 'pg_type') order by 1;
select relname, relnamespace from pg_class where relname = 'pg_type';
set enable_bitmapscan = off;
select relname, relnamespace from pg_class
  where relname in ('pg_proc', 'pg_class', 'pg_attribute', 'pg_type') order by 1;
reset enable_bitmapscan;
-- from here on, every catalog lookup that can use an index does
set enable_seqscan = off;
explain (costs off) select rolname from pg_authid where rolname = 'cix_role';
explain (costs off) select datname from pg_database where datname = 'postgres';
explain (costs off) select description from pg_description
  where objoid = 1259 and classoid = 1259;
select count(*) from pg_class where relname like 'pg_%';
select count(*) from pg_attribute where attrelid = 'pg_class'::regclass and attnum > 0;
-- DDL in the same transaction, savepoints, rollback
begin;
create table cix_t (a int, b text);
select relname, relkind from pg_class where relname = 'cix_t';
select attname, attnum from pg_attribute
  where attrelid = (select oid from pg_class where relname = 'cix_t') and attnum > 0
  order by attnum;
alter table cix_t rename to cix_t2;
select relname from pg_class where relname = 'cix_t';
select relname from pg_class where relname = 'cix_t2';
savepoint s;
alter table cix_t2 rename to cix_t3;
select relname from pg_class where relname in ('cix_t2', 'cix_t3');
rollback to s;
select relname from pg_class where relname in ('cix_t2', 'cix_t3');
rollback;
select relname from pg_class where relname in ('cix_t', 'cix_t2', 'cix_t3');
create table cix_t (a int, b text);
alter table cix_t add column c int;
alter table cix_t rename column b to bb;
select attname, attnum from pg_attribute
  where attrelid = 'cix_t'::regclass and attnum > 0 order by attnum;
-- direct DML on a catalog, COPY into one
comment on table cix_t is 'one';
comment on table cix_t is 'two';
select description from pg_description
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
update pg_description set description = 'three'
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
select description from pg_description
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
delete from pg_description
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
select description from pg_description
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
insert into pg_description values ('cix_t'::regclass, 'pg_class'::regclass, 0, 'four');
select description from pg_description
  where objoid = 'cix_t'::regclass and classoid = 'pg_class'::regclass;
copy pg_description from stdin;
1	1259	5	five
\.
select description from pg_description where objoid = 1 and classoid = 1259;
delete from pg_description where objoid = 1 and classoid = 1259;
-- shared catalogs
create role cix_role;
select rolname from pg_authid where rolname = 'cix_role';
alter role cix_role rename to cix_role2;
select rolname from pg_authid where rolname in ('cix_role', 'cix_role2');
begin;
drop role cix_role2;
select rolname from pg_authid where rolname in ('cix_role', 'cix_role2');
rollback;
select rolname from pg_authid where rolname in ('cix_role', 'cix_role2');
drop role cix_role2;
select rolname from pg_authid where rolname in ('cix_role', 'cix_role2');
create database cix_db;
select datname from pg_database where datname = 'cix_db';
drop database cix_db;
select datname from pg_database where datname = 'cix_db';
-- in-place updates, functions
vacuum cix_t;
analyze cix_t;
select relname, relpages, reltuples from pg_class where relname = 'cix_t';
create function cix_f(int) returns int language sql as 'select $1';
select proname, pronargs from pg_proc where proname = 'cix_f';
create or replace function cix_f(int) returns int language sql as 'select $1 + 1';
select proname, prosrc from pg_proc where proname = 'cix_f';
drop function cix_f(int);
select proname from pg_proc where proname = 'cix_f';
-- rebuilt catalog indexes and heaps
create table cix_a (a int);
begin;
reindex table pg_class;
select relname from pg_class where relname = 'cix_a';
create table cix_b (a int);
select relname from pg_class where relname in ('cix_a', 'cix_b');
rollback;
select relname from pg_class where relname in ('cix_a', 'cix_b');
reindex index pg_class_relname_nsp_index;
create table cix_b (a int);
select relname from pg_class where relname in ('cix_a', 'cix_b');
comment on table cix_a is 'x';
vacuum full pg_description;
select description from pg_description where objoid = 'cix_a'::regclass;
comment on table cix_b is 'y';
select description from pg_description
  where objoid in ('cix_a'::regclass, 'cix_b'::regclass) order by 1;
cluster pg_description using pg_description_o_c_o_index;
select description from pg_description
  where objoid in ('cix_a'::regclass, 'cix_b'::regclass) order by 1;
vacuum full pg_class;
select relname from pg_class where relname in ('cix_a', 'cix_b');
drop table cix_a, cix_b, cix_t;
select relname from pg_class where relname in ('cix_a', 'cix_b', 'cix_t');
reset enable_seqscan;
