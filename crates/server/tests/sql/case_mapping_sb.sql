-- P1-337: single-byte encodings (LATIN1/LATIN2/LATIN9 with a libc ISO8859 ctype):
-- lower/upper/initcap, ILIKE, ~*, pg_trgm, citext and jsonpath use the per-byte
-- tolower/toupper/is* of the ctype (strlower_libc_sb etc.).
SET client_encoding TO 'UTF8';
CREATE FUNCTION ch(int) RETURNS text LANGUAGE sql IMMUTABLE AS $$
  SELECT convert_from(decode(lpad(to_hex($1), 2, '0'), 'hex'), current_setting('server_encoding')) $$;
CREATE TEMP TABLE s (i int, t text);
INSERT INTO s SELECT i, ch(i) || ch(i) || 'x ' || ch(i) FROM generate_series(160, 255) i;
INSERT INTO s VALUES
 (1, 'hello WORLD 123abc'), (2, 'a1b2 c-d_e ' || ch(233) || '1' || ch(201)),
 (3, ch(196) || ch(214) || ch(220) || ' ' || ch(228) || ch(246) || ch(252) || ' ' || ch(223)),
 (4, 'ISTANBUL ' || ch(221) || ch(253) || ch(222) || ch(254)),
 (5, ch(180) || ch(188) || ch(189) || ch(190) || ch(168) || ch(184) || ch(166) || ch(164));
SELECT i, encode(convert_to(t, current_setting('server_encoding')), 'hex'), encode(convert_to(lower(t), current_setting('server_encoding')), 'hex'),
       encode(convert_to(upper(t), current_setting('server_encoding')), 'hex'), encode(convert_to(initcap(t), current_setting('server_encoding')), 'hex')
  FROM s ORDER BY i;
SELECT i, lower(t), upper(t), initcap(t) FROM s ORDER BY i;
SELECT i, lower(t COLLATE "C"), upper(t COLLATE "C"), initcap(t COLLATE "C") FROM s ORDER BY i;
SELECT i, t ILIKE ch(233) || '%', t ILIKE '%' || ch(201) || '%', t ILIKE ch(228) || ch(246) || '%',
       t NOT ILIKE '%' || ch(223) FROM s ORDER BY i;
SELECT i, t ~* ch(233), t ~* ch(201) || '+', t ~ '(?i)' || ch(228), t ~ '\w+ \w+',
       t ~ '[[:alpha:]]+ [[:upper:]]', t ~ '[[:lower:]]' || ch(233), t ~ '[[:alnum:]]+$',
       t ~ '[[:punct:]]', t ~ '[[:space:]]', t ~ '[[:print:]]{3}' FROM s ORDER BY i;
SELECT i, regexp_replace(t, '(?i)' || ch(233), '*', 'g'), regexp_match(t, '(?i)(' || ch(228) || ')(' || ch(246) || ')') FROM s ORDER BY i;
SELECT i, regexp_split_to_array(t, '\W+'), substring(t from '\w+') FROM s ORDER BY i;
SELECT i FROM s WHERE lower(t) = lower(ch(201) || ch(201) || 'x ' || ch(201));
-- client encoding conversion of the same data
SET client_encoding TO 'UTF8';
SELECT i, t, lower(t), upper(t), initcap(t) FROM s ORDER BY i;
SELECT t FROM s WHERE i = 3;

CREATE EXTENSION citext;
CREATE TABLE ci (a citext);
INSERT INTO ci SELECT t FROM s;
SELECT i, t::citext = lower(t)::citext, t::citext = upper(t)::citext, t::citext < upper(t)::citext FROM s ORDER BY i;
SELECT count(*) FROM ci WHERE a = ch(201) || ch(201) || 'x ' || ch(233);
SELECT a FROM ci WHERE a = (ch(201) || ch(201) || 'x ' || ch(233))::citext ORDER BY 1;

CREATE EXTENSION pg_trgm;
SELECT i, similarity(t, upper(t)), word_similarity(ch(233), t), t % lower(t) FROM s ORDER BY i;
CREATE INDEX s_trgm ON ci USING gin (a gin_trgm_ops);
SET enable_seqscan = off;
SELECT count(*) FROM ci WHERE a LIKE '%' || ch(233) || '%';
SELECT count(*) FROM ci WHERE a ILIKE '%' || ch(201) || ch(201) || 'x%';
SELECT count(*) FROM ci WHERE a::text ~* (ch(228) || ch(246));
RESET enable_seqscan;

SELECT i, jsonb_path_query(to_jsonb(t), '$.lower()'), jsonb_path_query(to_jsonb(t), '$.upper()'),
       jsonb_path_query(to_jsonb(t), '$.initcap()') FROM s ORDER BY i;
SELECT i, jsonb_path_exists(to_jsonb(t), '$ ? (@ like_regex "\\w+" flag "i")') FROM s WHERE i > 190 ORDER BY i;
