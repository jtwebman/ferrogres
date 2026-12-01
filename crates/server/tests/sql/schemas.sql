-- P1-78: CREATE/ALTER/DROP SCHEMA and COMMENT ON, compared with stock
-- statement by statement.

-- CREATE SCHEMA
create schema s1;
create schema s1;
create schema if not exists s1;
create schema pg_nope;
create schema if not exists s1 create table t (a int);
select nspname, nspowner::regrole, nspacl from pg_namespace where nspname = 's1';

-- elements, in dependency order
create schema s2
  create view v as select a + 1 as b from t
  create table t (a int, b text default 'x');
insert into s2.t values (1), (2);
select * from s2.v order by 1;
select relname, relkind from pg_class where relnamespace = 's2'::regnamespace order by 1;
create schema s3 create table s4.t (a int);
create schema s3 create table s3.t (a int);
create schema s3b create temp table t (a int);
grant usage on schema s3 to public;
create schema s5 create table t (a int) grant select on t to public;
select relname, relacl from pg_class where relnamespace = 's5'::regnamespace;

-- AUTHORIZATION
create role sch_u1;
create role sch_u2;
create schema authorization sch_u1;
create schema sch_x authorization sch_u1;
select nspname, nspowner::regrole from pg_namespace where nspname in ('sch_u1', 'sch_x') order by 1;
create schema authorization sch_nobody;
create schema if not exists authorization sch_u1;
create schema sch_y authorization current_user;

-- ALTER SCHEMA
alter schema s1 rename to s1r;
alter schema s1 rename to s1r;
alter schema nonesuch rename to nonesuch2;
alter schema s1r rename to s2;
alter schema s1r rename to pg_foo;
alter schema s1r owner to sch_u1;
select nspname, nspowner::regrole from pg_namespace where nspname = 's1r';
alter schema s1r owner to sch_u1;
alter schema s1r owner to nobody_here;

-- permissions
create role sch_plain;
set role sch_plain;
create schema sch_denied;
alter schema s2 rename to s2z;
alter schema s2 owner to sch_plain;
drop schema s2;
reset role;
grant create on database postgres to sch_plain;
set role sch_plain;
create schema sch_ok;
create schema sch_ok2 authorization sch_u1;
alter schema sch_ok rename to sch_ok_r;
alter schema sch_ok_r owner to sch_u1;
alter schema sch_ok_r owner to sch_plain;
drop schema sch_ok_r;
reset role;
revoke create on database postgres from sch_plain;

-- DROP SCHEMA
drop schema nonesuch;
drop schema if exists nonesuch;
drop schema if exists nonesuch, s1r;
drop schema pg_catalog;
drop schema s2;
drop schema s2 restrict;
create table s2.t2 (a int);
create view s2.v2 as select * from s2.t2;
drop schema s2 cascade;
select count(*) from pg_class where relnamespace::regnamespace::text like 's2%';
select count(*) from pg_depend where refclassid = 'pg_namespace'::regclass and refobjid not in (select oid from pg_namespace);
select count(*) from pg_shdepend where classid = 'pg_namespace'::regclass and objid not in (select oid from pg_namespace);
drop schema s5, s3, sch_x, sch_u1, s1r cascade;
create schema d1 create table t (a int) create view v as select * from t;
create type d1.ty as enum ('a');
create function d1.f(int) returns int language sql as 'select $1';
create table public.dep (a d1.ty);
drop schema d1;
drop schema d1 cascade;
drop table public.dep;
drop schema d1 cascade;
drop schema if exists d1;
begin;
create schema in_xact create table t (a int);
insert into in_xact.t values (1);
select * from in_xact.t;
rollback;
select * from in_xact.t;
begin;
create schema in_xact2;
drop schema in_xact2;
commit;
select nspname from pg_namespace where nspname like 'in_xact%';

-- search path with a new schema
set search_path = '';
create schema sp_x create table t (a int) create view v as select * from t;
select * from sp_x.v;
show search_path;
reset search_path;
drop schema sp_x cascade;

