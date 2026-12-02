-- P1-114: tid, TID scans, reg* types, to_reg*. Compared statement by
-- statement against stock, both protocols.

-- tid input, output, comparison
SELECT '(0,1)'::tid, '(4294967295,65535)'::tid, '(-1,0)'::tid, '(,1)'::tid;
SELECT '(4294967296,1)'::tid;
SELECT '(1,65536)'::tid;
SELECT 'foo'::tid;
SELECT '(1,2'::tid;
SELECT '(1)'::tid;
SELECT '( 1 , 2 )'::tid;
SELECT '(1,2)'::tid < '(1,3)'::tid, '(1,2)'::tid = '(1,2)', '(2,0)'::tid > '(1,9)',
       '(1,2)' <> '(1,2)'::tid, '(1,2)'::tid <= '(1,2)', '(0,9)'::tid >= '(1,0)';
SELECT tidlarger('(1,2)', '(2,1)'), tidsmaller('(1,2)', '(2,1)');
SELECT bttidcmp('(1,2)', '(1,3)'), bttidcmp('(1,3)', '(1,2)'), bttidcmp('(1,2)', '(1,2)');
SELECT hashtid('(1,2)') = hashtid('(1,2)'), hashtid('(1,2)') = hashtid('(1,3)');
SELECT hashtid('(1,2)'), hashtidextended('(1,2)', 5);
SELECT tid_block('(7,9)'), tid_offset('(7,9)');
SELECT '(3,4)'::tid::text, ('(3,4)'::tid)::text::tid;
SELECT array['(0,1)', '(0,2)']::tid[];
SELECT max(ctid), min(ctid) FROM (VALUES ('(0,3)'::tid), ('(1,1)'), ('(0,9)')) v(ctid);

