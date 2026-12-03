-- P4-3 hash_index_files (stock only, needs pageinspect): every hash
-- index page's bytes but pd_lsn and pd_checksum.
select i, b, md5(substr(get_raw_page(i, b), 11))
  from unnest(array['hx_k', 'hy_t']) i, generate_series(0, pg_relation_size(i) / 8192 - 1) b
  order by 1, 2;
