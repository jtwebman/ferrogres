-- P1-245: ICU locale tailorings, -u- keywords, rules, nondeterministic
-- collations, ICU case mapping.
CREATE TABLE words (w text);
INSERT INTO words VALUES ('abc'), ('ABC'), ('äbc'), ('Äbc'), ('bbc'), ('zzz'),
  ('åsa'), ('öl'), ('ıi'), ('ii'), ('Iı'), ('çay'), ('cay'), ('dzz'), ('ñu'),
  ('nu'), ('oz'), ('Götz'), ('Goldmann'), ('Goethe'), ('A-21'), ('A-123'),
  ('A-9'), ('de-luge'), ('deanza'), ('coté'), ('côte'), ('cote'), ('côté'),
  ('chico'), ('cuna'), ('llama'), ('luz'), ('þorn'), ('thorn'), ('aa'), ('Zz');
SELECT string_agg(w, ' ' ORDER BY w COLLATE "sv-x-icu") FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "tr-x-icu") FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "da-x-icu") FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "es-x-icu") FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "fi-x-icu") FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "de-x-icu") FROM words;
CREATE COLLATION pb (provider = icu, locale = 'de-u-co-phonebk');
CREATE COLLATION trad (provider = icu, locale = 'es-u-co-trad');
CREATE COLLATION num (provider = icu, locale = 'en-u-kn');
CREATE COLLATION shifted (provider = icu, locale = 'und-u-ka-shifted');
CREATE COLLATION shifted4 (provider = icu, locale = 'und-u-ka-shifted-ks-level4');
CREATE COLLATION upper1 (provider = icu, locale = 'und-u-kf-upper');
CREATE COLLATION back (provider = icu, locale = 'fr-u-kb');
CREATE COLLATION lvl1 (provider = icu, locale = 'und-u-ks-level1', deterministic = false);
CREATE COLLATION lvl1c (provider = icu, locale = 'und-u-ks-level1-kc', deterministic = false);
CREATE COLLATION lvl2 (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
CREATE COLLATION rules1 (provider = icu, locale = '', rules = '&c < b < a');
CREATE COLLATION rules2 (provider = icu, locale = 'sv', rules = '&o << ö <<< Ö');
CREATE COLLATION rules3 (provider = icu, locale = '', rules = '&a <<< ''-'' &[before 1]b < x');
SELECT string_agg(w, ' ' ORDER BY w COLLATE pb) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE trad) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE num) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE shifted) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE shifted4) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE upper1) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE back) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE rules1) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE rules2) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE rules3, w) FROM words;
SELECT min(w COLLATE "C"), count(*) FROM words GROUP BY w COLLATE lvl1 ORDER BY 1;
SELECT count(DISTINCT w COLLATE lvl1c), count(DISTINCT w COLLATE lvl2) FROM words;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "C") FROM words WHERE w = 'COTE' COLLATE lvl1;
SELECT string_agg(w, ' ' ORDER BY w COLLATE "C") FROM words WHERE w LIKE 'c_t%' COLLATE lvl1;
SELECT replace('Côte cote COTE' COLLATE lvl1, 'cote', 'x'),
  strpos('xxCÔTE' COLLATE lvl1, 'cote'),
  split_part('aXbxc' COLLATE lvl2, 'x', 3);
SELECT 'a-b' = 'ab' COLLATE shifted, 'a-b' < 'ab' COLLATE shifted4;
CREATE COLLATION bad1 (provider = icu, locale = '', rules = '&a < ');
CREATE COLLATION bad2 (provider = icu, locale = 'und-u-ks-level9');
CREATE COLLATION bad3 (provider = icu, locale = '', rules = 'a < b');
SELECT upper('istanbul ıi' COLLATE "tr-x-icu"), lower('İSTANBUL Iİ' COLLATE "tr-x-icu"),
  upper('straße' COLLATE "en-x-icu"), lower('ΣΑΣ' COLLATE "el-x-icu"),
  initcap('hello wORLD' COLLATE "en-x-icu");
SELECT 'x' ~ 'x' COLLATE lvl1;
