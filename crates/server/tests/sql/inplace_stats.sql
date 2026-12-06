-- P2-53: ANALYZE, VACUUM and CREATE INDEX write pg_class (and VACUUM
-- pg_database) in place (heap_inplace_update): the change is there at once
-- and survives ROLLBACK [TO SAVEPOINT] of the transaction around it, unless
-- it landed on a row version the transaction made itself.
create table ip as select g as a, g % 10 as b from generate_series(1, 1000) g;
analyze ip;
explain select * from ip;
insert into ip select g, g % 10 from generate_series(1001, 3000) g;
-- ANALYZE rolled back: reltuples stays, column statistics go
begin;
analyze ip;
explain select * from ip;
explain select * from ip where a < 2000;
rollback;
explain select * from ip;
explain select * from ip where a < 2000;
select relpages, reltuples from pg_class where oid = 'ip'::regclass;
-- savepoint rollback
insert into ip select g, g % 10 from generate_series(3001, 5000) g;
begin;
savepoint s;
analyze ip;
explain select * from ip;
rollback to savepoint s;
explain select * from ip;
select relpages, reltuples from pg_class where oid = 'ip'::regclass;
commit;
explain select * from ip;
-- an error rolls back the ANALYZE's transaction
insert into ip select g, g % 10 from generate_series(5001, 6000) g;
begin;
analyze ip;
select 1 / 0;
rollback;
explain select * from ip;
-- in place on the transaction's own new row version: gone with it
insert into ip select g, g % 10 from generate_series(6001, 7000) g;
begin;
alter table ip add column c int;
analyze ip;
explain select * from ip;
rollback;
explain select * from ip;
select relpages, reltuples from pg_class where oid = 'ip'::regclass;
-- ... but that version survives a savepoint rollback, in place values too
begin;
alter table ip add column d int;
savepoint s;
analyze ip;
rollback to savepoint s;
explain select * from ip;
select relnatts, reltuples from pg_class where oid = 'ip'::regclass;
rollback;
explain select * from ip;
-- CREATE INDEX rolled back: index_update_stats stays
insert into ip select g, g % 10 from generate_series(7001, 8000) g;
begin;
create index ip_a on ip (a);
rollback;
explain select * from ip;
select relhasindex, reltuples from pg_class where oid = 'ip'::regclass;
-- VACUUM (no block): relpages, reltuples, relallvisible
delete from ip where a > 4000;
vacuum ip;
explain select * from ip;
select relpages, reltuples, relallvisible > 0 as vis from pg_class where oid = 'ip'::regclass;
-- a second session's view while the ANALYZE's transaction is open
insert into ip select g, g % 10 from generate_series(4001, 9000) g;
begin;
analyze ip;
