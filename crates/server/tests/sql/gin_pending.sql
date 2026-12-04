-- GIN fast-update pending list (ginfast.c)
create table gp (id int4, a int4[], t tsvector) with (autovacuum_enabled = off);
create index gp_a on gp using gin (a);
create index gp_t on gp using gin (t);
create index gp_at on gp using gin (a, t) with (gin_pending_list_limit = 64);
insert into gp select g, array[g % 10, g % 7, g],
  to_tsvector('simple', 'w' || (g % 13) || ' pre' || (g % 5))
  from generate_series(1, 3000) g;
insert into gp values (3001, null, null), (3002, '{}', ''), (3003, '{null,1}', 'x');
select pg_relation_size('gp_a'), pg_relation_size('gp_t'), pg_relation_size('gp_at');
-- scans read the pending list
set enable_seqscan = off;
explain (costs off) select count(*) from gp where a @> '{3}';
select count(*) from gp where a @> '{3}';
select count(*) from gp where a @> '{3, 4}';
select count(*) from gp where a && '{2999, 3000, 5000}';
select count(*) from gp where a <@ '{1, 2, 3, 4, 5, 6, 7, 8, 9, 0}';
select count(*) from gp where a = '{}';
select count(*) from gp where t @@ 'w7';
select count(*) from gp where t @@ 'pr:*';
select count(*) from gp where t @@ '!w7';
select count(*) from gp where a @> '{5}' and t @@ 'w5';
-- move it into the trees
select gin_clean_pending_list('gp_a') > 10 as many, gin_clean_pending_list('gp_t') > 0 as some;
select gin_clean_pending_list('gp_a'), gin_clean_pending_list('gp_at');
select pg_relation_size('gp_a'), pg_relation_size('gp_t'), pg_relation_size('gp_at');
select count(*) from gp where a @> '{3}';
select count(*) from gp where a @> '{3, 4}';
select count(*) from gp where t @@ 'pr:*';
select count(*) from gp where a @> '{5}' and t @@ 'w5';
-- VACUUM flushes the list first
insert into gp select g, array[g % 10, g], to_tsvector('simple', 'v' || g)
  from generate_series(3004, 3500) g;
select count(*) from gp where a @> '{3}';
delete from gp where a @> '{3}';
vacuum gp;
select gin_clean_pending_list('gp_a'), gin_clean_pending_list('gp_t');
select count(*) from gp where a @> '{3}';
select count(*) from gp where a @> '{4}';
select relpages from pg_class where relname in ('gp_a', 'gp_t', 'gp_at') order by relname;
-- freed list pages get reused
insert into gp select g, array[g % 10, g], to_tsvector('simple', 'v' || g)
  from generate_series(3501, 4500) g;
select gin_clean_pending_list('gp_a') > 0 as some;
select pg_relation_size('gp_a'), pg_relation_size('gp_t'), pg_relation_size('gp_at');
-- fastupdate off: straight into the trees, a pending list left behind is still read
insert into gp select g, array[77777, g] from generate_series(4501, 4600) g;
alter index gp_a set (fastupdate = off);
insert into gp select g, array[77777, g] from generate_series(4601, 4700) g;
select count(*) from gp where a @> '{77777}';
select gin_clean_pending_list('gp_a') > 0 as some;
select gin_clean_pending_list('gp_a');
select count(*) from gp where a @> '{77777}';
alter index gp_a reset (fastupdate);
-- the GUC limit
set gin_pending_list_limit = 64;
insert into gp select g, array[88888, g] from generate_series(4701, 5700) g;
select count(*) from gp where a @> '{88888}';
select gin_clean_pending_list('gp_a') < 10 as few;
reset gin_pending_list_limit;
select pg_relation_size('gp_a'), pg_relation_size('gp_t'), pg_relation_size('gp_at');
reset enable_seqscan;
select count(*) from gp where a @> '{88888}';
-- errors
select gin_clean_pending_list('gp');
create index gp_id on gp (id);
select gin_clean_pending_list('gp_id');
drop table gp;
