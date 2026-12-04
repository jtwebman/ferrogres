-- P1-215: regex ctype per collation (builtin C.UTF-8 / PG_UNICODE_FAST vs C).
SET client_encoding TO UTF8;
SELECT 'Δ' ~* '[γ-λ]' COLLATE PG_C_UTF8 AS a, 'δ' ~* '[Γ-Λ]' COLLATE PG_C_UTF8 AS b;
SELECT 'Δ' ~* '[γ-λ]' COLLATE PG_UNICODE_FAST AS a, 'δ' ~* '[Γ-Λ]' COLLATE PG_UNICODE_FAST AS b;
SELECT 'Δ' ~* '[γ-λ]' COLLATE "C" AS c;
SELECT 'É' ~* 'é' COLLATE PG_C_UTF8 AS a, 'É' ~* 'é' COLLATE "C" AS c;
SELECT '=' ~ '[[:punct:]]' COLLATE PG_C_UTF8 AS posix, '=' ~ '[[:punct:]]' COLLATE PG_UNICODE_FAST AS uni;
SELECT '൧' ~ '\d' COLLATE PG_C_UTF8 AS posix, '൧' ~ '\d' COLLATE PG_UNICODE_FAST AS uni;
SELECT 'é' ~ '^[[:alpha:]]$' COLLATE PG_C_UTF8 AS a, 'é' ~ '^[[:alpha:]]$' COLLATE "C" AS c;
SELECT 'Éa' ~ '^\w+$' COLLATE PG_UNICODE_FAST AS w, 'Éa' ~ '^\w+$' COLLATE "C" AS c;
SELECT 'É' ~ '[[:upper:]]' COLLATE PG_UNICODE_FAST AS u, 'é' ~ '[[:upper:]]' COLLATE PG_UNICODE_FAST AS l;
SELECT regexp_replace('ÀbÉ', 'é', 'x', 'ig' COLLATE PG_C_UTF8);
SELECT regexp_like('ÀB', 'àb', 'i' COLLATE PG_UNICODE_FAST);
