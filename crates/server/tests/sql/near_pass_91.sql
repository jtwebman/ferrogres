-- P1-145: small gaps found by the 91/243 regression run.
-- type I/O functions called by name, oidvector comparison and hashing
select int4in(int4out(5)), textin(textout('a')), numeric_in(numeric_out(1.5), 0::oid, -1);
select tsvectorin(tsvectorout($$'\\as' ab\c ab\\c AB\\\c ab\\\\c$$::tsvector));
select oidvectoreq('1 2'::oidvector, '1 2'), oidvectorne('1 2'::oidvector, '1 3'),
       oidvectorlt('1'::oidvector, '1 2'), oidvectorge('1 3'::oidvector, '1 2'),
       hashoidvector('1 2'::oidvector) = hashoidvector('1 2'::oidvector),
       hashoidvectorextended('1 2'::oidvector, 0) = hashoidvectorextended('1 2'::oidvector, 1);
select p1.oid is null from pg_proc p1 join pg_proc p2 on p1.proargtypes = p2.proargtypes and p1.oid < p2.oid and p1.proname = 'nonesuch';
-- a type with built-in I/O functions, in casts
create type np91_ct;
create function np91_ct_in(cstring) returns np91_ct as 'textin' language internal strict immutable;
create function np91_ct_out(np91_ct) returns cstring as 'textout' language internal strict immutable;
create type np91_ct (internallength = variable, input = np91_ct_in, output = np91_ct_out, alignment = int4);
create cast (int4 as np91_ct) with inout;
select 1234::int4::np91_ct;
select 'abc'::np91_ct;
drop type np91_ct cascade;
-- function scans count in estimate_num_groups
explain (costs off) select distinct (i || '/' || j)::pg_lsn f
  from generate_series(1, 10) i, generate_series(1, 10) j, generate_series(1, 5) k
  where i <= 10 and j > 0 and j <= 10 order by f;
-- publication object addresses
create table np91_pt(id int primary key);
create publication np91_pub for table np91_pt;
create publication np91_pub_ex for all tables except table np91_pt;
select pg_describe_object('pg_publication_rel'::regclass, pr.oid, 0)
  from pg_publication_rel pr join pg_publication p on p.oid = pr.prpubid where p.pubname = 'np91_pub_ex';
select (pg_identify_object('pg_publication_rel'::regclass, pr.oid, 0)).*
  from pg_publication_rel pr join pg_publication p on p.oid = pr.prpubid where p.pubname = 'np91_pub_ex';
select (pg_identify_object('pg_publication'::regclass, oid, 0)).* from pg_publication where pubname = 'np91_pub';
select pg_get_object_address('publication excluded relation', '{public, np91_pt}', '{np91_pub}');
select pg_get_object_address('publication relation', '{public, np91_pt}', '{np91_pub_ex}');
select pg_get_object_address('publication excluded relation', '{public, np91_pt}', '{nonesuch}');
select pg_get_object_address('publication relation', '{public, np91_pt}', '{np91_pub}') is not null;
drop publication np91_pub;
drop publication np91_pub_ex;
drop table np91_pt;
-- rtree is gist; WITH (oids)
create table np91_g(c3 point);
create index on np91_g using rtree(c3);
create temp table np91_oid1() with (oids = false);
create table np91_oid2() with (oids = true);
create table np91_oid3() with (oids);
create table np91_nn (col integer not null, constraint np91_nn_col_not_null check (col is not null));
select conname, contype from pg_constraint where conrelid = 'np91_nn'::regclass order by conname;
drop table np91_nn;
drop table np91_g;
-- REASSIGN OWNED moves database owners
create role np91_before createdb;
create role np91_after;
create database np91_db owner np91_before;
grant np91_after to np91_before;
reassign owned by np91_before to np91_after;
select datdba::regrole from pg_database where datname = 'np91_db';
drop database np91_db;
reassign owned by np91_before to np91_after;
drop owned by np91_before;
drop role np91_before;
drop role np91_after;
-- DROP NOT NULL under a replica identity index
create table np91_ri(id int not null, b int);
create unique index np91_ri_idx on np91_ri(id);
alter table np91_ri replica identity using index np91_ri_idx;
alter table np91_ri alter column id drop not null;
alter table np91_ri replica identity full;
alter table np91_ri alter column id drop not null;
drop table np91_ri;
-- INSERT: DEFAULT position in errors; failing-row detail honors column privileges
create table np91_ins(col1 int, col2 int not null, col3 text default 'testing');
insert into np91_ins (col1) values (DEFAULT, DEFAULT);
create table np91_part(a int, b text) partition by list (a);
create table np91_part1 partition of np91_part for values in (1);
create role np91_cd;
grant insert on np91_part to np91_cd;
revoke select on np91_part from np91_cd;
set role np91_cd;
insert into np91_part values (2, 'hi there');
reset role;
drop table np91_part, np91_ins;
drop role np91_cd;
-- cursors opened in procedural code don't survive a rolled-back transaction
begin;
do $$ declare r refcursor := 'np91_c'; begin open r for select 1; end $$;
rollback;
begin;
do $$ declare r refcursor := 'np91_c'; x int; begin open r for select 1; fetch r into x; raise notice 'fetched %', x; end $$;
rollback;
-- SELECT FOR UPDATE is not allowed in a non-volatile function
create table np91_cur(a int);
create function np91_ro_open() returns int language plpgsql stable as
  $$ declare r refcursor := 'np91_c2'; begin open r for select * from np91_cur for update; return 1; end $$;
