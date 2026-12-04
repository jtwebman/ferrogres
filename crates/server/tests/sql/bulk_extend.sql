-- P2-17: bulk relation extension (hio.c RelationAddBlocks with a BulkInsertState):
-- CTAS, matviews, ALTER TABLE rewrites and COPY FROM extend the file by several
-- pages at once, so file sizes and the last row's ctid match stock's.
-- A table is not scanned before later inserts into it: stock's on-access pruning
-- creates the visibility map there and drops the insert target block (P2-14).
create table b1 as select g as a, g::text as b from generate_series(1,10000) g;
select pg_relation_size('b1')/8192 as pages;
select ctid from b1 order by ctid desc limit 1;
create table b2 as select g as a, g::text as b from generate_series(1,100000) g;
select pg_relation_size('b2')/8192 as pages;
select ctid from b2 order by ctid desc limit 1;
create table b2s as select g as a from generate_series(1,50) g;
select pg_relation_size('b2s')/8192 as pages;
create materialized view bm as select * from b2;
select pg_relation_size('bm')/8192 as pages;
refresh materialized view bm;
select pg_relation_size('bm')/8192 as pages;
create table b3 as select g as a from generate_series(1,10000) g;
alter table b3 alter column a type bigint;
select pg_relation_size('b3')/8192 as pages;
select ctid from b3 order by ctid desc limit 1;
-- COPY: heap_multi_insert batches of 1000 rows, FSM used (table not new in the transaction)
create table b4 (a int, b text);
copy b4 from program 'awk ''BEGIN{for(i=1;i<=10000;i++) print i "\tx"}''';
copy b4 from program 'awk ''BEGIN{for(i=1;i<=10000;i++) print i "\tx"}''';
select pg_relation_size('b4')/8192 as pages;
select ctid from b4 order by ctid desc limit 1;
create table b5 (a int, b text);
copy b5 from program 'awk ''BEGIN{for(i=1;i<=500;i++) print i "\tx"}''';
select pg_relation_size('b5')/8192 as pages;
-- table new in the transaction: FSM skipped
create table b6 (a int, b text);
begin;
truncate b6;
copy b6 from program 'awk ''BEGIN{for(i=1;i<=100000;i++) print i "\tx"}''';
commit;
select pg_relation_size('b6')/8192 as pages;
select ctid from b6 order by ctid desc limit 1;
-- wide rows: the 65535-byte buffer limit flushes before 1000 rows
create table b7 (a int, b text);
copy b7 from program 'awk ''BEGIN{s="y"; for(i=0;i<9;i++) s = s s; for(i=1;i<=3000;i++) print i "\t" s}''';
select pg_relation_size('b7')/8192 as pages;
select ctid from b7 order by ctid desc limit 1;
-- volatile default: one row at a time (CIM_SINGLE) with the bulk state
create table b9 (a int, b float8 default random());
copy b9 (a) from program 'seq 1 5000';
select pg_relation_size('b9')/8192 as pages;
select ctid from b9 order by ctid desc limit 1;
create table b8 (a int primary key, b text);
copy b8 from program 'awk ''BEGIN{for(i=1;i<=5000;i++) print i "\tx"}''';
select pg_relation_size('b8')/8192 as pages, pg_relation_size('b8_pkey')/8192 as ipages;
checkpoint;
select pg_relation_size('b5', 'fsm') as fsm5, pg_relation_size('b4', 'fsm') as fsm4;
-- errors raised while a batch is flushed name the line of the failing row
create table b10 (a int primary key, b text);
insert into b10 values (1, 'x');
copy b10 from stdin;
1	dup
\.
copy b10 from stdin;
2	ok
3	ok
1	dup
4	ok
\.
copy b10 from stdin;
5	ok
6	ok
6	dup
\.
select count(*) from b10;
