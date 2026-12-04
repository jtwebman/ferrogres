-- P1-213: builtin-provider case mapping, conversions with combined characters
-- and GB18030 mapping functions, COMMENT ON CONVERSION, multibyte text functions.
SET client_encoding TO UTF8;

-- C.UTF-8: simple case mapping, no Final_Sigma
SELECT lower('ΑΣ' COLLATE PG_C_UTF8), upper('ǆ' COLLATE PG_C_UTF8), initcap('ǆxx ÁBC' COLLATE PG_C_UTF8);
SELECT upper('ß' COLLATE PG_C_UTF8), casefold('ẞ ß Σσς' COLLATE PG_C_UTF8);
-- PG_UNICODE_FAST: full case mapping, titlecase, Final_Sigma
SELECT lower('ΑΣ' COLLATE PG_UNICODE_FAST), lower('ΑΣΑ' COLLATE PG_UNICODE_FAST), lower('0Σ' COLLATE PG_UNICODE_FAST);
SELECT upper('ß ǆ' COLLATE PG_UNICODE_FAST), initcap('ǆxx sßs' COLLATE PG_UNICODE_FAST);
SELECT casefold('ẞ ß Ǆǅǆ İ' COLLATE PG_UNICODE_FAST);
-- default and C collations stay ASCII-only
SELECT lower('ÁBC' COLLATE "C"), upper('áb' COLLATE "C");
CREATE TABLE enc_case_t (t text COLLATE PG_UNICODE_FAST);
INSERT INTO enc_case_t VALUES ('ábc DÉF'), ('ǄxxǄ'), ('ΑΣ');
SELECT t, lower(t), upper(t), initcap(t), length(upper(t)) FROM enc_case_t ORDER BY t;
DROP TABLE enc_case_t;

-- conversions
SELECT convert_to(U&'\30AB\309A', 'EUC_JIS_2004'), convert_from('\xa5f7', 'EUC_JIS_2004') = U&'\30AB\309A';
SELECT convert_to(U&'\30AB', 'EUC_JIS_2004'), convert_to(U&'\00E6\0300', 'EUC_JIS_2004');
SELECT convert_from('\x82f5', 'SHIFT_JIS_2004') = U&'\304B\309A';
SELECT convert_to(U&'\FA2A', 'GB18030'), convert_from('\x84309c38', 'GB18030') = U&'\FA2A';
SELECT convert_to(U&'\+010000', 'GB18030'), convert_to(U&'\00E4\00F6', 'GB18030');
SELECT convert('\x666f6fefa8aa', 'UTF8', 'GB18030');
SELECT convert_to(U&'\30AB\309A', 'LATIN1');
SELECT convert_from('\x66e8b1ff6f6f', 'UTF8');
SELECT convert_from('\x666f6fe8b1', 'UTF8');
SELECT convert_to('foo' || chr(8364), 'LATIN1');

-- COMMENT ON CONVERSION
CREATE CONVERSION enc_case_conv FOR 'LATIN1' TO 'UTF8' FROM iso8859_1_to_utf8;
COMMENT ON CONVERSION enc_case_conv IS 'a comment';
SELECT obj_description(oid, 'pg_conversion') FROM pg_conversion WHERE conname = 'enc_case_conv';
COMMENT ON CONVERSION enc_case_conv IS NULL;
SELECT obj_description(oid, 'pg_conversion') FROM pg_conversion WHERE conname = 'enc_case_conv';
COMMENT ON CONVERSION enc_case_missing IS 'x';
DROP CONVERSION enc_case_conv;

-- multibyte text functions
SELECT length('café'), substring('café' FROM 4 FOR 1), reverse('café'), ascii('é'), ascii('€');
SELECT substring('€uro' FROM 2), left('€uro', 1), right('€uro', 3);
