-- P2-3b: finish what twophase_wal.sql prepared, all but p3.
\set VERBOSITY terse
commit prepared 'p0';
commit prepared 'p1';
rollback prepared 'p2';
commit prepared 'p6';
commit prepared 'p5';
select gid from pg_prepared_xacts order by gid;
select count(*), sum(a) from t;
select a, b from t where a in (5, 11, 50, 1000, 1001, 1002, 1003, 2001, 3001, 4001) order by a;
select * from t2;
select * from t4;
select * from t5;
begin; update t set b = 'free' where a = 50; rollback;
