-- P1-346b: text stored in a single-byte database encoding (LATIN1, WIN1252):
-- on-disk bytes (heap, btree, TOAST, catalogs), byte functions, input that
-- doesn't exist in the encoding, C-collation byte order, LIKE/regex, COPY.
SET client_encoding TO 'UTF8';
SHOW server_encoding;
SELECT 'café Ünïcødé' AS v, length('café'), octet_length('café Ünïcødé'), bit_length('é'), md5('café');
SELECT ascii('é'), ascii('€'), chr(233), chr(128), chr(255), octet_length(chr(233));
SELECT chr(256);
SELECT chr(0);
SELECT '€uro' AS euro, octet_length('€uro');
SELECT 'Ā';
SELECT U&'\0100';
SELECT E'Ā';
SELECT U&'\20AC';
SELECT E'\xe9', E'\200', octet_length(E'\xe9');
SELECT convert_to('café', 'UTF8'), convert_to('café', 'LATIN1'), convert_from('\xc3a9'::bytea, 'UTF8'), convert_from('\xe9'::bytea, 'LATIN1');
SELECT convert_from('\xc480'::bytea, 'UTF8');
SELECT convert_from('\x80'::bytea, 'WIN1252');
SELECT convert_to('é', 'SQL_ASCII'), convert_from('\xe9'::bytea, 'SQL_ASCII');
SELECT convert('\xe9'::bytea, 'LATIN1', 'WIN1252');
SELECT 'é'::bytea, 'café'::text::bytea, encode('café'::bytea, 'hex'), 'é'::"char", pg_column_size('café'::text);
SELECT 'é' LIKE '_', 'é' ILIKE 'É', 'café' LIKE 'caf_', 'café' ~ 'caf.$', 'ÉCOLE' ~* 'école', lower('ÉCOLE'), upper('école');
SELECT substr('café', 4, 1), position('é' in 'café'), overlay('café' placing 'e' from 4), reverse('café'), lpad('é', 3, 'ü');
CREATE EXTENSION pageinspect;
CREATE TABLE t (a text, b varchar(10), c char(5), d name, e json);
INSERT INTO t VALUES ('café', 'ñandú', 'é', 'naïve', '{"k": "é"}'), ('zebra', 'a', 'b', 'c', '1'), ('Ünïcødé', 'x', 'y', 'z', '"ü"');
INSERT INTO t VALUES ('€uro', '„q“', 'š', 'žár', '"€"');
CREATE INDEX ti ON t (a);
CREATE INDEX tb ON t (b, d);
SELECT lp, t_data FROM heap_page_items(get_raw_page('t', 0));
SELECT itemoffset, data FROM bt_page_items('ti', 1);
SELECT itemoffset, data FROM bt_page_items('tb', 1);
SELECT * FROM t ORDER BY a;
SELECT a FROM t WHERE a = 'café';
SET enable_seqscan = off;
SELECT a FROM t WHERE a > 'a' ORDER BY a;
SELECT b, d FROM t WHERE b = 'ñandú' AND d = 'naïve';
RESET enable_seqscan;
SELECT a, octet_length(a), octet_length(b), octet_length(c), octet_length(d::text), e->>'k' FROM t ORDER BY a;
SELECT min(a), max(a), string_agg(a, ',' ORDER BY a) FROM t;
SELECT a FROM t WHERE a LIKE '%é%' OR a ILIKE 'üNÏ%' OR a ~ '^.uro$' ORDER BY a;
INSERT INTO t (a) VALUES ('Ā');
INSERT INTO t (a) SELECT repeat('é', 3000);
SELECT length(a), octet_length(a), pg_column_size(a) FROM t WHERE length(a) > 100;
UPDATE t SET b = 'ü' WHERE a = 'zebra';
SELECT lp, t_data FROM heap_page_items(get_raw_page('t', 0)) WHERE t_data IS NOT NULL AND length(t_data) < 100;
COPY t (a, b) TO STDOUT;
COPY (SELECT a FROM t WHERE length(a) < 100 ORDER BY a) TO STDOUT (FORMAT csv, ENCODING 'UTF8');
CREATE TABLE c (a text);
COPY c FROM STDIN;
déjà vu
\.
COPY c FROM STDIN;
ā is not there
\.
SELECT a, octet_length(a) FROM c;
SET client_encoding = 'WIN1252';
SET client_encoding = 'LATIN2';
SET client_encoding = 'EUC_JP';
SET client_encoding = 'MULE_INTERNAL';
SET client_encoding = 'SQL_ASCII';
SET client_encoding = 'UTF8';
CREATE FUNCTION fé() RETURNS text LANGUAGE sql AS $$ SELECT 'é ü'::text $$;
SELECT fé();
SELECT proname, octet_length(prosrc) FROM pg_proc WHERE proname = 'fé';
COMMENT ON TABLE t IS 'tablé';
SELECT obj_description('t'::regclass);
CREATE TABLE "tablé" ("colé" text);
SELECT relname FROM pg_class WHERE relname LIKE 'tabl%';
SELECT attname FROM pg_attribute WHERE attrelid = '"tablé"'::regclass AND attnum > 0;
CREATE VIEW vé AS SELECT 'é'::text AS x;
SELECT * FROM vé;
SELECT pg_get_viewdef('vé');
-- P1-350a: text nested in arrays, composites, domains, jsonb, tsvector
-- (a composite datum carries a per-server attribute version, so those
-- rows are compared by length and by the bytes of their text)
SET client_encoding TO 'UTF8';
CREATE TYPE nc AS (a text, b int, c varchar, d name);
CREATE DOMAIN dt AS text;
CREATE DOMAIN dnc AS nc;
CREATE TABLE n (id int, ar text[], nm name[], vc varchar[], dm dt, js jsonb, ts tsvector, dar dt[]);
CREATE TABLE ncomp (id int, cp nc, nca nc[], dd dnc);
INSERT INTO n VALUES (1, ARRAY['café', 'ñandú', NULL, 'x'], ARRAY['naïve'::name, 'zé'], ARRAY['ü'::varchar], 'ü',
  '{"é": "ü", "z": ["ñ", {"éé": "x", "b": null}], "ü": "é"}', '''café'':1 ''ñandú'':2 ''über'':3 ''ça'':4 ''zebra'':5', ARRAY['é'::dt, 'ü']);
INSERT INTO n VALUES (2, ARRAY[['é', 'ü'], ['a', 'b']], NULL, NULL, NULL, '"é"', NULL, NULL);
INSERT INTO ncomp VALUES (1, ROW('é', 1, 'ü', 'ñ'), ARRAY[ROW('é', 2, 'ö', 'å')::nc, NULL, ROW('plain', 3, 'x', 'y')::nc], ROW('ü', 4, 'é', 'ö')::dnc);
SELECT lp, t_data FROM heap_page_items(get_raw_page('n', 0));
SELECT lp, length(t_data), position('\xe9'::bytea in t_data) > 0, position('\xc3a9'::bytea in t_data) > 0, position('\xf1'::bytea in t_data) > 0, position('\xc3b1'::bytea in t_data) > 0, position('\xfc'::bytea in t_data) > 0 FROM heap_page_items(get_raw_page('ncomp', 0));
SELECT * FROM n ORDER BY id;
SELECT * FROM ncomp;
SELECT ar[2], octet_length(ar[2]), octet_length(dm), js->>'é', js->'z'->1->>'éé', ts @@ 'café'::tsquery, dar[1] FROM n WHERE id = 1;
SELECT octet_length((cp).a), octet_length((cp).d::text), (nca[1]).c, octet_length((nca[1]).a), (dd).a FROM ncomp;
SELECT jsonb_object_keys(js) FROM n WHERE id = 1;
SELECT lexeme, positions FROM n, unnest(ts) WHERE id = 1;
SELECT ar, js FROM n WHERE ar @> ARRAY['café'] AND js ? 'é';
UPDATE n SET ar = ar || 'ß', js = js || '{"ß": "ö"}', ts = ts || '''ß''' WHERE id = 1;
UPDATE ncomp SET cp = ROW('ß', 5, 'ß', 'ß'), nca = nca || ROW('ß', 1, 'ß', 'ß')::nc;
SELECT lp, t_data FROM heap_page_items(get_raw_page('n', 0));
SELECT lp, length(t_data), position('\xdf'::bytea in t_data) > 0, position('\xc39f'::bytea in t_data) > 0 FROM heap_page_items(get_raw_page('ncomp', 0));
SELECT ar, js, ts FROM n WHERE id = 1;
SELECT cp, nca FROM ncomp;
INSERT INTO n (id, ar) VALUES (3, ARRAY['€']);
INSERT INTO n (id, js) VALUES (4, '{"€": 1}');
INSERT INTO ncomp (id, cp) VALUES (2, ROW('€', 1, 'x', 'y'));
