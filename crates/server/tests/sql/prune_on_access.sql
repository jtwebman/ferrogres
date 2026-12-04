-- P2-14 prune_on_access: scans prune pages (heap_page_prune_opt), read-only
-- scans set them all-visible, HOT updates; ctids, sizes and stats as stock.
-- HOT and non-HOT updates, scans prune, inserts reuse the space
create table h (id int4, k int4, pad text) with (autovacuum_enabled = off);
create index h_k on h (k);
insert into h select g, g, repeat('p', 60) from generate_series(1, 400) g;
-- HOT: pad changes, k doesn't
update h set pad = repeat('q', 60) where id % 3 = 0;
update h set pad = repeat('r', 60) where id % 3 = 0;
select count(*) from h;
update h set pad = repeat('s', 60) where id % 3 = 0;
select count(*) from h where k < 50;
-- non-HOT: k changes
update h set k = k + 1000 where id % 5 = 0;
select count(*) from h;
update h set k = k + 1000 where id % 5 = 0;
select sum(k) from h;
insert into h select g, g, 'new' from generate_series(1001, 1100) g;
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from h;
select (ctid::text::point)[0] as blk, count(*) from h group by 1 order by 1;
select pg_relation_size('h') / 8192 as blocks, pg_relation_size('h', 'vm') as vm;
select pg_stat_force_next_flush();
select n_tup_upd, n_tup_hot_upd, n_tup_newpage_upd from pg_stat_user_tables where relname = 'h';
set enable_seqscan = off;
select count(*), sum(id) from h where k between 100 and 300;
reset enable_seqscan;
-- no index: all same-page updates are HOT
create table n (a int4, b text) with (autovacuum_enabled = off);
insert into n select g, repeat('y', 50) from generate_series(1, 300) g;
update n set b = b || 'z' where a % 2 = 0;
select count(*) from n;
update n set b = b || 'z' where a % 2 = 0;
select count(*) from n;
update n set b = b || 'z' where a % 4 = 0;
select count(*) from n;
insert into n select g, 'w' from generate_series(301, 400) g;
select md5(string_agg(ctid::text || ':' || a, ',' order by ctid)) from n;
select (ctid::text::point)[0] as blk, count(*) from n group by 1 order by 1;
select pg_relation_size('n') / 8192 as blocks, pg_relation_size('n', 'vm') as vm;
select pg_stat_force_next_flush();
select n_tup_upd, n_tup_hot_upd, n_tup_newpage_upd from pg_stat_user_tables where relname = 'n';
-- the P2-17 case: insert after the first scan of a bulk-loaded table
create table bl as select g as a, repeat('x', 100) as b from generate_series(1, 4000) g;
select count(*) from bl;
insert into bl values (0, 'new');
select ctid from bl where a = 0;
select pg_relation_size('bl') / 8192 as blocks, pg_relation_size('bl', 'vm') as vm;
vacuum bl;
select relpages, reltuples, relallvisible from pg_class where relname = 'bl';
-- fillfactor: pages prune once free space is under the fillfactor target
create table ff (id int4, t text) with (fillfactor = 50, autovacuum_enabled = off);
insert into ff select g, md5(g::text) from generate_series(1, 600) g;
update ff set t = md5(t) where id % 2 = 0;
select count(*) from ff;
update ff set t = md5(t) where id % 2 = 0;
select count(*) from ff where id > 0;
insert into ff select g, md5(g::text) from generate_series(601, 700) g;
select md5(string_agg(ctid::text || ':' || id, ',' order by ctid)) from ff;
select pg_relation_size('ff') / 8192 as blocks;
-- a temporary table: only our own transaction holds the horizon back
create temp table tt as select g as a, repeat('x', 100) as b from generate_series(1, 2000) g;
begin;
select count(*) from tt;
delete from tt where a % 10 = 0;
select count(*) from tt;
commit;
select count(*) from tt;
vacuum tt;
select relpages, reltuples, relallvisible from pg_class where relname = 'tt';
insert into tt values (0, 'new');
select ctid from tt where a = 0;
-- SELECT FOR UPDATE and UPDATE scans prune but don't set the map
create table lk as select g as a, repeat('x', 100) as b from generate_series(1, 1000) g;
select count(*) from (select * from lk for update) s;
select pg_relation_size('lk', 'vm') as vm;
update lk set a = a where a < 0;
select pg_relation_size('lk', 'vm') as vm;
vacuum lk;
select relallvisible from pg_class where relname = 'lk';
-- n_dead_tup: pruning takes off what it removed for good
select pg_stat_force_next_flush();
select relname, n_dead_tup from pg_stat_user_tables
  where relname in ('h', 'n', 'ff', 'lk', 'bl') order by 1;
