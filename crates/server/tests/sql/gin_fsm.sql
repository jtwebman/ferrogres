-- P2-67: a fastupdate GIN index reuses the pages cleanup deleted. Sizes,
-- page types and amcheck must be stock's.
-- Autovacuum is off: a run slow enough (debug build, busy machine) for its
-- 60s naptime would vacuum ours mid-insert and not stock, and sizes differ.
create extension pg_trgm;
create extension pageinspect;
create extension amcheck;
create table gf (t text) with (autovacuum_enabled = off);
create index gf_i on gf using gin (t gin_trgm_ops) with (fastupdate = on);
insert into gf select md5(g::text) || md5((g*7)::text) from generate_series(1, 3000) g;
select gin_clean_pending_list('gf_i') > 0 as cleaned1;
insert into gf select md5((g+10000)::text) || md5((g*3)::text) from generate_series(1, 3000) g;
select gin_clean_pending_list('gf_i') > 0 as cleaned2;
insert into gf select md5((g+20000)::text) from generate_series(1, 3000) g;
vacuum gf;
insert into gf select md5((g+30000)::text) || md5((g*5)::text) from generate_series(1, 3000) g;
select gin_clean_pending_list('gf_i') > 0 as cleaned3;
delete from gf where t < '4';
vacuum gf;
insert into gf select md5((g+40000)::text) || md5((g*11)::text) from generate_series(1, 3000) g;
vacuum gf;
select pg_relation_size('gf_i') / 8192 as pages;
select count(*) filter (where n.flags @> '{data}') as data, count(*) filter (where n.flags @> '{leaf}') as leaf,
       count(*) filter (where n.flags @> '{deleted}') as deleted, count(*) filter (where n.flags @> '{list}') as list
  from generate_series(1, pg_relation_size('gf_i') / 8192 - 1) b, lateral gin_page_opaque_info(get_raw_page('gf_i', b::int)) n;
select gin_index_check('gf_i');
select count(*) from gf where t like '%abc%';
-- the insert path's own cleanups (pending list over its limit), then VACUUM
create table gf2 (t text) with (autovacuum_enabled = off);
create index gf2_i on gf2 using gin (t gin_trgm_ops) with (fastupdate = on, gin_pending_list_limit = 64);
do $$ begin for i in 1..4000 loop insert into gf2 values (md5(i::text) || md5((i*13)::text)); end loop; end $$;
select pg_relation_size('gf2_i') / 8192 as pages_before_vacuum;
vacuum gf2;
do $$ begin for i in 4001..8000 loop insert into gf2 values (md5(i::text) || md5((i*13)::text)); end loop; end $$;
select pg_relation_size('gf2_i') / 8192 as pages_after_inserts;
vacuum gf2;
select pg_relation_size('gf2_i') / 8192 as pages_final;
select gin_index_check('gf2_i');
-- default pending list limit: cleanups from the insert path, no VACUUM
create table gf5 (t text) with (autovacuum_enabled = off);
create index gf5_i on gf5 using gin (t gin_trgm_ops);
insert into gf5 select md5(g::text) || md5((g*7)::text) || md5((g*3)::text) from generate_series(1, 20000) g;
insert into gf5 select md5((g+50000)::text) || md5((g*7)::text) from generate_series(1, 20000) g;
insert into gf5 select md5((g+90000)::text) || md5((g*7)::text) from generate_series(1, 20000) g;
select pg_relation_size('gf5_i') / 8192 as pages_gf5;
vacuum gf5;
select pg_relation_size('gf5_i') / 8192 as pages_gf5_vacuumed;
select gin_index_check('gf5_i');
-- the index finds what a seq scan finds
set enable_seqscan = off;
explain (costs off) select count(*) from gf5 where t like '%abc%';
select count(*) as by_index from gf5 where t like '%abc%';
reset enable_seqscan;
set enable_bitmapscan = off;
set enable_indexscan = off;
select count(*) as by_seqscan from gf5 where t like '%abc%';
reset enable_bitmapscan;
reset enable_indexscan;
