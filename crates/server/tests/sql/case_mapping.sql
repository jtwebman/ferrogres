-- P1-325: lower/upper/initcap, ILIKE, ~*, (?i) and citext follow the
-- database's ctype (libc UTF-8, C, builtin C.UTF-8 / PG_UNICODE_FAST).
-- Run in each of those databases.
CREATE TEMP TABLE s (i int, t text);
INSERT INTO s VALUES
 (1, 'Straße STRASSE'), (2, 'ÄÖÜ äöü ÉCOLE élan'), (3, 'İstanbul ıI iİ'),
 (4, 'ΣΑΣ ΟΔΟΣ σας'), (5, 'ﬁﬂ ǅ ǆ Ǆ ǈ'), (6, 'ǰ ŉ ẞ ß'),
 (7, 'ÀÉÎÕÜ Ǆemo'), (8, 'ὈΔΥΣΣΕΎΣ'), (9, 'ΆΈΉ ᾳ ᾼ'), (10, 'Привет МИР'),
 (11, 'hello WORLD 123abc'), (12, 'a1b2 c-d_e é1É');
SELECT i, lower(t), upper(t), initcap(t) FROM s ORDER BY i;
SELECT i, lower(t COLLATE "C"), upper(t COLLATE "C"), initcap(t COLLATE "C") FROM s ORDER BY i;
SELECT i, lower(t COLLATE "POSIX"), upper(t COLLATE "POSIX") FROM s ORDER BY i;
SELECT i, lower(t COLLATE "C.UTF-8"), upper(t COLLATE "C.UTF-8"), initcap(t COLLATE "C.UTF-8") FROM s ORDER BY i;
SELECT i, lower(t COLLATE "en_US.UTF-8"), upper(t COLLATE "en_US.UTF-8"), initcap(t COLLATE "en_US.UTF-8") FROM s ORDER BY i;
SELECT i, t ILIKE 'straße%', t ILIKE '%ÄÖÜ%', t ILIKE '%école%', t ILIKE 'İ%', t ILIKE '%σας',
       t ILIKE '%ǆ%', t NOT ILIKE '%ÉLAN' FROM s ORDER BY i;
SELECT i, t ILIKE '%ÄÖÜ%' COLLATE "C", t ILIKE '%ÄÖÜ%' COLLATE "C.UTF-8" FROM s ORDER BY i;
SELECT i, t ~* 'straße', t ~* 'äöü', t ~* 'ÉCOLE', t ~* 'ΣΑΣ', t ~* '[а-я]+ мир', t ~* '(?i)ǆ' FROM s ORDER BY i;
SELECT i, t ~ '(?i)äöü', t ~ '(?i:ÉCOLE) élan', t ~ '\w+ \w+', t ~ '[[:alpha:]]+ [[:upper:]]+',
       t ~ '[[:lower:]]é', t ~* '^[[:alpha:]ß]+' FROM s ORDER BY i;
SELECT i, t ~* 'äöü' COLLATE "C", t ~ '[[:alpha:]]+ [[:upper:]]+' COLLATE "C",
       t ~* 'äöü' COLLATE "C.UTF-8" FROM s ORDER BY i;
SELECT i, regexp_replace(t, '(?i)é', '*', 'g'), regexp_match(t, '(?i)(ä)(ö)') FROM s ORDER BY i;
SELECT i, 'Ä' ~* 'ä', 'ä' ~* 'Ä', 'İ' ~* 'i', 'ß' ~* 'ẞ', 'ǅ' ~* 'ǆ', 'ǅ' ~* 'Ǆ' FROM s WHERE i = 1;
SELECT i, t FROM s WHERE lower(t) = 'äöü äöü école élan';
SELECT i, t FROM s WHERE t ILIKE 'ÄÖÜ%' ORDER BY i;

-- indexes on lower(col) agree with a seq scan
CREATE TABLE ci (a text);
INSERT INTO ci SELECT t FROM s;
INSERT INTO ci VALUES ('ÄÖÜ'), ('äöü'), ('Äöü');
CREATE INDEX ci_lower ON ci (lower(a));
CREATE INDEX ci_upper ON ci (upper(a));
SET enable_seqscan = off;
SELECT a FROM ci WHERE lower(a) = 'äöü' ORDER BY a COLLATE "C";
SELECT a FROM ci WHERE upper(a) = 'ÄÖÜ' ORDER BY a COLLATE "C";
SET enable_seqscan = on;
SET enable_indexscan = off; SET enable_bitmapscan = off;
SELECT a FROM ci WHERE lower(a) = 'äöü' ORDER BY a COLLATE "C";
SELECT a FROM ci WHERE upper(a) = 'ÄÖÜ' ORDER BY a COLLATE "C";
RESET enable_indexscan; RESET enable_bitmapscan;
DROP TABLE ci;

