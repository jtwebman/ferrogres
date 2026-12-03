-- P4-5 brin_index_files: BRIN indexes built and grown: minmax and
-- inclusion opclasses, NULLs, compressed long values, a revmap that
-- grows past one page (moving a regular page out of its way), inserts
-- that widen summaries in place and on other pages, unsummarized ranges
-- summarized by function and by VACUUM, desummarized ranges. Heap rows
-- are all about one size (stock's free space map would put short rows in
-- earlier pages).
create table bo (id int4, t text, b box, ip inet, r int4range, pad text)
  with (autovacuum_enabled = off);
insert into bo select i, 'w' || to_char(i, 'FM000000'),
    box(point(i % 50, i % 40), point(i % 50 + 2, i % 40 + 3)),
    inet '10.0.0.0' + i, int4range(i, i + 10), repeat('p', 400)
  from generate_series(1, 3000) i;
insert into bo (id, pad) values (null, repeat('p', 440));
create index bo_id on bo using brin (id, t) with (pages_per_range = 2);
create index bo_incl on bo using brin (b, ip, r) with (pages_per_range = 8);
create index bo_long on bo using brin (pad) with (pages_per_range = 16);
create index bo_bloom on bo using brin (id int4_bloom_ops(n_distinct_per_range = 100, false_positive_rate = 0.05),
  t text_bloom_ops) with (pages_per_range = 4);
create index bo_multi on bo using brin (id int4_minmax_multi_ops(values_per_range = 16),
  ip inet_minmax_multi_ops) with (pages_per_range = 4);
-- past the summarized ranges, then summarized
insert into bo select i, 'v' || i, null, null, null, repeat('p', 400)
  from generate_series(3001, 3400) i;
select brin_summarize_new_values('bo_id') > 0, brin_summarize_new_values('bo_bloom') > 0;
select brin_desummarize_range('bo_id', 0), brin_desummarize_range('bo_incl', 8);
-- widen ranges in place and onto other pages (longer rows last: stock's
-- free space map would put shorter ones in the pages they leave)
insert into bo select -i, repeat(md5(i::text), 20), box(point(-i, -i), point(i, i)),
    inet '192.168.0.0/16', int4range(-i, i), repeat('q', 400)
  from generate_series(1, 30) i;
vacuum bo;
select brin_desummarize_range('bo_long', 16);

-- pages_per_range = 1 past REVMAP_PAGE_MAXITEMS heap pages
create table bw (a int4, pad text) with (autovacuum_enabled = off);
create index bw_a on bw using brin (a) with (pages_per_range = 1);
insert into bw select i, repeat('z', 900) from generate_series(1, 6000) i;
select brin_summarize_new_values('bw_a') > 700;
insert into bw select i, repeat('z', 900) from generate_series(6001, 13000) i;
vacuum bw;
