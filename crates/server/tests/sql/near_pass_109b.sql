-- P1-152: small gaps found by the 109/243 regression run.
-- INSERT claims its command id even when it writes no rows
create temp table np152_c (foobar int);
begin;
insert into np152_c select 1 limit 0;
insert into np152_c select 1 limit 0;
insert into np152_c select 1 limit 0;
insert into np152_c values (1);
insert into np152_c values (2);
select ctid, cmin, * from np152_c;
rollback;
-- DECLARE CURSOR in a SQL function reads the function's parameters
create table np152_t (s text);
insert into np152_t values ('ABC'), ('ABD'), ('XYZ');
begin;
create function np152_dc(text) returns void as 'declare c cursor for select s from np152_t where s like $1 order by s;' language sql;
select np152_dc('AB%');
fetch all from c;
rollback;
-- a FOR UPDATE cursor skips rows the transaction updated after DECLARE
begin;
create temp table np152_cur (a int);
insert into np152_cur values (1);
declare c1 no scroll cursor for select * from np152_cur for update;
update np152_cur set a = 2;
fetch all from c1;
commit;
-- WHERE CURRENT OF on the locked table of a join cursor
begin;
create temp table np152_u (f1 int, f2 text);
insert into np152_u values (13, 'three'), (18, 'one');
declare c2 cursor for select * from np152_u a, np152_u b where a.f1 = b.f1 + 5 for share of a;
fetch 1 from c2;
update np152_u set f1 = f1 + 10 where current of c2;
select * from np152_u order by f1;
rollback;
-- satisfies_hash_partition: VARIADIC arrays, argument counts and types
create table np152_h (a int, b text) partition by hash (a, b);
select satisfies_hash_partition('np152_h'::regclass, 4, 0, variadic null::int[]);
select satisfies_hash_partition('np152_h'::regclass, 4, 0, null::int, null::text, null::json);
select satisfies_hash_partition('np152_h'::regclass, 3, 1, null::int);
select satisfies_hash_partition('np152_h'::regclass, 2, 1, null::int, null::int);
select satisfies_hash_partition('np152_h'::regclass, 2, 1, variadic array[1, 2]);
select satisfies_hash_partition('np152_h'::regclass, 4, 0, 0, ''::text);
drop table np152_h;
-- COMPRESSION in CREATE TABLE
create table np152_cm (f1 text compression pglz, f2 text);
select attname, attcompression from pg_attribute where attrelid = 'np152_cm'::regclass and attnum > 0 order by attnum;
create table np152_cm2 (f1 int compression pglz);
create table np152_cm3 (f1 text compression nonesuch);
drop table np152_cm;
-- generated columns: EXECUTE on the generation function, NEW.col in rules
create role np152_r;
create function np152_gf(a int) returns int as 'select a * 3' immutable language sql;
revoke all on function np152_gf(int) from public;
create table np152_g (a int primary key, b int, c int generated always as (np152_gf(b)) stored);
insert into np152_g values (1, 10);
grant select (a, c), insert on np152_g to np152_r;
set role np152_r;
select a, c from np152_g;
insert into np152_g values (3, 30);
reset role;
create table np152_gr (a int, b int generated always as (a * 2) stored);
create table np152_grl (op text, old_b int, new_b int);
create rule np152_gr_upd as on update to np152_gr do also insert into np152_grl values ('UPD', old.b, new.b);
create rule np152_gr_ins as on insert to np152_gr do also insert into np152_grl values ('INS', null, new.b);
insert into np152_gr (a) values (1);
update np152_gr set a = 10;
select * from np152_grl order by op desc;
create table np152_g1 (a int generated always as (123) stored);
create table np152_g2 (b text) partition by range ((('(1)'::np152_g1).a + length(b)));
alter table np152_g1 alter column a type bigint;
alter table np152_g1 alter column a set expression as (124);
create table np152_g3 (a int generated always as (123));
create table np152_g4 (b text) partition by range ((('(1)'::np152_g3).a + length(b)));
alter table np152_g3 alter column a type bigint;
alter table np152_g3 alter column a set expression as (124);
drop table np152_g4, np152_g3, np152_g2, np152_g1, np152_gr, np152_grl, np152_g;
drop function np152_gf(int);
drop role np152_r;
-- new enum values can't be used in the transaction that added them
create type np152_e as enum ('good');
begin;
alter type np152_e add value 'new';
select enum_last(null::np152_e);
select enum_range(null::np152_e);
rollback;
begin;
create type np152_e2 as enum ('a');
alter type np152_e2 add value 'b';
select 'b'::np152_e2;
commit;
drop type np152_e, np152_e2;
-- CREATE SCHEMA: foreign keys may refer forward
create schema np152_s
    create table t2 (b int, a int references t1 deferrable initially deferred not enforced references t3, constraint fk foreign key (a) references t1)
    create table t1 (a int primary key)
    create table t3 (a int primary key);
select conname, convalidated, condeferrable, condeferred, conenforced from pg_constraint where conrelid = 'np152_s.t2'::regclass and contype = 'f' order by conname;
drop schema np152_s cascade;
-- gin_clean_pending_list, ALTER INDEX options of a GIN index
create table np152_gin (i int4[]);
create index np152_gin_idx on np152_gin using gin (i) with (fastupdate = on, gin_pending_list_limit = 4096);
insert into np152_gin select array[1, 2, g] from generate_series(1, 100) g;
select gin_clean_pending_list('np152_gin_idx') >= 0;
select gin_clean_pending_list('np152_gin'::regclass);
alter index np152_gin_idx set (fastupdate = off);
select reloptions from pg_class where relname = 'np152_gin_idx';
drop table np152_gin;
-- EXPLAIN inside RETURN QUERY EXECUTE; a single-column function's whole-row alias
create function np152_ex(q text) returns table (explain_line json) language plpgsql as $$
begin
  return query execute 'explain (format json) ' || q;
end;
$$;
select js->0->'Plan'->>'Node Type' from np152_ex('select 1') js;
drop function np152_ex(text);
-- REINDEX SCHEMA and partitioned tables / indexes
create schema np152_rs;
create table np152_rs.tab (a int);
create index ind on np152_rs.tab (a);
reindex schema np152_rs;
reindex schema concurrently np152_rs;
reindex schema nonesuch;
drop schema np152_rs cascade;
create table np152_part (id int) partition by range (id);
reindex table np152_part;
create table np152_child partition of np152_part for values from (0) to (10);
create index np152_partidx on np152_part (id);
reindex index np152_partidx;
reindex table np152_part;
drop table np152_part;
-- built without NUMA
select pg_numa_available();
select count(*) from pg_shmem_allocations_numa;
