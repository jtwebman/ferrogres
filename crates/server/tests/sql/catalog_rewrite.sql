-- P1-119: VACUUM FULL / CLUSTER of system catalogs: mapped ones (pg_class,
-- pg_attribute, pg_proc, pg_type, shared pg_database) move to new files
-- through pg_filenode.map, non-mapped ones (pg_description, pg_am)
-- through pg_class.relfilenode; TOAST tables are swapped by content.
create table before_t (a int, b text);
insert into before_t values (1, 'one'), (2, (select string_agg(md5(g::text), '') from generate_series(1, 200) g));
comment on table before_t is 'made before';
create function f_before() returns text language sql
  as $$ select 'body ' || repeat('of a long function ', 200) $$;
VACUUM FULL pg_class;
VACUUM FULL pg_database;
VACUUM FULL pg_attribute;
CLUSTER pg_class USING pg_class_oid_index;
VACUUM FULL pg_description;
VACUUM FULL pg_proc;
VACUUM FULL pg_type;
VACUUM FULL pg_am;
CLUSTER pg_toast.pg_toast_2609 USING pg_toast_2609_index;
-- still mapped
select relname, relfilenode from pg_class
  where relname in ('pg_class', 'pg_attribute', 'pg_database', 'pg_class_oid_index') order by 1;
select relname from pg_class
  where relname in ('pg_description', 'pg_am') and relfilenode <> oid order by 1;
-- the same session goes on
create table after_t (a int primary key, b text);
insert into after_t select g, 'v' || g from generate_series(1, 100) g;
comment on table after_t is 'made after';
create function f_after() returns int language sql as 'select 42';
alter table after_t add column c int default 7;
select count(*), sum(a), sum(c) from after_t;
select a, length(b) from before_t order by a;
select f_before() = 'body ' || repeat('of a long function ', 200), f_after();
select obj_description('before_t'::regclass, 'pg_class'), obj_description('after_t'::regclass, 'pg_class');
select datname from pg_database where datname in ('postgres', 'template1') order by 1;
-- inside a transaction block: the transaction sees the new files at once,
-- a rollback forgets them
begin;
cluster pg_class using pg_class_oid_index;
cluster pg_proc using pg_proc_oid_index;
create table in_xact (a text);
insert into in_xact select string_agg(md5(g::text), '') from generate_series(1, 300) g;
select length(a) from in_xact;
select relname from pg_class where relname = 'in_xact';
select f_before() = 'body ' || repeat('of a long function ', 200);
rollback;
select relname from pg_class where relname = 'in_xact';
select f_before() = 'body ' || repeat('of a long function ', 200);
begin;
savepoint s;
cluster pg_class using pg_class_oid_index;
rollback;
\i catalog_rewrite_check.sql
-- a new session
\c postgres
\i catalog_rewrite_check.sql
