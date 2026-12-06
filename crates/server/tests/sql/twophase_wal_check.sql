-- P2-3b: what twophase_wal.sql left prepared, and that its locks hold.
\set VERBOSITY terse
select gid, owner, database from pg_prepared_xacts order by gid;
select count(*), sum(a) from t;
select a, b from t where a in (5, 11, 50, 1000, 1001, 1002, 1003, 2001, 3001, 4001) order by a;
select a, xmax <> '0' as locked from t where a = 50;
set lock_timeout = '100ms';
begin; update t set b = 'blocked' where a = 50; rollback;
begin; update t set b = 'blocked' where a = 5; rollback;
begin; lock table t4 in access share mode nowait; rollback;
reset lock_timeout;
