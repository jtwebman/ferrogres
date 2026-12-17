-- P5-15: pg_stat_wal and EXPLAIN (ANALYZE, WAL) count records, bytes and
-- full page images as stock does (xlog.c XLogInsertRecord, explain.c
-- show_wal_usage).
create table wf (a int, b text) with (autovacuum_enabled = off);
insert into wf select g, 'x' from generate_series(1, 1000) g;
create index wf_a on wf (a);
checkpoint;
explain (analyze, wal, costs off, timing off, summary off, buffers off)
  update wf set b = 'z' where a <= 10;
checkpoint;
explain (analyze, wal, costs off, timing off, summary off, buffers off, format json)
  update wf set b = 'w' where a between 11 and 20;
explain (analyze, wal, costs off, timing off, summary off, buffers off)
  insert into wf select g, 'n' from generate_series(1001, 1100) g;
checkpoint;
explain (analyze, wal, costs off, timing off, summary off, buffers off)
  select count(*) from wf;
explain (analyze, wal, costs off, timing off, summary off, buffers off, format yaml)
  delete from wf where a > 1090;
select pg_stat_reset_shared('wal');
checkpoint;
update wf set b = 'q' where a > 1050;
select pg_stat_force_next_flush();
select wal_records > 50, wal_fpi > 0, wal_bytes > wal_fpi_bytes, wal_fpi_bytes > 0 from pg_stat_wal;
drop table wf;
