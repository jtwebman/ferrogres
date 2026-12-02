-- P4-1: GIN indexes. Plans (EXPLAIN with and without costs) and results
-- of bitmap scans on GIN indexes for array_ops, jsonb_ops,
-- jsonb_path_ops, tsvector_ops and pg_trgm's gin_trgm_ops, against a
-- stock server. Indexes are built after the rows are in and the tables
-- only VACUUMed (no ANALYZE), so both servers estimate without statistics.

create table ga (id int4, a int4[], t text[]) with (autovacuum_enabled = off);
insert into ga select i,
  case when i % 50 = 0 then null
       when i % 51 = 0 then '{}'
       when i % 37 = 0 then array[i % 10, null]
       else array[i % 10, i % 100, i % 1000, i] end,
  array['k' || (i % 20), 'w' || (i % 7)]
  from generate_series(1, 5000) i;
create index ga_a on ga using gin (a);
create index ga_t on ga using gin (t) with (fastupdate = off);
vacuum ga;
select relname, relpages, reltuples from pg_class where relname = 'ga';
explain (costs off) select id from ga where a @> '{3}';
explain select id from ga where a @> '{3}';
select count(*) from ga where a @> '{3}';
select id from ga where a @> '{3, 33, 333}' order by id;
explain select id from ga where a @> '{3, 33, 333}';
explain select id from ga where a && '{4, 999, 4444}';
select id from ga where a && '{4444, 999}' order by id;
explain (costs off) select id from ga where a <@ '{1, 2, 3, 11, 12, 13}';
select id from ga where a <@ '{1, 2, 3, 11, 12, 13}' order by id;
explain select count(*) from ga where a = '{}';
select count(*) from ga where a = '{}';
select count(*) from ga where a = '{7, 7, 7, 7}';
select count(*) from ga where a @> '{}';
select count(*) from ga where a <@ '{}';
select count(*) from ga where a @> '{null}';
select count(*) from ga where a && '{null}';
select count(*) from ga where '{5}' <@ a;
explain (costs off) select count(*) from ga where a @> '{5}' and t @> '{k5}';
select count(*) from ga where a @> '{5}' and t @> '{k5}';
explain (costs off) select count(*) from ga where a @> '{5}' or t @> '{w3}';
select count(*) from ga where a @> '{5}' or t @> '{w3}';
select count(*) from ga where t && '{k1, w1}';
set enable_seqscan = off;
explain (costs off) select count(*) from ga where a @> '{2}';
select count(*) from ga where a @> '{2}';
explain select count(*) from ga where a <@ '{1, 2}';
select count(*) from ga where a <@ '{1, 2}';
reset enable_seqscan;
-- inserts after the build (fastupdate off: straight into the trees)
insert into ga select i, array[i % 10, 7777], array['k1'] from generate_series(5001, 7000) i;
select count(*) from ga where t @> '{k1}';
set enable_seqscan = off;
select count(*) from ga where a @> '{7777}';
select count(*) from ga where t @> '{k1}';
reset enable_seqscan;
update ga set a = '{8888}' where id = 1;
delete from ga where id = 2;
set enable_seqscan = off;
select id, a from ga where a && '{8888, 2}' and id < 100 order by id;
reset enable_seqscan;
reindex index ga_a;
set enable_seqscan = off;
select count(*) from ga where a @> '{7777}';
reset enable_seqscan;
-- errors
create unique index on ga using gin (a);
create index on ga using gin (a) include (id);
create index on ga using gin (a desc);
create index on ga using gin (a) with (fillfactor = 50);
create index on ga using gin (a) with (gin_pending_list_limit = 10);
create index on ga using gin (id);
create index ga_multi on ga using gin (a, t);
select pg_get_indexdef('ga_multi'::regclass);
drop index ga_multi;

-- jsonb
create table gj (id int4, j jsonb) with (autovacuum_enabled = off);
insert into gj select i,
  case when i % 100 = 0 then null
       when i % 101 = 0 then '{}'
       when i % 7 = 0 then jsonb_build_array(i % 10, 'x' || (i % 5), null, true)
       else jsonb_build_object('k', i % 10, 'v', 'val' || (i % 30),
         'n', jsonb_build_object('deep', i % 3, 'arr', jsonb_build_array(i % 4, 'e')),
         'tag' || (i % 4), true) end
  from generate_series(1, 3000) i;
