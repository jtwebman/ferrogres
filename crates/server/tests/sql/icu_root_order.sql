-- P1-244: ICU root collation order (UCA over CLDR root) over a large varied
-- string set: accents, case, punctuation, digits, CJK, emoji, Hangul,
-- combining marks, compatibility forms, implicit weights.
SET client_encoding TO UTF8;
CREATE TABLE icu_p (n int, p text);
INSERT INTO icu_p SELECT ord - 1, p FROM unnest(ARRAY[
  'a', 'A', 'b', 'B', 'c', 'C', 'e', 'E', 'é', 'É', 'è', 'ê', 'ë', 'z', 'Z',
  'ß', 'ss', 'SS', 'ẞ', 'æ', 'Æ', 'ø', 'Ø', 'å', 'Å', 'ł', 'Ł', 'œ', 'ñ', 'Ñ',
  'ç', 'ı', 'İ', 'i', 'I', 'ŉ', 'ð', 'þ', 'ĳ',
  E'é', E'å', E'ä', E'ộ', E'ộ', E'Ą',
  E'́', E'̀', E'̈́', E'á́', E'ִָ',
  'ﬁ', 'ﬀ', 'Ⅳ', '①', '²', 'Ａ', 'ａ', 'ǅ', 'ǆ', 'Ǆ', 'ℌ', 'ª',
  ' ', '-', '_', '.', ',', '!', '?', '''', '"', '(', ')', '@', '#', '&', '*',
  '/', '\', '·', '–', '—', E' ', E'\t', E'\n', '~', '^', '`', '|', ':', ';',
  '0', '1', '9', '10', '٣', '½', '¹', '𝟘',
  '$', '€', '£', '¥', '%', '+', '<', '=', '©', '°', '¤', '₿',
  'α', 'Α', 'ω', 'ά', 'б', 'Б', 'я', 'ё', 'Ё',
  'א', 'ب', 'ก', 'เก', 'ไข', 'क', 'कि', 'ক্ষ', 'ລ', 'ເລ',
  '一', '丁', '中', '日', '本', '𠀀', '﨎', '豈', '⺀', '㐀', '𪜀', '𰀀',
  'ㄅ', 'あ', 'ア', 'ｱ', 'ー', 'ゝ', 'が', E'が', 'カー',
  '가', '각', '나', '힣', 'ᄀ', 'ᅡ', 'ᆨ', 'ㄱ', E'각',
  '😀', '👍', '👍🏽', '❤', '❤️', '🇺🇸', '👨‍👩‍👧', '🀄', '♠',
  '𗀀', '𘠀', '𛅰', E'\U000E0080', E'\U0003FFFD', E'\U0010FFFD', E'﷐', E'�',
  E'', E'￿', E'￾', 'l·', 'L·', E'l·', E'​', E'­',
  E'ཱི', E'ྲཱ', E'ཀྵ', 'ǰ', E'ǰ', 'Ω', 'Ω'
]) WITH ORDINALITY u(p, ord);
SELECT count(*) FROM icu_p;
CREATE TABLE icu_t AS
  SELECT i AS id,
         (SELECT string_agg(p, '' ORDER BY k)
            FROM generate_series(0, i % 4) k
            JOIN icu_p ON n = abs(hashint4(i * 8 + k)) % 192) AS s
    FROM generate_series(1, 6000) i
  UNION ALL
  SELECT 10000 + n, p FROM icu_p;
SELECT count(*), count(DISTINCT s) FROM icu_t;

-- the order itself
SELECT id, s FROM icu_t ORDER BY s COLLATE "und-x-icu", id;

-- root-equivalent locales sort the same
SELECT c, count(*) FILTER (WHERE a <> b) AS moved FROM (
  SELECT 'en' AS c, row_number() OVER (ORDER BY s COLLATE "und-x-icu", id) a,
         row_number() OVER (ORDER BY s COLLATE "en-x-icu", id) b FROM icu_t
  UNION ALL
  SELECT 'de', row_number() OVER (ORDER BY s COLLATE "und-x-icu", id),
         row_number() OVER (ORDER BY s COLLATE "de-x-icu", id) FROM icu_t
  UNION ALL
  SELECT 'unicode', row_number() OVER (ORDER BY s COLLATE "und-x-icu", id),
         row_number() OVER (ORDER BY s COLLATE "unicode", id) FROM icu_t
  UNION ALL
  SELECT 'C', row_number() OVER (ORDER BY s COLLATE "und-x-icu", id),
         row_number() OVER (ORDER BY s COLLATE "C", id) FROM icu_t
) x GROUP BY c ORDER BY c;

-- comparison operators
SELECT count(*) FILTER (WHERE a.s < b.s COLLATE "und-x-icu") AS lt,
       count(*) FILTER (WHERE a.s <= b.s COLLATE "en-x-icu") AS le,
       count(*) FILTER (WHERE a.s > b.s COLLATE "en-x-icu") AS gt,
       count(*) FILTER (WHERE a.s >= b.s COLLATE "und-x-icu") AS ge,
       count(*) FILTER (WHERE a.s = b.s COLLATE "und-x-icu") AS eq
  FROM icu_t a, icu_t b WHERE a.id % 40 = 0 AND b.id % 37 = 0;
SELECT 'bbc' COLLATE "en-x-icu" > 'äbc', 'abc' COLLATE "en-x-icu" < 'ABC',
       E'é' COLLATE "und-x-icu" < E'é', 'a b' < 'a-b' COLLATE "en-x-icu";

-- min/max, ordered aggregates, DISTINCT, GROUP BY
SELECT min(s COLLATE "und-x-icu"), max(s COLLATE "und-x-icu") FROM icu_t;
SELECT min(s::char(10) COLLATE "en-x-icu"), max(s::varchar COLLATE "en-x-icu") FROM icu_t WHERE id < 500;
SELECT md5(string_agg(s, '|' ORDER BY s COLLATE "en-x-icu", id)) FROM icu_t;
SELECT DISTINCT s COLLATE "en-x-icu" AS s FROM icu_t ORDER BY 1 LIMIT 40;
SET enable_hashagg = off;
SELECT s COLLATE "und-x-icu" AS s, count(*) FROM icu_t GROUP BY 1 ORDER BY 1 DESC LIMIT 40;
RESET enable_hashagg;

-- btree index
CREATE INDEX icu_t_s ON icu_t (s COLLATE "en-x-icu");
SET enable_seqscan = off;
SET enable_bitmapscan = off;
SELECT id, s FROM icu_t WHERE s COLLATE "en-x-icu" BETWEEN 'b' AND 'c' ORDER BY s COLLATE "en-x-icu", id LIMIT 30;
SELECT count(*) FROM icu_t WHERE s COLLATE "en-x-icu" < 'm';
SELECT count(*) FROM icu_t WHERE s COLLATE "en-x-icu" > '中';
RESET enable_seqscan;
RESET enable_bitmapscan;

SELECT collname, collversion, pg_collation_actual_version(oid) FROM pg_collation
  WHERE collname IN ('und-x-icu', 'en-x-icu', 'sv-x-icu', 'unicode') ORDER BY 1;
