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
-- P1-137: deleted and recycled btree pages, compressed index keys
reset all;
select relname, relpages, reltuples from pg_class
  where relname in ('d', 'd_id', 'd2_id', 'lk_t', 'lk_t2') order by 1;
select root, level, fastroot, fastlevel, last_cleanup_num_delpages from bt_metap('d_id');
select root, level, fastroot, fastlevel, last_cleanup_num_delpages from bt_metap('d2_id');
select blkno, type, live_items, btpo_prev, btpo_next, btpo_level, btpo_flags
  from bt_multi_page_stats('d_id', 1, -1);
select blkno, type, live_items, btpo_prev, btpo_next, btpo_level, btpo_flags
  from bt_multi_page_stats('d2_id', 1, -1) where type <> 'l' or live_items = 0;
select 'd_id' as rel, blkno, avail from pg_freespace('d_id') where avail > 0;
select 'd2_id' as rel, blkno, avail from pg_freespace('d2_id') where avail > 0;
select bt_index_check('d_id', true), bt_index_check('d2_id', true),
  bt_index_check('lk_t', true), bt_index_check('lk_t2', true);
select pg_relation_size('lk_t'), pg_relation_size('lk_t2');
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*), sum(id) from d where id between 1000 and 12000;
select count(*), sum(id) from d2 where id < 8000;
select id, length(t) from lk where t = repeat(md5('77'), 127);
reset all;
select relpages, reltuples, pg_relation_size('ff') / 8192 as blocks from pg_class where relname = 'ff';
select 'ff' as rel, blkno, avail from pg_freespace('ff') where avail > 0;
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from ff;
select (ctid::text::point)[0] as blk, count(*) from ff group by 1 order by 1 limit 5;
-- P2-4g: oversized pivots on internal pages (VACUUM FULL)
select root, level, fastroot, fastlevel from bt_metap('nic_idx');
select blkno, type, live_items, avg_item_size, free_size, btpo_prev, btpo_next, btpo_level, btpo_flags
  from bt_multi_page_stats('nic_idx', 1, -1);
select bt_index_check('nic_idx', true);
select pg_relation_size('nic_idx');
-- P2-17: CTAS's bulk-extended file (64 blocks for 54 of tuples)
select pg_relation_size('bx') / 8192 as blocks, max(ctid), count(*) from bx;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from bx;
-- P2-14: pruned pages (line pointers, HOT bits, page flags), placement
select blkno, (h).flags, (h).lower, (h).upper
  from (select b as blkno, page_header(get_raw_page('hp', b)) h
        from generate_series(0, (pg_relation_size('hp') / 8192)::int - 1) b) s;
select b as blkno, lp_flags, count(*), sum(t_infomask2 & 49152)
  from generate_series(0, (pg_relation_size('hp') / 8192)::int - 1) b,
       heap_page_items(get_raw_page('hp', b))
  group by 1, 2 order by 1, 2;
select md5(string_agg(concat_ws(':', b, lp, lp_flags, lp_off, lp_len, t_ctid, t_infomask2), ','
  order by b, lp))
  from generate_series(0, (pg_relation_size('hp') / 8192)::int - 1) b,
       heap_page_items(get_raw_page('hp', b));
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from hp;
select bt_index_check('hp_k', true), pg_relation_size('hp_k');
select pg_relation_size('bl') / 8192 as blocks, pg_relation_size('bl', 'vm') as vm,
  (select ctid from bl where a = 0);
-- P1-141: fillfactor in COPY, CTAS, matviews, rewrites
select c.relname, pg_relation_size(c.oid) / 8192 as blocks,
  (select avail from pg_freespace(c.oid) order by blkno limit 1) as fsm0
  from pg_class c where c.relname in ('fcp', 'fct', 'fmv', 'fvf', 'fcl', 'fat') order by 1;
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from fcp;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from fct;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from fmv;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from fvf;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from fcl;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from fat;
-- P1-141: per-backend insert target blocks
select pg_relation_size('tbk') / 8192 as blocks, (select ctid from tbk where a = 0);
-- P1-141: hint bits set by CREATE INDEX
select t_infomask & 3840 as hints, count(*)
  from generate_series(0, (pg_relation_size('hb') / 8192)::int - 1) b,
       heap_page_items(get_raw_page('hb', b))
  group by 1 order by 1;
-- P1-141: page contents after reads pruned them (all but LSN, checksum
-- and xids: stock takes xids ferrogres doesn't, for its truncations' locks)
select t, b as blkno, (h).flags, (h).lower, (h).upper, (h).special, md5(string_agg(concat_ws(':',
    lp, lp_flags, lp_off, lp_len, t_infomask, t_infomask2, t_hoff, t_ctid, t_bits, t_data), ','
    order by lp))
  from (values ('hp'), ('bl')) r(t),
       generate_series(0, least(7, (pg_relation_size(t) / 8192)::int - 1)) b,
       page_header(get_raw_page(t, b)) h,
       heap_page_items(get_raw_page(t, b))
  group by 1, 2, 3, 4, 5, 6 order by 1, 2;
-- P1-359: btree page bytes after splits and deduplication (not the LSN
-- and checksum)
select i, level, md5(string_agg(md5(substr(get_raw_page(i, b), 11)), ',' order by b))
  from (values ('bp_k'), ('bp_d'), ('bp_di')) v(i), bt_metap(i),
       generate_series(0, pg_relation_size(i) / 8192 - 1) b
 group by i, level order by i;
