-- P2-4a: btree indexes. CREATE [UNIQUE] INDEX (names, opclasses, COLLATE,
-- DESC/NULLS, INCLUDE, expressions, partial, WITH options), the catalog
-- rows (through regclass casts, so OIDs don't show), writes keeping
-- indexes up to date, unique violations, DROP INDEX, REINDEX, TRUNCATE.
-- Queries ORDER BY (stock's planner uses the indexes; ours doesn't yet).

create table it (a int4, b text, c int8, d int4);
insert into it select i % 100, 'v' || (i % 37), i, case when i % 10 = 0 then null else i % 7 end from generate_series(1, 2000) i;
create index on it (a);
create index it_b on it (b collate "C");
create unique index it_c on it (c);
create index it_ad on it (a, d desc nulls first) include (b);
create index it_expr on it ((a + 1), lower(b)) where d > 2;
create index on it (a, b);
create index on it (a);
create index on it (b) with (fillfactor = 50, deduplicate_items = off);
create index on it (a int4_ops desc);
create index concurrently it_conc on it (d nulls first);
create index if not exists it_b on it (c);
-- errors
create index it_b on it (c);
create index on it (nosuch);
create index on it (ctid);
create index on it (a) include ((a + 1));
create index on it (a) include (b desc);
create index on it (a text_ops);
create index on it (a nosuch_ops);
create index on it (a collate "C");
create index on it (a) with (fillfactor = 5);
create index on it (a) with (foo = 1);
create index on it (a) with (deduplicate_items = maybe);
create index on it ((random()));
create index on it (a) where random() > 0.5;
create index on it ((sum(a)));
create index on it using nosuch (a);
create index on nosuch (a);
create index on it ();
-- catalog rows
select relname, relnamespace::regnamespace, reltype, relowner::regrole, relam, relpages, reltuples, relallvisible, reltoastrelid, relhasindex, relisshared, relpersistence, relkind, relnatts, relchecks, relhasrules, relhassubclass, relispopulated, relreplident, relfrozenxid, relminmxid, relacl, reloptions from pg_class where relname like 'it%' order by relname;
select indexrelid::regclass, indrelid::regclass, indnatts, indnkeyatts, indisunique, indnullsnotdistinct, indisprimary, indisexclusion, indimmediate, indisclustered, indisvalid, indcheckxmin, indisready, indislive, indisreplident, indkey, indcollation, indclass, indoption, indexprs is not null, indpred is not null from pg_index where indrelid = 'it'::regclass order by 1::text;
select attrelid::regclass, attname, atttypid::regtype, attlen, attnum, atttypmod, attndims, attbyval, attalign, attstorage, attcompression, attnotnull, atthasdef, attidentity, attgenerated, attisdropped, attislocal, attinhcount, attcollation from pg_attribute where attrelid in (select indexrelid from pg_index where indrelid = 'it'::regclass) order by 1::text, attnum;
select classid::regclass, objid::regclass, objsubid, refclassid::regclass, refobjid::regclass, refobjsubid, deptype from pg_depend where classid = 'pg_class'::regclass and objid in (select indexrelid from pg_index where indrelid = 'it'::regclass) order by 2::text, 5::text, 6;
-- writes keep the indexes; unique violations
insert into it values (1, 'x', 5, 1);
insert into it values (1, 'x', null, 1), (1, 'x', null, 1);
insert into it values (1, 'x', 3000, 1) returning *;
update it set c = c + 100000 where a = 3;
update it set c = 7 where c = 8;
begin;
insert into it values (0, 'y', 99999, 0);
rollback;
insert into it values (0, 'y', 99999, 0);
delete from it where c = 99999;
insert into it values (0, 'y', 99999, 0);
create unique index it_dup on it (a);
create unique index it_nulls on it (d, c);
select count(*), sum(c), count(d), min(b), max(b) from it where a between 10 and 20;
select a, count(*) from it where b = 'v5' group by a order by a limit 5;
copy it (a, b, c, d) from stdin;
7	copied	500000	\N
\.
copy it (a, b, c, d) from stdin;
7	again	5	\N
\.
select count(*) from it where c = 500000;
-- REINDEX
reindex index it_c;
reindex table it;
reindex index concurrently it_b;
reindex index it;
reindex table it_b;
create table it2 (x int4);
reindex table it2;
select relname, relpages, reltuples from pg_class where relname in ('it_c', 'it_b', 'it') order by 1;
-- DROP INDEX
drop index it_b;
drop index if exists nosuch;
drop index nosuch;
drop index it;
drop index it_ad, it_expr;
drop index concurrently it_conc;
drop index concurrently it_a_idx, it_a_b_idx;
select relname from pg_class where relname like 'it%' order by 1;
-- TRUNCATE rebuilds them empty
truncate it;
insert into it values (1, 'a', 1, 1), (2, 'b', 2, 2);
insert into it values (3, 'c', 2, 3);
select * from it order by c;
select relname, relpages, reltuples from pg_class where relname like 'it%' order by 1;
-- temp and unlogged tables
create temp table itt (k int4);
create unique index on itt (k);
insert into itt select generate_series(1, 500);
insert into itt values (42);
create unlogged table itu (k text);
create index on itu (k);
insert into itu select 'k' || i from generate_series(1, 300) i;
select count(*) from itu where k like 'k1%';
drop table it, it2, itt, itu;
select count(*) from pg_class where relname like 'it%';
