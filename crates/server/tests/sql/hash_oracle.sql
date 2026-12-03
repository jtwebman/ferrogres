-- P4-3 hash_index_files: hash indexes built and grown (bucket splits,
-- overflow chains, an aborted insert VACUUMed away; a sorted build).
create table hx (id int4, k int4) with (autovacuum_enabled = off);
insert into hx select i, i % 1500 from generate_series(1, 4000) i;
create index hx_k on hx using hash (k);
insert into hx select i, 7 from generate_series(4001, 6000) i;
insert into hx select i, i from generate_series(6001, 30000) i;
begin;
insert into hx select i, 7 from generate_series(30001, 31000) i;
rollback;
vacuum (index_cleanup on) hx;
set maintenance_work_mem = '1MB';
create table hy (t text) with (autovacuum_enabled = off);
insert into hy select md5(i::text) from generate_series(1, 40000) i;
create index hy_t on hy using hash (t) with (fillfactor = 50);