-- COMMENT ON
create schema c1;
comment on schema c1 is 'a schema';
select nspname, obj_description(oid, 'pg_namespace') from pg_namespace where nspname = 'c1';
select objoid::regnamespace, classoid::regclass, objsubid, description from pg_description where objoid = 'c1'::regnamespace;
comment on schema c1 is null;
select count(*) from pg_description where objoid = 'c1'::regnamespace;
comment on schema c1 is '';
comment on schema nonesuch is 'x';
create table c1.t (a int not null, b text);
create view c1.v as select * from c1.t;
comment on table c1.t is 'a table';
comment on column c1.t.a is 'a column';
comment on column c1.t.b is 'b column';
comment on view c1.v is 'a view';
comment on column c1.v.a is 'view column';
comment on table c1.v is 'x';
comment on view c1.t is 'x';
comment on column c1.t.zz is 'x';
comment on column c1.nonesuch.a is 'x';
comment on table nonesuch is 'x';
comment on table c1.t is 'a table again';
select objoid::regclass, classoid::regclass, objsubid, description from pg_description where objoid in ('c1.t'::regclass, 'c1.v'::regclass) order by 1, 3;
select obj_description('c1.t'::regclass, 'pg_class'), col_description('c1.t'::regclass, 1), col_description('c1.t'::regclass, 2), col_description('c1.t'::regclass, 3);
select obj_description('c1.t'::regclass), obj_description(0, 'pg_class');
comment on column c1.t.a is null;
select count(*) from pg_description where objoid = 'c1.t'::regclass and objsubid > 0;
create type c1.ty as enum ('a', 'b');
comment on type c1.ty is 'enum type';
comment on domain c1.ty is 'x';
comment on type c1.nonesuch is 'x';
create function c1.f(int, text) returns int language sql as 'select 1';
create procedure c1.p(int) language sql as 'select 1';
comment on function c1.f(int, text) is 'a function';
comment on function c1.f is 'a function, no args';
comment on procedure c1.p(int) is 'a procedure';
comment on routine c1.p(int) is 'a routine';
comment on function c1.p(int) is 'x';
comment on procedure c1.f(int, text) is 'x';
comment on function c1.nonesuch(int) is 'x';
comment on aggregate c1.f(int, text) is 'x';
comment on aggregate pg_catalog.count(*) is 'x';
comment on operator + (int, int) is 'x';
comment on operator pg_catalog.+ (int4, int4) is 'x';
comment on operator ### (int, int) is 'x';
comment on cast (int as text) is 'x';
comment on cast (int as bool) is 'x';
comment on cast (text as bool) is 'x';
comment on language plpgsql is 'x';
comment on language nonesuch is 'x';
select classoid::regclass, objsubid, description from pg_description where objoid in ('c1.ty'::regtype, (select oid from pg_proc where proname = 'f'), (select oid from pg_proc where proname = 'p')) order by 1, 3;
select obj_description('c1.ty'::regtype, 'pg_type'), obj_description((select oid from pg_proc where proname = 'f'), 'pg_proc');
comment on table c1.t is 'to be dropped with the table';
comment on constraint t_a_not_null on c1.t is 'table constraint';
comment on constraint t_a_not_null on c1.nonesuch is 'x';
comment on constraint nonesuch on c1.t is 'x';
select count(*) from pg_description where objoid in (select oid from pg_constraint where conname = 't_a_not_null');
drop table c1.t cascade;
select count(*) from pg_description where objoid = 'c1.t'::regclass;
select count(*) from pg_description where classoid = 'pg_constraint'::regclass and description = 'table constraint';
drop function c1.f(int, text);
drop type c1.ty;
select count(*) from pg_description d where classoid = 'pg_type'::regclass and not exists (select 1 from pg_type where oid = d.objoid);
select count(*) from pg_description d where classoid = 'pg_proc'::regclass and not exists (select 1 from pg_proc where oid = d.objoid);
drop schema c1 cascade;
select count(*) from pg_description d where classoid in ('pg_class'::regclass, 'pg_type'::regclass, 'pg_proc'::regclass, 'pg_namespace'::regclass, 'pg_constraint'::regclass)
  and objoid > 16384 and not exists (select 1 from pg_class where oid = d.objoid) and not exists (select 1 from pg_type where oid = d.objoid) and not exists (select 1 from pg_proc where oid = d.objoid) and not exists (select 1 from pg_namespace where oid = d.objoid) and not exists (select 1 from pg_constraint where oid = d.objoid);

-- shared objects
comment on role sch_u2 is 'a role';
select rolname, shobj_description(oid, 'pg_authid') from pg_roles where rolname = 'sch_u2';
select classoid::regclass, description from pg_shdescription where objoid = 'sch_u2'::regrole;
comment on role nonesuch is 'x';
comment on role postgres is 'the superuser';
comment on database postgres is 'the db';
select datname, shobj_description(oid, 'pg_database') from pg_database where datname = 'postgres';
comment on database nonesuch is 'x';
comment on tablespace pg_default is 'the default';
comment on tablespace nonesuch is 'x';
select spcname, shobj_description(oid, 'pg_tablespace') from pg_tablespace where spcname = 'pg_default';
comment on role sch_u2 is null;
comment on database postgres is null;
comment on tablespace pg_default is null;
select count(*) from pg_shdescription where objoid > 16384 or description like 'the %';
set role sch_plain;
comment on role sch_u2 is 'x';
comment on role postgres is 'x';
comment on database postgres is 'x';
comment on tablespace pg_default is 'x';
comment on schema public is 'x';
reset role;
create role sch_cr createrole;
set role sch_cr;
comment on role sch_u2 is 'x';
reset role;
grant sch_u2 to sch_cr with admin option;
set role sch_cr;
comment on role sch_u2 is 'by admin';
reset role;
select shobj_description('sch_u2'::regrole, 'pg_authid');
create table pub_t (a int);
set role sch_plain;
comment on table pub_t is 'x';
comment on column pub_t.a is 'x';
reset role;
drop table pub_t;
drop role sch_cr, sch_plain, sch_u1, sch_u2;
select count(*) from pg_shdescription where objoid > 16384;
