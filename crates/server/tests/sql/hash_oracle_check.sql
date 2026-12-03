-- P4-3 hash_index_files (stock only, needs pageinspect): the hash
-- indexes page by page (all but heap TIDs), then index scans.
select magic, version, ntuples, ffactor, bsize, bmsize, bmshift, maxbucket, highmask,
  lowmask, ovflpoint, firstfree, nmaps, procid, spares, mapp
  from hash_metapage_info(get_raw_page('hx_k', 0));
select magic, version, ntuples, ffactor, maxbucket, highmask, lowmask, ovflpoint, firstfree, nmaps
  from hash_metapage_info(get_raw_page('hy_t', 0));
create temp table pages as
  select i, b, hash_page_type(get_raw_page(i, b)) as type
  from unnest(array['hx_k', 'hy_t']) i, generate_series(0, pg_relation_size(i) / 8192 - 1) b;
select i, type, count(*) from pages group by 1, 2 order by 1, 2;
select p.i, p.b, p.type, s.live_items, s.dead_items, s.free_size, s.hasho_prevblkno,
  s.hasho_nextblkno, s.hasho_bucket, s.hasho_flag,
  (select md5(string_agg(itemoffset || ':' || data, ',' order by itemoffset))
     from hash_page_items(get_raw_page(p.i, p.b)))
  from pages p, hash_page_stats(get_raw_page(p.i, p.b)) s
  where p.type in ('bucket', 'overflow')
  order by 1, 2;
select i, b, md5(substr(get_raw_page(i, b), 25)) from pages where type in ('bitmap', 'unused')
  order by 1, 2;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*), sum(id) from hx where k = 7;
select id from hx where k = 1234;
select id from hx where k = 29999;
select count(*) from hy where t = md5('999');
select count(*) from hy where t = md5('44444');
