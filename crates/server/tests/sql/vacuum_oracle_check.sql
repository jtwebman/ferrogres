-- P1-135 vacuum_files (stock only, needs pg_freespacemap and amcheck):
-- table and index sizes and stats, free space map, row placement, and
-- index scans.
create extension if not exists pg_freespacemap;
create extension if not exists amcheck;
select c.relname, c.relpages, c.reltuples, c.relallvisible, c.relallfrozen,
  pg_relation_size(c.oid) / 8192 as blocks
  from pg_class c where c.relname in ('v', 'v_id', 'v_k', 'v_arr', 'w') order by 1;
select 'v' as rel, blkno, avail from pg_freespace('v') where avail > 0;
select 'w' as rel, blkno, avail from pg_freespace('w') where avail > 0;
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from v;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from w;
select count(*), sum(id) from v;
select bt_index_check('v_id', true);
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*), sum(id) from v where id between 100 and 3000;
select count(*), sum(id) from v where k = 5;
set enable_bitmapscan = on;
set enable_indexscan = off;
select count(*), sum(id) from v where arr @> array[3];
select count(*), sum(id) from v where arr @> array[1200];