CREATE TABLE tt (id int, v text);
INSERT INTO tt SELECT g, 'row ' || g FROM generate_series(1, 10) g;
SELECT ctid, id FROM tt ORDER BY ctid DESC LIMIT 3;
SELECT max(ctid), min(ctid) FROM tt;
SELECT * FROM tt WHERE ctid = '(0,2)';
SELECT * FROM tt WHERE '(0,2)' = ctid;
SELECT * FROM tt WHERE ctid = '(0,2)' AND id = 2;
SELECT * FROM tt WHERE ctid = '(0,2)' AND id = 3;
SELECT * FROM tt WHERE ctid = ANY (ARRAY['(0,1)', '(0,3)', '(0,3)', '(5,5)']::tid[]);
SELECT * FROM tt WHERE ctid = ANY (ARRAY['(0,1)', NULL, '(0,4)']::tid[]);
SELECT * FROM tt WHERE ctid = '(0,2)' OR ctid = '(0,5)' ORDER BY id;
SELECT * FROM tt WHERE (ctid = '(0,2)' AND id = 2) OR (ctid = '(0,6)' AND id = 7) ORDER BY id;
SELECT * FROM tt WHERE ctid IN ('(0,1)', '(0,10)') ORDER BY id;
SELECT * FROM tt WHERE ctid > '(0,8)' ORDER BY id;
SELECT * FROM tt WHERE ctid >= '(0,8)' AND ctid < '(0,10)' ORDER BY id;
SELECT * FROM tt WHERE ctid <= '(0,2)' ORDER BY id;
SELECT * FROM tt WHERE '(0,3)' > ctid ORDER BY id;
SELECT * FROM tt WHERE ctid > '(0,9)' AND ctid < '(0,3)';
SELECT * FROM tt WHERE ctid > '(0,2)' AND ctid <= '(0,4)' AND id <> 3 ORDER BY id;
SELECT count(*) FROM tt WHERE ctid > '(0,0)';
SELECT count(*) FROM tt WHERE ctid >= '(1,0)';
SELECT count(*) FROM tt WHERE ctid = NULL;
SELECT count(*) FROM tt WHERE ctid < NULL;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = '(0,2)';
EXPLAIN SELECT * FROM tt WHERE ctid = '(0,2)';
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = '(0,2)' AND id = 2;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE '(0,2)' = ctid;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = '(0,2)' OR ctid = '(0,3)';
EXPLAIN SELECT * FROM tt WHERE ctid = '(0,2)' OR ctid = '(0,3)';
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE (ctid = '(0,2)' AND id = 2) OR ctid = '(0,3)';
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = ANY (ARRAY['(0,1)', '(0,3)']::tid[]);
EXPLAIN SELECT * FROM tt WHERE ctid = ANY (ARRAY['(0,1)', '(0,3)']::tid[]);
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid IN ('(0,1)', '(0,3)');
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid > '(0,2)';
EXPLAIN SELECT * FROM tt WHERE ctid > '(0,2)';
EXPLAIN SELECT * FROM tt WHERE ctid > '(0,2)' AND ctid <= '(0,4)';
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid > '(0,2)' AND ctid <= '(0,4)' AND id > 1;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE '(0,2)' < ctid;
SET enable_tidscan = off;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = '(0,2)';
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid > '(0,2)';
SELECT * FROM tt WHERE ctid = '(0,2)';
RESET enable_tidscan;
EXPLAIN (COSTS OFF) SELECT * FROM tt WHERE ctid = random()::text::tid;
PREPARE tq(tid) AS SELECT id FROM tt WHERE ctid = $1;
EXECUTE tq('(0,4)');
EXECUTE tq('(0,40)');
PREPARE tr(tid, tid) AS SELECT id FROM tt WHERE ctid >= $1 AND ctid <= $2 ORDER BY id;
EXECUTE tr('(0,2)', '(0,4)');
-- visibility: deleted and updated rows
DELETE FROM tt WHERE id = 3;
SELECT * FROM tt WHERE ctid = '(0,3)';
SELECT id FROM tt WHERE ctid <= '(0,4)' ORDER BY id;
UPDATE tt SET v = 'new' WHERE id = 2;
SELECT ctid, id FROM tt WHERE id = 2;
SELECT * FROM tt WHERE ctid = '(0,2)';
SELECT id, v FROM tt WHERE ctid = '(0,11)';
-- joins on ctid
SELECT count(*) FROM tt a JOIN tt b ON a.ctid = b.ctid;
SELECT a.id FROM tt a JOIN tt b ON a.ctid = b.ctid WHERE a.id < 3 ORDER BY 1;
-- UPDATE / DELETE through a TID scan
UPDATE tt SET v = 'upd' WHERE ctid = '(0,5)';
SELECT id, v FROM tt WHERE v = 'upd';
DELETE FROM tt WHERE ctid = '(0,6)';
SELECT count(*) FROM tt;
-- WHERE CURRENT OF
BEGIN;
DECLARE c CURSOR FOR SELECT * FROM tt ORDER BY id;
FETCH 2 FROM c;
EXPLAIN (COSTS OFF) UPDATE tt SET v = 'cur' WHERE CURRENT OF c;
UPDATE tt SET v = 'cur' WHERE CURRENT OF c;
SELECT id, v FROM tt WHERE v = 'cur';
ROLLBACK;
BEGIN;
DECLARE c SCROLL CURSOR FOR SELECT ctid, id FROM tt WHERE ctid > '(0,2)' AND ctid < '(0,9)';
FETCH 2 FROM c;
FETCH BACKWARD 1 FROM c;
FETCH LAST FROM c;
COMMIT;
DROP TABLE tt;

-- reg* input and output
SELECT regproc('now'), regproc('pg_catalog.now'), regproc('-'), regproc('0'), regproc('1299');
SELECT regprocedure('abs(numeric)'), regprocedure('pg_catalog.abs(numeric)'),
       regprocedure('abs( numeric )'), regprocedure('int4pl(int4, int4)'), regprocedure('-');
