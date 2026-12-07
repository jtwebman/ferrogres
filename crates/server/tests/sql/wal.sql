-- P2-2 crash workload: ferrogres runs it and is killed (SIGKILL), stock
-- replays our WAL; stock also runs it cleanly. wal_check.sql must then
-- show the same on both.
create table t (a int primary key, b text, arr int[], p point);
create index t_b on t (b);
create index t_arr on t using gin (arr);
create index t_p on t using gist (p);
insert into t select g, 'v' || g, array[g % 10, g % 7], point(g % 100, g / 100) from generate_series(1, 4000) g;
update t set b = b || 'u' where a % 5 = 0;
delete from t where a % 13 = 0;
begin;
insert into t values (100001, 'sp', '{1}', '(1,1)');
savepoint s;
insert into t values (100002, 'gone', '{2}', '(2,2)');
rollback to s;
savepoint s2;
insert into t values (100003, 'kept', '{3}', '(3,3)');
release s2;
commit;
begin; insert into t values (100004, 'rolled back', '{4}', '(4,4)'); rollback;
create sequence s0;
select nextval('s0');
checkpoint;
-- first nextval after a checkpoint logs again (page LSN before the redo point)
select nextval('s0');
-- hash indexes: build, splits, overflow pages, VACUUM's deletes and squeeze
create table hw (a int, b text);
create index hw_a on hw using hash (a);
insert into hw select g % 300, md5(g::text) from generate_series(1, 6000) g;
create index hw_b on hw using hash (b);
insert into hw select 7, 'seven' from generate_series(1, 800) g;
delete from hw where a = 5;
begin; insert into hw select 8, 'eight' from generate_series(1, 900) g; rollback;
vacuum hw;
insert into hw select 9, 'nine' from generate_series(1, 300) g;
create table big (id int primary key, v text);
insert into big select g, repeat(md5(g::text), 300) from generate_series(1, 30) g;
update big set v = v || 'x' where id % 3 = 0;
delete from big where id % 10 = 0;
create table pop (a int, b text);
insert into pop select g, md5(g::text) from generate_series(1, 2000) g;
create index pop_b on pop (b);
alter table pop add column c int default 7;
update pop set c = 8 where a < 10;
create unlogged table ul (a int primary key);
insert into ul select generate_series(1, 100);
create index ul_h on ul using hash (a);
create temp table tt (a int primary key);
insert into tt select generate_series(1, 100);
create sequence s;
select count(nextval('s')) from generate_series(1, 40);
create sequence s3 cache 10;
select nextval('s3');
select nextval('s3');
create sequence s4;
select setval('s4', 500);
select nextval('s4');
create sequence s5 start 7;
select nextval('s5');
alter sequence s5 restart with 300;
select nextval('s5');
create table tr (a int);
insert into tr select generate_series(1, 100);
truncate tr;
insert into tr values (5);
begin; create table tr2 (a int); insert into tr2 values (1); truncate tr2; insert into tr2 values (2); commit;
create table gone (x int);
drop table gone;
begin; create table ab (x int); insert into ab values (1); rollback;
create database waldb;
create database walgone;
drop database walgone;
\c waldb
create table indb (x int primary key);
insert into indb select generate_series(1, 500);
\c postgres
-- multixacts: a locker and an updater (subtransaction), two lockers
create table mx (id int, v text);
insert into mx values (1, 'a'), (2, 'b'), (3, 'c');
begin; select * from mx where id = 1 for key share; savepoint s; update mx set v = 'a1' where id = 1; release s; commit;
begin; select * from mx where id = 2 for share; savepoint s; select * from mx where id = 2 for update; commit;
begin; select * from mx where id = 3 for key share; savepoint s; delete from mx where id = 3; commit;
-- P2-68: VACUUM empties posting tree pages (key 0) and deletes them
-- (Gin DELETE_PAGE), then more rows go in
create table gd (id int, a int[]) with (autovacuum_enabled = off);
insert into gd select i, array[0, i % 2 + 1] from generate_series(1, 40000) i;
create index gd_a on gd using gin (a) with (fastupdate = off);
delete from gd where id between 5000 and 35000;
vacuum gd;
insert into gd select i, array[0, i % 2 + 1] from generate_series(40001, 40100) i;
-- the last commits: only nextval's own (its xid) makes the record durable
create sequence s6;
select nextval('s6');
select nextval('s6');
begin;
insert into t values (999999, 'in flight', '{}', '(0,0)');
