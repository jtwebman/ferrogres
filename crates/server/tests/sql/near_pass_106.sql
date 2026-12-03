-- P1-149: small gaps found by the 106/243 regression run.
-- xml without libxml: input and IS DOCUMENT
create table np106_x(x xml);
create publication np106_pub for table np106_x where (x is document);
select pubname, prattrs, pg_get_expr(prqual, prrelid) from pg_publication_rel r join pg_publication p on p.oid = r.prpubid where pubname = 'np106_pub';
drop publication np106_pub;
create view np106_xv as select x is document as d from np106_x;
select pg_get_viewdef('np106_xv'::regclass);
drop view np106_xv;
drop table np106_x;
-- ALTER DATABASE SET TABLESPACE
set allow_in_place_tablespaces = true;
create tablespace np106_ts location '';
create database np106_db template template0;
alter database np106_db set tablespace np106_ts;
select spcname from pg_database d join pg_tablespace t on t.oid = d.dattablespace where datname = 'np106_db';
alter database np106_db set tablespace np106_ts;
alter database np106_db set tablespace pg_default;
alter database np106_db set tablespace pg_global;
alter database np106_db set tablespace nonesuch;
alter database postgres set tablespace np106_ts;
drop database np106_db;
drop tablespace np106_ts;
reset allow_in_place_tablespaces;
-- btree index scans kill dead items; plpgsql queries use index scans
create table np106_k(id int primary key, v text);
insert into np106_k select g, 'x' from generate_series(1, 300) g;
analyze np106_k;
delete from np106_k where id <= 290;
create function np106_kf() returns int language plpgsql as $$
declare n int; begin
  select count(*) into n from np106_k where id between 1 and 300;
  return n; end $$;
set enable_seqscan = off;
set enable_bitmapscan = off;
select np106_kf(), np106_kf();
explain (costs off) select count(*) from np106_k where id between 1 and 300;
reset enable_seqscan;
reset enable_bitmapscan;
drop function np106_kf();
-- FOR UPDATE keeps quals implied by a partial index
create index np106_kp on np106_k(v) where id > 295;
explain (costs off) select * from np106_k where id > 295 and v = 'x' for update;
select id from np106_k where id > 295 and v = 'x' order by id for update;
drop table np106_k;
-- ANALYZE: statistics of index expressions
create table np106_s(a int);
insert into np106_s select g % 10 from generate_series(1, 1000) g;
create index np106_si on np106_s((a * 2));
analyze np106_s;
select tablename, attname, n_distinct, most_common_vals from pg_stats where tablename = 'np106_si';
explain (costs off) select * from np106_s where a * 2 = 4;
drop table np106_s;
-- toast_tuple_target
create table np106_t(a text) with (toast_tuple_target = 128);
alter table np106_t alter a set storage external;
insert into np106_t values (repeat('x', 1000));
select pg_relation_size(reltoastrelid) > 0 from pg_class where relname = 'np106_t';
create table np106_t2(a text);
alter table np106_t2 alter a set storage external;
insert into np106_t2 values (repeat('x', 1000));
select pg_relation_size(reltoastrelid) = 0 from pg_class where relname = 'np106_t2';
drop table np106_t, np106_t2;
-- immutable functions with constant arguments are evaluated (CONTEXT line)
select substring('abcdefg' similar 'a|b|c' escape '#');
create function np106_sq(int) returns int language sql immutable as 'select 1 / $1';
select np106_sq(0);
drop function np106_sq(int);
-- TRUNCATE ... RESTART IDENTITY
create table np106_r(id serial, b int generated always as identity);
insert into np106_r default values;
insert into np106_r default values;
truncate np106_r restart identity;
insert into np106_r default values;
select * from np106_r;
begin;
insert into np106_r default values;
truncate np106_r restart identity;
insert into np106_r default values;
rollback;
insert into np106_r default values;
select * from np106_r;
drop table np106_r;
-- SQL function result columns: ROW(...) cast to the composite
create type np106_c as (a int, b text);
create function np106_cf() returns np106_c language sql as $$ select row(1, 'x') $$;
select np106_cf();
create procedure np106_cp(inout c np106_c) language sql as $$ select row(2, 'y') $$;
call np106_cp(null);
create function np106_cs(out c np106_c, out n int) language sql as $$ select row(3, 'z'), 4 $$;
select * from np106_cs();
drop function np106_cs();
drop procedure np106_cp(np106_c);
drop function np106_cf();
drop type np106_c;
-- ON CONFLICT inference: folded index expressions and predicates
create table np106_ic (a bigint, b bigint);
create unique index np106_ic1 on np106_ic(coalesce(a, 0));
create unique index np106_ic2 on np106_ic(b) where coalesce(a, 1) > 0;
insert into np106_ic values (1, 2) on conflict (coalesce(a, 0)) do nothing;
insert into np106_ic values (1, 2) on conflict (b) where coalesce(a, 1) > 0 do nothing;
insert into np106_ic values (1, 2) on conflict (b) where coalesce(a, 1) > 1 do nothing;
insert into np106_ic values (1, 2) on conflict (b) do nothing;
create unique index np106_ic3 on np106_ic(a) where b > 10;
insert into np106_ic values (1, 20) on conflict (a) where b > 10 and b < 100 do nothing;
insert into np106_ic values (1, 20) on conflict (a) where b > 5 do nothing;
explain (costs off) insert into np106_ic values (1, 2) on conflict (coalesce(a, 0))
  do update set b = (select max(b) from np106_ic) where exists (select 1 from np106_ic i where i.a = excluded.a);
select * from np106_ic;
drop table np106_ic;