SELECT regoper('||/'), regoper('pg_catalog.||/'), regoper('0'), regoper('-');
SELECT regoperator('+(int4,int4)'), regoperator('-(NONE,int4)'), regoperator('pg_catalog.+(int4,int4)');
SELECT regclass('pg_class'), regclass('pg_catalog.pg_class'), regclass('"pg_class"'), regclass('1259'), regclass('-');
SELECT regtype('int4'), regtype('integer'), regtype('int4[]'), regtype('varchar(10)'), regtype('"char"'), regtype('23'), regtype('-');
SELECT regrole('postgres'), regrole('"postgres"'), regrole('-'), regnamespace('pg_catalog'), regnamespace('public'), regnamespace('-');
SELECT regconfig('english'), regconfig('pg_catalog.simple'), regdictionary('simple'), regcollation('"C"'), regcollation('pg_catalog."default"');
SELECT regproc(1299), regclass(1259), regtype(23), regrole(10), regnamespace(11), regproc(99999), regclass(99999), regtype(99999), regoper(99999), regoperator(99999);
SELECT 1299::regproc, 1259::regclass, 23::regtype, 99999::regproc::oid, 'now'::regproc::oid > 0;
SELECT 'pg_class'::regclass::oid, 'pg_class'::regclass::text, 'pg_class'::regclass::int4;
SELECT 'int4'::regtype::text, 'int4'::regtype::oid, 'abs(numeric)'::regprocedure::text;
SELECT array['pg_class', 'pg_type']::regclass[], '{pg_class,pg_type}'::regclass[];
SELECT 'nosuchproc'::regproc;
SELECT 'nosuchproc(int)'::regprocedure;
SELECT 'abs(nosuchtype)'::regprocedure;
SELECT 'abs'::regproc;
SELECT 'pg_catalog.abs'::regproc;
SELECT 'nosuchop'::regoper;
SELECT '+'::regoper;
SELECT '+(int4)'::regoperator;
SELECT '+(int4,int4,int4)'::regoperator;
SELECT '+(int4,int4'::regoperator;
SELECT '+int4,int4)'::regoperator;
SELECT 'abs(numeric,'::regprocedure;
SELECT 'abs(,numeric)'::regprocedure;
SELECT 'abs(numeric))'::regprocedure;
SELECT 'nosuchrel'::regclass;
SELECT 'nosuchschema.pg_class'::regclass;
SELECT 'a.b.c.d'::regclass;
SELECT ''::regclass;
SELECT '"'::regclass;
SELECT 'nosuchtype'::regtype;
SELECT 'nosuchschema.int4'::regtype;
SELECT 'int4 int4'::regtype;
SELECT ''::regtype;
SELECT 'nosuchrole'::regrole;
SELECT 'a.b'::regrole;
SELECT 'nosuchschema'::regnamespace;
SELECT 'nosuchconfig'::regconfig;
SELECT 'nosuchdict'::regdictionary;
SELECT 'nosuchcoll'::regcollation;
SELECT 'nosuchschema.x'::regcollation;
SELECT '99999999999'::regclass;
SELECT '-5'::regclass;
SELECT ' pg_class '::regclass;
-- to_reg*
SELECT to_regproc('now'), to_regproc('nosuch'), to_regproc('abs'), to_regproc('pg_catalog.now'), to_regproc('a.b.c');
SELECT to_regprocedure('abs(numeric)'), to_regprocedure('abs(nosuchtype)'), to_regprocedure('abs(numeric'), to_regprocedure('abs');
SELECT to_regoper('||/'), to_regoper('nosuchop'), to_regoper('+');
SELECT to_regoperator('+(int4,int4)'), to_regoperator('+(int4)'), to_regoperator('+(int4,int4,int4)'), to_regoperator('x(int4,int4)');
SELECT to_regclass('pg_class'), to_regclass('nosuch'), to_regclass('nosuchschema.pg_class'), to_regclass(''), to_regclass('123');
SELECT to_regtype('int4'), to_regtype('nosuch'), to_regtype('int4[]'), to_regtype('integer'), to_regtype('foo bar'), to_regtype('');
SELECT to_regtypemod('varchar(10)'), to_regtypemod('int4'), to_regtypemod('numeric(10,2)'), to_regtypemod('nosuch'), to_regtypemod('timestamp(3)');
SELECT format_type(to_regtype('varchar(10)'), to_regtypemod('varchar(10)')), format_type(to_regtype('bit'), to_regtypemod('bit'));
SELECT format_type(to_regtype('timestamptz(3)'), to_regtypemod('timestamptz(3)')), format_type(to_regtype('bit(3)'), to_regtypemod('bit(3)'));
SELECT to_regrole('postgres'), to_regrole('nosuch'), to_regrole('a.b'), to_regnamespace('pg_catalog'), to_regnamespace('nosuch');
SELECT to_regcollation('"C"'), to_regcollation('nosuch'), to_regcollation('pg_catalog."default"');
SELECT to_regclass(NULL), to_regproc(NULL), to_regtypemod(NULL);
-- reg* in tables, defaults, function arguments, comparisons, ORDER BY
CREATE TABLE regs (c regclass, t regtype, p regproc, pr regprocedure, o regoper, ro regoperator, r regrole, n regnamespace);
INSERT INTO regs VALUES ('pg_class', 'int4', 'now', 'abs(numeric)', '||/', '+(int4,int4)', 'postgres', 'pg_catalog');
INSERT INTO regs VALUES (1259, 23, 1299, 1394, 0, 0, 10, 11);
SELECT * FROM regs ORDER BY c;
SELECT c::oid, t::oid, p::oid, o::oid FROM regs ORDER BY c::oid;
SELECT * FROM regs WHERE c = 'pg_class'::regclass AND t = 'int4'::regtype;
SELECT count(*) FROM regs WHERE p = 'now'::regproc;
SELECT pg_typeof(c), pg_typeof(t), pg_typeof(p), pg_typeof(pr), pg_typeof(o), pg_typeof(ro), pg_typeof(r), pg_typeof(n) FROM regs LIMIT 1;
SELECT pg_get_viewdef('pg_roles'::regclass) IS NOT NULL;
SELECT relname FROM pg_class WHERE oid = 'regs'::regclass;
SELECT proname FROM pg_proc WHERE oid = 'abs(numeric)'::regprocedure;
SELECT oprname FROM pg_operator WHERE oid = '+(int4,int4)'::regoperator;
SELECT $$"weird name"$$::regclass;
CREATE TABLE "Weird Name" (a int);
CREATE SCHEMA rs;
CREATE TABLE rs.inschema (a int);
CREATE FUNCTION rs.myfn(int) RETURNS int LANGUAGE sql AS 'select 1';
CREATE FUNCTION public.myfn2(int, text) RETURNS int LANGUAGE sql AS 'select 1';
CREATE TYPE rs.mytype AS ENUM ('a');
SELECT 'rs.inschema'::regclass, 'rs.myfn'::regproc, 'rs.myfn(int4)'::regprocedure, 'rs.mytype'::regtype, '"Weird Name"'::regclass;
SELECT 'myfn2'::regproc, 'myfn2(int,text)'::regprocedure, 'myfn2(int4, text)'::regprocedure::oid = 'myfn2'::regproc::oid;
SELECT to_regclass('rs.inschema'), to_regclass('inschema'), to_regproc('rs.myfn'), to_regtype('rs.mytype'), to_regtype('mytype');
SET search_path = rs, public;
SELECT 'inschema'::regclass, 'myfn'::regproc, 'myfn(int4)'::regprocedure, 'mytype'::regtype, 'rs.inschema'::regclass;
SELECT to_regclass('inschema'), to_regproc('myfn'), to_regtype('mytype');
RESET search_path;
SELECT 'rs.inschema'::regclass, 'rs.myfn'::regproc, 'rs.myfn(int4)'::regprocedure, 'rs.mytype'::regtype;
SELECT 'rs.inschema'::regclass::text, 'rs.myfn'::regproc::text, 'rs.myfn(int4)'::regprocedure::text;
SELECT 'public.myfn2'::regproc::text, 'myfn2(int4,text)'::regprocedure::text;
CREATE FUNCTION myfn2(int) RETURNS int LANGUAGE sql AS 'select 2';
SELECT 'myfn2'::regproc;
SELECT to_regproc('myfn2');
SELECT 'myfn2(int4)'::regprocedure;
CREATE OPERATOR rs.@@@ (LEFTARG = int, RIGHTARG = int, FUNCTION = int4pl);
SELECT 'rs.@@@'::regoper, 'rs.@@@(int4,int4)'::regoperator, 'rs.@@@(int4,int4)'::regoperator::text;
SELECT '@@@'::regoper;
SELECT to_regoper('@@@'), to_regoperator('@@@(int4,int4)');
DROP SCHEMA rs CASCADE;
DROP TABLE regs, "Weird Name";
-- pg_input_is_valid and friends over the reg types
SELECT pg_input_is_valid('pg_class', 'regclass'), pg_input_is_valid('nosuch', 'regclass'), pg_input_is_valid('nosuch', 'regtype');
SELECT * FROM pg_input_error_info('nosuch', 'regclass');
SELECT * FROM pg_input_error_info('nosuch', 'regproc');
SELECT * FROM pg_input_error_info('abs(', 'regprocedure');
SELECT * FROM pg_input_error_info('nosuch', 'regtype');
SELECT * FROM pg_input_error_info('a.b', 'regrole');
SELECT * FROM pg_input_error_info('+(int4)', 'regoperator');
SELECT * FROM pg_input_error_info('99999999999', 'regclass');
-- prepared statements and parameters
PREPARE rq(regclass) AS SELECT $1, $1::oid;
EXECUTE rq('pg_class');
EXECUTE rq('1259');
PREPARE rq2(text) AS SELECT to_regclass($1), to_regtype($1), to_regproc($1);
EXECUTE rq2('pg_class');
EXECUTE rq2('int4');
EXECUTE rq2('now');
-- pg_get_function_*
SELECT pg_get_function_result('abs(numeric)'::regprocedure), pg_get_function_arguments('abs(numeric)'::regprocedure),
       pg_get_function_identity_arguments('abs(numeric)'::regprocedure);
