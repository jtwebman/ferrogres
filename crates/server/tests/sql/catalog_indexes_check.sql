-- Run by stock on our folder (and on its own) after catalog_indexes.sql:
-- syscache lookups through the system indexes find our rows.
create extension if not exists amcheck;
with ix as materialized (
    select c.oid from pg_class c
    where c.relkind = 'i' and c.relam = 403
      and c.relnamespace in ('pg_catalog'::regnamespace, 'pg_toast'::regnamespace))
select count(*) > 100 as checked from ix where bt_index_check(oid, true)::text = '';
set search_path = cidx, public;
\d t1
\d t2r
\d+ v1r
\d kid
\d parted
\df plus1
\df body
\dT mood
\dT pair
\dD posint
\ds seq1
\dm mv1
\dp t1
select 'cidx.t1'::regclass, 'cidx.mood'::regtype, 'cidx.plus1(int)'::regprocedure;
select enum_range(null::mood);
select * from v1r order by id;
select name, v from v2 order by 1;
select id, length(big) from t2r order by 1;
-- stock's own DDL on the folder: unique checks see our rows, new OIDs
-- don't collide
create table t1 (x int);
create type mood as enum ('a');
create table t4 (x int primary key);
insert into t4 values (1);
select count(*) from t4;
drop table t1 cascade;
drop schema cidx cascade;