select np91_ro_open();
create function np91_ro_sql() returns int language sql stable as $$ select a from np91_cur for share $$;
select np91_ro_sql();
drop function np91_ro_open();
drop function np91_ro_sql();
drop table np91_cur;
-- currtid2
create table np91_tid(a int);
select currtid2('np91_tid'::text, '(0,1)'::tid);
insert into np91_tid values (1);
select currtid2('np91_tid'::text, '(0,1)'::tid);
create index np91_tid_ind on np91_tid(a);
select currtid2('np91_tid_ind'::text, '(0,1)'::tid);
create view np91_tid_v1 as select a from np91_tid;
select currtid2('np91_tid_v1'::text, '(0,1)'::tid);
create view np91_tid_v2 as select ctid, a from np91_tid;
select currtid2('np91_tid_v2'::text, '(0,1)'::tid);
create view np91_tid_v3 as select 1 as ctid, 2 as a;
select currtid2('np91_tid_v3'::text, '(0,1)'::tid);
drop table np91_tid cascade;
-- extended hashes of ranges, multiranges, records; non-hashable element types
select hash_range(v)::bit(32) = hash_range_extended(v, 0)::bit(32),
       hash_range(v)::bit(32) = hash_range_extended(v, 1)::bit(32)
  from (values (int4range(10, 20)), ('empty'::int4range), (int4range(null, 5))) x(v);
select hash_multirange(v)::bit(32) = hash_multirange_extended(v, 0)::bit(32),
       hash_multirange(v)::bit(32) = hash_multirange_extended(v, 1)::bit(32)
  from (values ('{[1,5),[7,9)}'::int4multirange)) x(v);
create type np91_h as (a int, b text);
select hash_record(v)::bit(32) = hash_record_extended(v, 0)::bit(32) from (values (row(1, 'aaa')::np91_h)) x(v);
select hash_record(row(1, 'aaa')::np91_h);
select hash_array('{101}'::varbit[]);
select hash_array_extended('{101}'::varbit[], 0);
drop type np91_h;
-- COPY (DML) with rules
create table np91_cp(id serial, t text default 'a');
create rule np91_r as on insert to np91_cp do instead nothing;
copy (insert into np91_cp default values) to stdout;
drop rule np91_r on np91_cp;
create rule np91_r as on insert to np91_cp do also delete from np91_cp;
copy (insert into np91_cp default values) to stdout;
drop rule np91_r on np91_cp;
create rule np91_r as on insert to np91_cp where new.t <> 'f' do instead delete from np91_cp;
copy (insert into np91_cp default values) to stdout;
drop rule np91_r on np91_cp;
create rule np91_r as on update to np91_cp do instead (delete from np91_cp; delete from np91_cp);
copy (update np91_cp set t = 'f') to stdout;
drop rule np91_r on np91_cp;
drop table np91_cp;

-- a generic plan is replanned when search_path changes (plancache.c
-- SearchPathMatchesCurrentEnvironment); no other DDL in between
create schema pc_s1 create table pc_abc (f1 int);
create schema pc_s2 create table pc_abc (f1 int);
insert into pc_s1.pc_abc values (123);
insert into pc_s2.pc_abc values (456);
set search_path = pc_s1;
prepare pc_p1 as select f1 from pc_abc;
execute pc_p1;
set search_path = pc_s2;
execute pc_p1;
reset search_path;
deallocate pc_p1;
drop schema pc_s1, pc_s2 cascade;