SELECT pg_get_functiondef('abs(numeric)'::regprocedure);
SELECT pg_get_functiondef('generate_series(int,int)'::regprocedure);
SELECT pg_get_functiondef('format(text,"any")'::regprocedure);
SELECT pg_get_functiondef('count(*)'::regproc);
SELECT pg_get_functiondef(0::oid), pg_get_function_result(0::oid), pg_get_function_arguments(0::oid);
CREATE FUNCTION pgf1(a int, b text DEFAULT 'x', OUT c int, VARIADIC d int[] DEFAULT '{}')
  RETURNS setof int LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE COST 5 ROWS 7 AS $$ select 1, 2 $$
  SET search_path = 'pg_catalog', public SET work_mem = '1MB';
CREATE FUNCTION pgf2(a int) RETURNS TABLE(x int, y text) LANGUAGE plpgsql SECURITY DEFINER
  AS $$ begin return query select 1, 'a'; end $$;
CREATE PROCEDURE pgp1(INOUT a int, IN b text DEFAULT NULL) LANGUAGE plpgsql AS $$ begin end $$;
CREATE FUNCTION pgf3(a int, b int) RETURNS int LANGUAGE sql RETURN a + b;
CREATE FUNCTION pgf4(a int) RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT a * 2; SELECT a + 1; END;
CREATE FUNCTION pgf5(x anyelement, y anyarray DEFAULT NULL) RETURNS anyelement LANGUAGE sql VOLATILE LEAKPROOF AS 'select x';
CREATE FUNCTION pgf6() RETURNS void LANGUAGE plpgsql AS $pgf6$ begin raise notice '$pgf6$'; end $pgf6$;
SELECT pg_get_functiondef('pgf1'::regproc);
SELECT pg_get_functiondef('pgf2'::regproc);
SELECT pg_get_functiondef('pgp1'::regproc);
SELECT pg_get_functiondef('pgf3'::regproc);
SELECT pg_get_functiondef('pgf4'::regproc);
SELECT pg_get_functiondef('pgf5'::regproc);
SELECT pg_get_functiondef('pgf6'::regproc);
SELECT pg_get_function_result('pgf1'::regproc), pg_get_function_result('pgf2'::regproc), pg_get_function_result('pgp1'::regproc);
SELECT pg_get_function_arguments('pgf1'::regproc), pg_get_function_identity_arguments('pgf1'::regproc);
SELECT pg_get_function_arguments('pgp1'::regproc), pg_get_function_identity_arguments('pgp1'::regproc);
SELECT pg_get_function_arguments('pgf5'::regproc), pg_get_function_identity_arguments('pgf5'::regproc);
SELECT pg_get_function_arg_default('pgf1'::regproc, 2), pg_get_function_arg_default('pgf1'::regproc, 4), pg_get_function_arg_default('pgf1'::regproc, 1);
SELECT pg_get_function_sqlbody('pgf3'::regproc), pg_get_function_sqlbody('pgf4'::regproc), pg_get_function_sqlbody('pgf1'::regproc);
SELECT p.proname, pg_get_function_arguments(p.oid), pg_get_function_result(p.oid)
  FROM pg_proc p WHERE p.oid IN ('generate_series(int,int)'::regprocedure, 'substr(text,int)'::regprocedure,
    'percentile_disc(float8,float8)'::regprocedure, 'json_object(text[])'::regprocedure, 'pg_get_keywords()'::regprocedure,
    'unnest(anyarray)'::regprocedure, 'array_agg(anynonarray)'::regprocedure, 'pg_stat_file(text)'::regprocedure)
  ORDER BY 1, 2;
SELECT pg_function_is_visible('abs(numeric)'::regprocedure), pg_function_is_visible('pgf1'::regproc), pg_function_is_visible(0::oid);
SELECT pg_type_is_visible('int4'::regtype), pg_operator_is_visible('+(int4,int4)'::regoperator);
