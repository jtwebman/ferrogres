-- P8-4d bloom_wal_recovery: bitmap scans of sql/bloom_wal.sql's indexes,
-- and the unlogged one filled from its init fork's metapage.
set enable_seqscan = off;
set enable_indexscan = off;
explain (costs off) select count(*) from bl where i = 7;
select count(*) from bl where i = 0;
select count(*) from bl where i = 7;
select count(*) from bl where t = 'b';
select count(*) from bl where i = 1 and t = 'c';
select count(*) from bl2 where a = 1234;
select count(*) from bl2 where b = 5 and c = '70';
insert into blu select i % 7, i::text from generate_series(1, 300) i;
select count(*) from blu where i = 3;
reset enable_seqscan;
reset enable_indexscan;
set enable_bitmapscan = off;
select count(*) from bl where i = 7;
select count(*) from bl where t = 'b';
-- TRUNCATE gives the indexes new, empty files (an unlogged one's init fork too)
truncate bl2, blu;
insert into bl2 select i, i % 13, i::text from generate_series(1, 100) i;
insert into blu select i % 7, i::text from generate_series(1, 50) i;
reset enable_bitmapscan;
set enable_seqscan = off;
select count(*) from bl2 where b = 5;
select count(*) from blu where i = 3;
-- a table made in this transaction is emptied in place
begin;
create table blt (i int4);
create index blt_idx on blt using bloom (i);
insert into blt select generate_series(1, 100);
truncate blt;
insert into blt select generate_series(1, 30);
select count(*) from blt where i = 7;
commit;
