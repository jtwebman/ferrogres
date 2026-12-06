-- P2-3b: prepared transactions around a checkpoint, then a crash (stock.rs
-- twophase_wal_recovery). p0 is prepared before the checkpoint (its state
-- goes to pg_twophase), the rest after it (their state is only in WAL).
set client_min_messages = warning;
create table t (a int primary key, b text);
insert into t select g, 'v' || g from generate_series(1, 100) g;
create table t4 (x int);
insert into t4 values (4);
create table t5 (x int);
insert into t5 values (5);
begin; insert into t values (1000, 'p0'); prepare transaction 'p0';
checkpoint;
-- subtransactions (one committed, one rolled back), an update, a row lock
begin;
insert into t values (1001, 'p1');
savepoint s; insert into t values (1002, 'p1 sub'); release s;
savepoint s2; insert into t values (1003, 'p1 gone'); rollback to s2;
update t set b = 'p1 upd' where a = 5;
select a from t where a = 50 for share;
prepare transaction 'p1';
-- another locker of the same row: a multixact with p1 in it
begin; select a from t where a = 50 for share; commit;
-- DDL: a new table's file goes at rollback, a dropped one's at commit
begin;
delete from t where a between 11 and 20;
drop table t5;
create table t2 (x int);
insert into t2 values (2);
prepare transaction 'p2';
begin; insert into t values (2001, 'p3'); prepare transaction 'p3';
begin; insert into t values (3001, 'p4'); prepare transaction 'p4';
commit prepared 'p4';
begin; insert into t values (4001, 'p5'); prepare transaction 'p5';
rollback prepared 'p5';
-- DROP TABLE: the file goes at commit, AccessExclusiveLock held
begin; drop table t4; prepare transaction 'p6';