-- conflicts with a HOT-updated row: the live member of its chain
create table ex (r int4range, note text, exclude using gist (r with &&));
insert into ex values ('[1,10)', 'a'), ('[20,30)', 'b');
update ex set note = 'aa' where r = '[1,10)';
update ex set note = 'aaa' where r = '[1,10)';
select ctid, * from ex order by r;
insert into ex values ('[5,6)', 'c');
insert into ex values ('[5,6)', 'c') on conflict do nothing;
select ctid, * from ex order by r;
create table ub (id int primary key, v text);
insert into ub values (1, 'x');
update ub set v = 'y';
insert into ub values (1, 'z') on conflict (id) do update set v = excluded.v;
update ub set v = 'w';
insert into ub values (1, 'q') on conflict (id) do update set v = ub.v || excluded.v returning ctid, *;
insert into ub values (1, 'q');
select ctid, * from ub;
-- P2-18 (copy2): the page an AFTER ROW trigger's row is on stays pinned
-- while the trigger runs, so the trigger's own scan doesn't prune it
CREATE TEMP TABLE x (a serial, b int, c text not null default 'stuff', d text, e text);
CREATE FUNCTION fn_x_before () RETURNS TRIGGER AS '
  BEGIN
		NEW.e := ''before trigger fired''::text;
		return NEW;
	END;
' LANGUAGE plpgsql;

CREATE FUNCTION fn_x_after () RETURNS TRIGGER AS '
  BEGIN
		UPDATE x set e=''after trigger fired'' where c=''stuff'';
		return NULL;
	END;
' LANGUAGE plpgsql;

CREATE TRIGGER trg_x_after AFTER INSERT ON x
FOR EACH ROW EXECUTE PROCEDURE fn_x_after();

CREATE TRIGGER trg_x_before BEFORE INSERT ON x
FOR EACH ROW EXECUTE PROCEDURE fn_x_before();
COPY x (a, b, c, d, e) from stdin;
9999	\N	\\N	\NN	\N
10000	21	31	41	51
\.

COPY x (b, d) from stdin;
1	test_1
\.

COPY x (b, d) from stdin;
2	test_2
3	test_3
4	test_4
5	test_5
\.

COPY x (a, b, c, d, e) from stdin;
10001	22	32	42	52
10002	23	33	43	53
10003	24	34	44	54
10004	25	35	45	55
10005	26	36	46	56
\.
COPY x (b, c, d, e) from stdin delimiter ',' null 'x';
x,45,80,90
x,\x,\\x,\\\x
x,\,,\\\,,\\
\.

COPY x from stdin WITH DELIMITER AS ';' NULL AS '';
3000;;c;;
\.

COPY x from stdin WITH DELIMITER AS ':' NULL AS E'\\X' ENCODING 'sql_ascii';
4000:\X:C:\X:\X
4001:1:empty::
4002:2:null:\X:\X
4003:3:Backslash:\\:\\
4004:4:BackslashX:\\X:\\X
4005:5:N:\N:\N
4006:6:BackslashN:\\N:\\N
4007:7:XX:\XX:\XX
4008:8:Delimiter:\::\:
\.
COPY x from stdin WHERE a = 50004;
50003	24	34	44	54
50004	25	35	45	55
50005	26	36	46	56
\.

COPY x from stdin WHERE a > 60003;
60001	22	32	42	52
60002	23	33	43	53
60003	24	34	44	54
60004	25	35	45	55
60005	26	36	46	56
\.

COPY x from stdin WHERE NOT (a < 70003);
70001	22	32	42	52
70002	23	33	43	53
70003	24	34	44	54
\.
select ctid, a, e from x;