create index gj_ops on gj using gin (j);
create index gj_path on gj using gin (j jsonb_path_ops);
vacuum gj;
explain (costs off) select count(*) from gj where j @> '{"k": 3}';
select count(*) from gj where j @> '{"k": 3}';
explain select count(*) from gj where j @> '{"k": 3, "v": "val13"}';
select count(*) from gj where j @> '{"k": 3, "v": "val13"}';
select count(*) from gj where j @> '{"n": {"deep": 2}}';
select count(*) from gj where j @> '{"n": {"arr": [3]}}';
select count(*) from gj where j @> '[3]';
select count(*) from gj where j @> '["x2"]';
select count(*) from gj where j @> '{}';
explain (costs off) select count(*) from gj where j ? 'tag1';
select count(*) from gj where j ? 'tag1';
explain select count(*) from gj where j ? 'tag1';
select count(*) from gj where j ? 'x3';
select count(*) from gj where j ?| array['tag1', 'tag2'];
explain select count(*) from gj where j ?| array['tag1', 'tag2'];
select count(*) from gj where j ?& array['tag1', 'k'];
select count(*) from gj where j ?& array[]::text[];
drop index gj_ops;
explain (costs off) select count(*) from gj where j @> '{"k": 3}';
explain select count(*) from gj where j @> '{"k": 3}';
select count(*) from gj where j @> '{"k": 3}';
select count(*) from gj where j @> '{"n": {"arr": ["e"]}}';
select count(*) from gj where j @> '[true]';
set enable_seqscan = off;
select count(*) from gj where j @> '{"v": "val7"}';
explain (costs off) select count(*) from gj where j ? 'k';
reset enable_seqscan;

-- tsvector
create table gt (id int4, v tsvector) with (autovacuum_enabled = off);
insert into gt select i, to_tsvector('simple',
    'w' || (i % 10) || ' x' || (i % 100) || ' common y' || (i % 7) || ' pre' || (i % 13))
  from generate_series(1, 3000) i;
create index gt_v on gt using gin (v);
vacuum gt;
explain (costs off) select count(*) from gt where v @@ 'w3';
select count(*) from gt where v @@ 'w3';
explain select count(*) from gt where v @@ 'w3 & x33';
select count(*) from gt where v @@ 'w3 & x33';
select count(*) from gt where v @@ 'w3 | x44';
explain select count(*) from gt where v @@ 'w3 | x44';
select count(*) from gt where v @@ 'w3 & !x33';
select count(*) from gt where v @@ '!w3';
explain select count(*) from gt where v @@ '!w3';
select count(*) from gt where v @@ 'pre1:*';
explain select count(*) from gt where v @@ 'pre1:*';
select count(*) from gt where v @@ 'w1 <-> x11';
select count(*) from gt where v @@ 'nosuchword';

-- pg_trgm
create extension pg_trgm;
create table gw (id int4, s text) with (autovacuum_enabled = off);
insert into gw select i, 'word' || (i % 300) || ' Alpha' || (i % 17) || ' bravo'
  from generate_series(1, 3000) i;
create index gw_s on gw using gin (s gin_trgm_ops);
vacuum gw;
explain (costs off) select count(*) from gw where s like '%word12%';
select count(*) from gw where s like '%word12%';
explain select count(*) from gw where s like '%word12%';
select count(*) from gw where s ilike '%ALPHA1 %';
explain select count(*) from gw where s ilike '%ALPHA1 %';
select count(*) from gw where s like '%a%';
select count(*) from gw where s like 'word2%';
explain (costs off) select count(*) from gw where s % 'word123 alpha5';
select count(*) from gw where s % 'word123 alpha5';
select count(*) from gw where s ~ 'word1[23]';
-- (no EXPLAIN for ~: trigram extraction from regexes isn't ported, so the
-- costs differ; results match)
select count(*) from gw where 'alpha1' <% s;
select count(*) from gw where s = 'word5 Alpha5 bravo';