-- citext
CREATE EXTENSION citext;
CREATE TABLE cx (id int, c citext);
INSERT INTO cx SELECT i, t FROM s;
INSERT INTO cx VALUES (20, 'ÄÖÜ'), (21, 'äöü'), (22, 'STRASSE'), (23, 'straße'), (24, 'İ'), (25, 'i'),
  (26, 'ǅ'), (27, 'ǆ'), (28, 'Ǆ'), (29, 'ΣΑΣ'), (30, 'σασ'), (31, 'σας');
SELECT 'ÄÖÜ'::citext = 'äöü'::citext, 'STRASSE'::citext = 'straße'::citext, 'İ'::citext = 'i'::citext,
  'ǅ'::citext = 'ǆ'::citext, 'ǅ'::citext = 'Ǆ'::citext, 'ΣΑΣ'::citext = 'σας'::citext,
  'ΣΑΣ'::citext = 'σασ'::citext, 'ÄÖÜ'::citext < 'äöü'::citext, sign(citext_cmp('Ä', 'ä'));
SELECT id FROM cx WHERE c = 'ÄÖÜ' ORDER BY id;
SELECT count(*) FROM cx WHERE id >= 20 GROUP BY c ORDER BY min(id);
SELECT count(DISTINCT c) FROM cx WHERE id >= 20;
CREATE INDEX cx_btree ON cx (c);
CREATE INDEX cx_hash ON cx USING hash (c);
SET enable_seqscan = off;
SELECT id FROM cx WHERE c = 'äöü' ORDER BY id;
SELECT id FROM cx WHERE c = 'ǆ' ORDER BY id;
RESET enable_seqscan;
SELECT id FROM cx WHERE c ILIKE 'äöü%' ORDER BY id;
SELECT id FROM cx WHERE c ~* 'äöü' ORDER BY id;
SELECT lower(c), upper(c) FROM cx WHERE id BETWEEN 20 AND 31 ORDER BY id;
-- (libc collation order of citext is not covered)

-- P1-327: pg_trgm word characters and lowercasing (the database ctype)
CREATE EXTENSION pg_trgm;
SELECT i, show_trgm(t) FROM s ORDER BY i;
SELECT show_trgm('ÄÖÜ café'), show_trgm('École élan'), show_trgm('Привет МИР');
SELECT similarity('ÄÖÜ', 'äöü'), similarity('Café', 'CAFÉ'), similarity('École', 'ecole'),
  word_similarity('élan', 'ÉLAN vital'), strict_word_similarity('élan', 'ÉLAN vital'),
  'äöü' % 'ÄÖÜ', 'Привет' <-> 'привет', 'ǅ' % 'ǆ';
CREATE TABLE tg (id int, t text);
INSERT INTO tg SELECT i, t FROM s;
INSERT INTO tg VALUES (20, 'ÄÖÜ'), (21, 'äöü'), (22, 'École élan'), (23, 'ÉCOLE'), (24, 'café');
CREATE INDEX tg_gin ON tg USING gin (t gin_trgm_ops);
SET enable_seqscan = off;
SELECT id FROM tg WHERE t % 'äöü' ORDER BY id;
SELECT id FROM tg WHERE t ILIKE '%école%' ORDER BY id;
SELECT id FROM tg WHERE t LIKE 'École%' ORDER BY id;
RESET enable_seqscan;
DROP INDEX tg_gin;
CREATE INDEX tg_gist ON tg USING gist (t gist_trgm_ops);
SET enable_seqscan = off;
SELECT id FROM tg WHERE t % 'äöü' ORDER BY id;
SELECT id FROM tg WHERE t ILIKE '%école%' ORDER BY id;
SELECT id, t <-> 'ÉCOLE' AS d FROM tg ORDER BY d, id LIMIT 3;
RESET enable_seqscan;

-- jsonpath string methods use the default collation
SELECT jsonb_path_query(to_jsonb(t), '$.lower()') FROM s ORDER BY i;
SELECT jsonb_path_query(to_jsonb(t), '$.upper()') FROM s ORDER BY i;
SELECT jsonb_path_query(to_jsonb(t), '$.initcap()') FROM s ORDER BY i;
SELECT jsonb_path_query('["ÄÖÜ", "École"]', '$[*].lower()'),
  jsonb_path_query('["äöü", "straße"]', '$[*].upper()');
