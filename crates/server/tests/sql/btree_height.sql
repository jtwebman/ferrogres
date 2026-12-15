-- P5-21: the planner's cached btree heights (_bt_getrootheight) follow
-- root splits, TRUNCATE and REINDEX: descent costs in EXPLAIN.
set enable_seqscan = off;
set enable_bitmapscan = off;
create table bh (a int);
create index bh_a on bh (a) with (fillfactor = 10);
explain select * from bh where a = 5;
insert into bh select generate_series(1, 10);
explain select * from bh where a = 5;
-- (rightmost leaf splits leave 10% full leaves: a root split soon)
insert into bh select generate_series(11, 200);
explain select * from bh where a = 5;
insert into bh select generate_series(201, 20000);
explain select * from bh where a = 5;
analyze bh;
explain select * from bh where a = 5;
delete from bh where a > 100;
vacuum bh;
explain select * from bh where a = 5;
reindex index bh_a;
explain select * from bh where a = 5;
truncate bh;
explain select * from bh where a = 5;
insert into bh select generate_series(1, 20000);
explain select * from bh where a = 5;
-- a table created in this transaction is truncated in place
begin;
create table bh2 (a int);
create index bh2_a on bh2 (a) with (fillfactor = 10);
insert into bh2 select generate_series(1, 20000);
explain select * from bh2 where a = 5;
truncate bh2;
insert into bh2 select generate_series(1, 50);
explain select * from bh2 where a = 5;
commit;
drop table bh, bh2;
reset enable_seqscan;
reset enable_bitmapscan;
