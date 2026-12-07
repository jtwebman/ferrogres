-- P2-68: VACUUM deletes the posting tree pages it empties, and reuses
-- them once no snapshot can still reach them. Sizes, page types and
-- amcheck must be stock's.
create extension pageinspect;
create extension amcheck;
-- delete + VACUUM + reload: the deleted pages aren't reusable yet
create table gd (id int, a int[]) with (autovacuum_enabled = off);
insert into gd select g, array[g % 5, g % 3 + 10] from generate_series(1, 100000) g;
create index gd_i on gd using gin (a) with (fastupdate = off);
delete from gd where id between 20000 and 80000;
vacuum gd;
insert into gd select g, array[g % 5, g % 3 + 10] from generate_series(20000, 80000) g;
select pg_relation_size('gd_i') / 8192 as pages;
select b, n.flags, n.rightlink, n.maxoff
  from generate_series(1, pg_relation_size('gd_i') / 8192 - 1) b, lateral gin_page_opaque_info(get_raw_page('gd_i', b::int)) n
  order by b;
select gin_index_check('gd_i');
select count(*), sum(id) from gd where a @> array[3];
-- then they are, after the next VACUUM
vacuum gd;
delete from gd where id between 30000 and 60000;
vacuum gd;
insert into gd select g, array[g % 5, g % 3 + 10] from generate_series(30000, 60000) g;
select pg_relation_size('gd_i') / 8192 as pages2;
select b, n.flags, n.rightlink, n.maxoff
  from generate_series(1, pg_relation_size('gd_i') / 8192 - 1) b, lateral gin_page_opaque_info(get_raw_page('gd_i', b::int)) n
  order by b;
select gin_index_check('gd_i');
set enable_seqscan = off;
select count(*), sum(id) from gd where a @> array[3];
select count(*), sum(id) from gd where a @> array[11];
reset enable_seqscan;
-- update rounds (new TIDs for every row) with VACUUM between
create table gu (id int, a int[]) with (autovacuum_enabled = off);
insert into gu select g, array[g % 5, g % 3 + 10] from generate_series(1, 100000) g;
create index gu_i on gu using gin (a) with (fastupdate = off);
update gu set a = a || 0;
vacuum gu;
update gu set a = a[1:2];
vacuum gu;
update gu set a = a || 0;
vacuum gu;
select pg_relation_size('gu_i') / 8192 as pages3;
select count(*) filter (where n.flags @> '{data}') as data, count(*) filter (where n.flags @> '{leaf}') as leaf,
       count(*) filter (where n.flags @> '{deleted}') as deleted,
       md5(string_agg(b || ':' || n.flags::text || ':' || n.rightlink || ':' || n.maxoff, ',' order by b)) as layout
  from generate_series(1, pg_relation_size('gu_i') / 8192 - 1) b, lateral gin_page_opaque_info(get_raw_page('gu_i', b::int)) n;
select gin_index_check('gu_i');
set enable_seqscan = off;
select count(*), sum(id) from gu where a @> array[0];
