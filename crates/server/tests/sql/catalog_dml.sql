-- P2-52: a session's own direct DML on system catalogs shows to its next
-- command (stock: heap_update sends a catcache/relcache invalidation that
-- CommandCounterIncrement applies), and ROLLBACK / ROLLBACK TO SAVEPOINT
-- takes it back again.
create table cd as select g as a, g % 10 as b from generate_series(1, 2000) g;
analyze cd;
explain select * from cd;
-- pg_class: planner row estimate
update pg_class set reltuples = 10 where oid = 'cd'::regclass;
explain select * from cd;
begin;
update pg_class set reltuples = 500 where oid = 'cd'::regclass;
explain select * from cd;
rollback;
explain select * from cd;
begin;
update pg_class set reltuples = 300 where oid = 'cd'::regclass;
savepoint s;
update pg_class set reltuples = 40 where oid = 'cd'::regclass;
explain select * from cd;
rollback to savepoint s;
explain select * from cd;
commit;
explain select * from cd;
-- within one transaction, without a savepoint
begin;
update pg_class set reltuples = 70 where oid = 'cd'::regclass;
explain select * from cd;
update pg_class set reltuples = 80 where oid = 'cd'::regclass;
explain select * from cd;
commit;
explain select * from cd;
-- pg_statistic: selectivity from column stats
explain select * from cd where b = 3;
delete from pg_statistic where starelid = 'cd'::regclass and staattnum = 2;
explain select * from cd where b = 3;
analyze cd;
explain select * from cd where b = 3;
begin;
delete from pg_statistic where starelid = 'cd'::regclass;
explain select * from cd where b = 3;
rollback;
explain select * from cd where b = 3;
begin;
savepoint s;
delete from pg_statistic where starelid = 'cd'::regclass;
explain select * from cd where b = 3;
rollback to s;
explain select * from cd where b = 3;
commit;
-- pg_attribute: column name
begin;
update pg_attribute set attname = 'bb' where attrelid = 'cd'::regclass and attname = 'b';
select bb from cd where a = 1;
rollback;
select b from cd where a = 1;
select bb from cd where a = 1;
-- pg_proc / pg_type
create function cdf() returns int language sql as 'select 1';
begin;
update pg_proc set proname = 'cdg' where proname = 'cdf';
select cdg();
savepoint s;
update pg_proc set proname = 'cdh' where proname = 'cdg';
select cdh();
rollback to s;
select cdg();
rollback;
select cdf();
select cdg();
create type cdt as (x int);
begin;
update pg_type set typname = 'cdt2' where typname = 'cdt';
select '(1)'::cdt2;
rollback;
select '(1)'::cdt;
-- INSERT on a catalog: a pg_inherits row
create table cdp (a int);
create table cdc (a int);
begin;
insert into pg_inherits values ('cdc'::regclass, 'cdp'::regclass, 1, false);
update pg_class set relhassubclass = true where oid = 'cdp'::regclass;
insert into cdc values (1);
select * from cdp;
rollback;
select * from cdp;
-- DDL after catalog DML in the same transaction keeps both
begin;
update pg_class set reltuples = 25 where oid = 'cd'::regclass;
create table cd2 (x int);
explain select * from cd;
commit;
explain select * from cd;
select * from cd2;
-- committed DDL stays after a later rollback of catalog DML
create table cd3 (y int);
begin;
update pg_class set reltuples = 33 where oid = 'cd'::regclass;
rollback;
select * from cd3;
explain select * from cd;
