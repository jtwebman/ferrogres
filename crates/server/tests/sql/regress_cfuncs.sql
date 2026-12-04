-- P1-157: Rust stand-ins for regress.so's C functions; run with -v regresslib=...
CREATE FUNCTION interpt_pp(path, path) RETURNS point
    AS :'regresslib' LANGUAGE C STRICT;
SELECT interpt_pp('[(0,0),(2,2)]', '[(0,2),(2,0)]');
SELECT interpt_pp('[(0,0),(1,1),(3,0)]', '[(0,2),(3,-1)]');
SELECT interpt_pp('[(0,0),(1,1)]', '[(5,5),(6,6)]');

CREATE FUNCTION test_pglz_compress(bytea) RETURNS bytea
    AS :'regresslib' LANGUAGE C STRICT;
CREATE FUNCTION test_pglz_decompress(bytea, int4, bool) RETURNS bytea
    AS :'regresslib' LANGUAGE C STRICT;
SELECT test_pglz_decompress(test_pglz_compress(decode(repeat('abcd', 100), 'escape')), 400, true)
    = decode(repeat('abcd', 100), 'escape') AS roundtrip_ok;
SELECT test_pglz_decompress(test_pglz_compress(decode(repeat('abcd', 100), 'escape')), 500, true);
SELECT test_pglz_decompress(test_pglz_compress(decode(repeat('abcd', 100), 'escape')), 100, true);
SELECT length(test_pglz_decompress('\x01'::bytea, 1024, false));
SELECT test_pglz_decompress('\x010300'::bytea, 1024, true);

CREATE FUNCTION test_enc_conversion(bytea, name, name, bool, validlen OUT int, result OUT bytea)
    AS :'regresslib' LANGUAGE C STRICT;
SELECT * FROM test_enc_conversion('\x666f6f'::bytea, 'utf8', 'latin1', false);
SELECT * FROM test_enc_conversion('\xc3a9'::bytea, 'utf8', 'latin1', false);
SELECT * FROM test_enc_conversion('\x61e9'::bytea, 'latin1', 'utf8', false);
SELECT * FROM test_enc_conversion('\x61c3'::bytea, 'utf8', 'utf8', true);
SELECT * FROM test_enc_conversion('\x61c3'::bytea, 'utf8', 'utf8', false);
SELECT * FROM test_enc_conversion('\x61e282ac62'::bytea, 'utf8', 'latin1', true);
SELECT * FROM test_enc_conversion('\x61e282ac62'::bytea, 'utf8', 'latin1', false);
SELECT * FROM test_enc_conversion('\x6100'::bytea, 'utf8', 'latin1', true);
SELECT * FROM test_enc_conversion('\x61'::bytea, 'nope', 'latin1', true);

CREATE FUNCTION test_bytea_to_text(bytea) RETURNS text
    AS :'regresslib' LANGUAGE C STRICT;
CREATE FUNCTION test_mblen_func(text, text, text, int) RETURNS int
    AS :'regresslib' LANGUAGE C STRICT;
CREATE FUNCTION test_valid_server_encoding(text) RETURNS boolean
    AS :'regresslib' LANGUAGE C STRICT;
SELECT test_mblen_func('pg_mblen_unbounded', 'UTF8', 'caf' || test_bytea_to_text('\xc3'), 3);
SELECT test_mblen_func('pg_mblen_with_len', 'UTF8', 'caf' || test_bytea_to_text('\xc3'), 3);
SELECT test_mblen_func('pg_mblen_range', 'UTF8', 'caf' || test_bytea_to_text('\xc3'), 3);
SELECT test_mblen_func('pg_encoding_mblen', 'GB18030', 'caf' || test_bytea_to_text('\xc300') || 'dcba', 3);
SELECT test_mblen_func('pg_mblen_cstr', 'UTF8', 'caf' || test_bytea_to_text('\xc300') || 'dcba', 3);
SELECT test_valid_server_encoding('UTF8'), test_valid_server_encoding('SJIS'),
       test_valid_server_encoding('nope');

CREATE FUNCTION widget_in(cstring) RETURNS widget
    AS :'regresslib' LANGUAGE C STRICT IMMUTABLE;
CREATE FUNCTION widget_out(widget) RETURNS cstring
    AS :'regresslib' LANGUAGE C STRICT IMMUTABLE;
CREATE TYPE widget (internallength = 24, input = widget_in, output = widget_out,
                    alignment = double);
CREATE FUNCTION int44in(cstring) RETURNS city_budget
    AS :'regresslib' LANGUAGE C STRICT IMMUTABLE;
CREATE FUNCTION int44out(city_budget) RETURNS cstring
    AS :'regresslib' LANGUAGE C STRICT IMMUTABLE;
CREATE TYPE city_budget (internallength = 16, input = int44in, output = int44out,
                         element = int4);
SELECT '(1,2,3)'::widget, '(0.5,-2.25,1e3)'::widget;
SELECT '(1,2)'::widget;
SELECT '1, 2, 3, 4'::city_budget, '7'::city_budget, '1,2'::city_budget, ''::city_budget;

CREATE FUNCTION reverse_name(name) RETURNS name
    AS :'regresslib' LANGUAGE C STRICT;
SELECT reverse_name('abcdef'), reverse_name('');

CREATE TABLE emp (name text, salary int4);
INSERT INTO emp VALUES ('a', 100), ('b', 800), ('c', NULL), ('d', 699), ('e', 700);
CREATE FUNCTION overpaid(emp) RETURNS bool
    AS :'regresslib' LANGUAGE C STRICT;
SELECT name, overpaid(emp.*) FROM emp ORDER BY name;

CREATE FUNCTION test_translation() RETURNS void
    AS :'regresslib' LANGUAGE C;
SELECT test_translation();

-- trigger_return_old: BEFORE ROW trigger returning tg_trigtuple
CREATE FUNCTION trigger_return_old() RETURNS trigger
    AS :'regresslib' LANGUAGE C;
CREATE TABLE tro (f1 int, f2 text);
CREATE TRIGGER tro BEFORE INSERT OR UPDATE OR DELETE ON tro
    FOR EACH ROW EXECUTE PROCEDURE trigger_return_old();
INSERT INTO tro VALUES (1, 'foo');
SELECT * FROM tro;
UPDATE tro SET f1 = 10, f2 = 'bar';
SELECT * FROM tro;
DELETE FROM tro;
SELECT * FROM tro;
DROP TABLE tro;
DROP FUNCTION trigger_return_old();
