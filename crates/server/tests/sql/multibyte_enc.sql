-- P1-346c: text stored in a multibyte non-UTF8 database encoding (EUC_JP):
-- on-disk bytes, character vs byte functions, input outside the encoding.
SET client_encoding TO 'UTF8';
SHOW server_encoding;
SELECT 'あいう漢字ｱｲｳ' AS v, length('あいう漢字ｱｲｳ'), octet_length('あいう漢字ｱｲｳ'), bit_length('あ'), md5('あ漢');
SELECT ascii('あ'), ascii('ｱ'), ascii('é'), chr(42146), chr(36529), chr(1), octet_length(chr(42146));
SELECT chr(256);
SELECT chr(40000);
SELECT chr(0);
SELECT '€uro';
SELECT U&'\20AC';
SELECT U&'\3042', U&'\FF71';
SELECT E'\xa4\xa2', E'\x8e\xb1';
SELECT E'\xa4';
SELECT substr('あいう漢字', 2, 3), position('う' in 'あいう漢字'), overlay('あいう' placing 'x' from 2), reverse('あいう'), lpad('あ', 4, 'ｱ'), left('漢字かな', 2), right('漢字かな', 1);
SELECT convert_to('あ漢ｱ', 'UTF8'), convert_to('あ漢ｱ', 'EUC_JP'), convert_to('あ漢ｱ', 'SJIS'), convert_from('\xa4a2'::bytea, 'EUC_JP'), convert_from('\x82a0'::bytea, 'SJIS'), convert_from('\xe38182'::bytea, 'UTF8');
SELECT convert_to('é', 'EUC_JP'), convert_to('é', 'SJIS');
SELECT convert_from('\xa4'::bytea, 'EUC_JP');
SELECT convert_from('\x82'::bytea, 'SJIS');
SELECT convert_from('\xe38'::bytea, 'UTF8');
SELECT convert('\xa4a2'::bytea, 'EUC_JP', 'SJIS'), convert('\x82a0'::bytea, 'SJIS', 'EUC_JP'), convert('\xa4a2'::bytea, 'EUC_JP', 'UTF8');
SELECT 'あ'::bytea, 'あ漢'::text::bytea, encode('あ'::bytea, 'hex'), pg_column_size('あ漢'::text);
SELECT 'あ' LIKE '_', 'あい' LIKE 'あ_', 'あいう' ~ 'あ.う', 'ｱ' LIKE '_';
CREATE EXTENSION pageinspect;
CREATE TABLE t (a text, b varchar(10), c char(5), d name, e json);
INSERT INTO t VALUES ('あいう', '漢字', 'ｱ', 'なまえ', '{"k": "あ"}'), ('zebra', 'a', 'b', 'c', '1'), ('漢字かな', 'x', 'y', 'z', '"ｱ"');
INSERT INTO t VALUES ('abc', 'ABC', 'é', 'ü', '"é"');
CREATE INDEX ti ON t (a);
CREATE INDEX tb ON t (b, d);
SELECT lp, t_data FROM heap_page_items(get_raw_page('t', 0));
SELECT itemoffset, data FROM bt_page_items('ti', 1);
SELECT itemoffset, data FROM bt_page_items('tb', 1);
SELECT * FROM t ORDER BY a;
SELECT a FROM t WHERE a = 'あいう';
SET enable_seqscan = off;
SELECT a FROM t WHERE a > 'a' ORDER BY a;
SELECT b, d FROM t WHERE b = '漢字' AND d = 'なまえ';
RESET enable_seqscan;
SELECT a, length(a), octet_length(a), octet_length(b), octet_length(c), octet_length(d::text), e->>'k' FROM t ORDER BY a;
SELECT min(a), max(a), string_agg(a, ',' ORDER BY a) FROM t;
SELECT a FROM t WHERE a LIKE '%い%' OR a ~ '^漢.かな$' ORDER BY a;
INSERT INTO t (a) VALUES ('€');
INSERT INTO t (a) SELECT repeat('あ', 3000);
SELECT length(a), octet_length(a), pg_column_size(a) FROM t WHERE length(a) > 100;
UPDATE t SET b = 'ｱｲ' WHERE a = 'zebra';
SELECT lp, t_data FROM heap_page_items(get_raw_page('t', 0)) WHERE t_data IS NOT NULL AND length(t_data) < 100;
COPY t (a, b) TO STDOUT;
COPY (SELECT a FROM t WHERE length(a) < 100 ORDER BY a) TO STDOUT (FORMAT csv, ENCODING 'UTF8');
COPY (SELECT a FROM t WHERE length(a) < 100 ORDER BY a) TO STDOUT (FORMAT csv, ENCODING 'SJIS');
CREATE TABLE c (a text);
COPY c FROM STDIN;
あい vu
\.
COPY c FROM STDIN;
€ is not there
\.
SELECT a, octet_length(a) FROM c;
SET client_encoding = 'SJIS';
SELECT 'x';
SET client_encoding = 'EUC_JP';
SELECT 'x';
SET client_encoding = 'LATIN1';
SET client_encoding = 'EUC_KR';
SET client_encoding = 'MULE_INTERNAL';
SET client_encoding = 'SQL_ASCII';
SET client_encoding = 'UTF8';
CREATE FUNCTION fあ() RETURNS text LANGUAGE sql AS $$ SELECT 'あ漢'::text $$;
SELECT fあ();
SELECT proname, octet_length(prosrc) FROM pg_proc WHERE proname = 'fあ';
COMMENT ON TABLE t IS '表';
SELECT obj_description('t'::regclass);
CREATE TABLE "表" ("列" text);
SELECT relname FROM pg_class WHERE relname = '表';
SELECT attname FROM pg_attribute WHERE attrelid = '"表"'::regclass AND attnum > 0;
-- P1-350a: text nested in arrays, composites, domains, jsonb, tsvector
-- (composite rows are compared by length and by the bytes of their text:
-- a composite datum carries a per-server attribute version)
SET client_encoding TO 'UTF8';
CREATE TYPE nc AS (a text, b int, c varchar, d name);
CREATE DOMAIN dt AS text;
CREATE DOMAIN dnc AS nc;
CREATE TABLE n (id int, ar text[], nm name[], vc varchar[], dm dt, js jsonb, ts tsvector, dar dt[]);
CREATE TABLE ncomp (id int, cp nc, nca nc[], dd dnc);
INSERT INTO n VALUES (1, ARRAY['日本語', '漢字', NULL, 'x'], ARRAY['あい'::name, 'ｱｲ'], ARRAY['字'::varchar], 'あ',
  '{"あ": "漢", "z": ["字", {"漢字": "x", "b": null}], "漢": "い"}', '''あ'':1 ''い'':2 ''漢'':3 ''え'':4 ''zebra'':5', ARRAY['あ'::dt, '漢']);
INSERT INTO n VALUES (2, ARRAY[['あ', '漢'], ['a', 'b']], NULL, NULL, NULL, '"あ"', NULL, NULL);
INSERT INTO ncomp VALUES (1, ROW('あ', 1, '漢', 'ｱ'), ARRAY[ROW('字', 2, 'い', 'う')::nc, NULL, ROW('plain', 3, 'x', 'y')::nc], ROW('漢', 4, 'あ', 'い')::dnc);
SELECT lp, t_data FROM heap_page_items(get_raw_page('n', 0));
SELECT lp, length(t_data), position('\xa4a2'::bytea in t_data) > 0, position('\xe38182'::bytea in t_data) > 0, position('\xb4c1'::bytea in t_data) > 0, position('\xe6bca2'::bytea in t_data) > 0, position('\x8eb1'::bytea in t_data) > 0 FROM heap_page_items(get_raw_page('ncomp', 0));
SELECT * FROM n ORDER BY id;
SELECT * FROM ncomp;
SELECT ar[2], octet_length(ar[2]), length(ar[1]), octet_length(dm), js->>'あ', js->'z'->1->>'漢字', ts @@ 'あ'::tsquery, dar[1] FROM n WHERE id = 1;
SELECT octet_length((cp).a), octet_length((cp).d::text), (nca[1]).c, octet_length((nca[1]).a), (dd).a FROM ncomp;
SELECT jsonb_object_keys(js) FROM n WHERE id = 1;
SELECT lexeme, positions FROM n, unnest(ts) WHERE id = 1;
SELECT ar, js FROM n WHERE ar @> ARRAY['漢字'] AND js ? 'あ';
UPDATE n SET ar = ar || '語', js = js || '{"語": "ｱ"}', ts = ts || '''語''' WHERE id = 1;
UPDATE ncomp SET cp = ROW('語', 5, '語', '語'), nca = nca || ROW('語', 1, '語', '語')::nc;
SELECT lp, t_data FROM heap_page_items(get_raw_page('n', 0));
SELECT lp, length(t_data), position('\xb8ec'::bytea in t_data) > 0, position('\xe8aa9e'::bytea in t_data) > 0 FROM heap_page_items(get_raw_page('ncomp', 0));
SELECT ar, js, ts FROM n WHERE id = 1;
SELECT cp, nca FROM ncomp;
INSERT INTO n (id, ar) VALUES (3, ARRAY['€']);
INSERT INTO n (id, js) VALUES (4, '{"€": 1}');
INSERT INTO ncomp (id, cp) VALUES (2, ROW('€', 1, 'x', 'y'));
