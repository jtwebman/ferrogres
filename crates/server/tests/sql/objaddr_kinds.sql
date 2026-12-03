-- P1-162: pg_get_object_address for every object kind, pg_identify_object
-- for the missing-object cases, pg_describe_object of missing objects,
-- pg_get_acl.
CREATE ROLE objaddr_r1;
CREATE SCHEMA oa_nsp;
CREATE TABLE oa_nsp.t (a serial PRIMARY KEY CONSTRAINT a_chk CHECK (a > 0), b text DEFAULT 'x');
CREATE DOMAIN oa_nsp.d AS int CONSTRAINT dc CHECK (value > 0);
CREATE FOREIGN DATA WRAPPER oa_fdw;
CREATE SERVER oa_srv FOREIGN DATA WRAPPER oa_fdw;
CREATE USER MAPPING FOR objaddr_r1 SERVER oa_srv;
CREATE TEXT SEARCH DICTIONARY oa_nsp.tsd (template = simple);
CREATE TEXT SEARCH CONFIGURATION oa_nsp.tsc (copy = english);
CREATE TEXT SEARCH TEMPLATE oa_nsp.tst (lexize = dsimple_lexize);
CREATE TEXT SEARCH PARSER oa_nsp.tsp
    (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype);
CREATE AGGREGATE oa_nsp.agg(int4) (sfunc = int4pl, stype = int4);
CREATE PROCEDURE oa_nsp.proc(int4) LANGUAGE SQL AS $$ $$;
CREATE STATISTICS oa_nsp.st ON a, b FROM oa_nsp.t;
ALTER DEFAULT PRIVILEGES FOR ROLE objaddr_r1 IN SCHEMA oa_nsp GRANT ALL ON TABLES TO objaddr_r1;
ALTER DEFAULT PRIVILEGES FOR ROLE objaddr_r1 REVOKE DELETE ON TABLES FROM objaddr_r1;

-- successful lookups, shown as identify output and as an address roundtrip
WITH objects (type, name, args) AS (VALUES
    ('table', '{oa_nsp, t}'::text[], '{}'::text[]),
    ('index', '{oa_nsp, t_pkey}', '{}'),
    ('sequence', '{oa_nsp, t_a_seq}', '{}'),
    ('table column', '{oa_nsp, t, b}', '{}'),
    ('aggregate', '{oa_nsp, agg}', '{int4}'),
    ('procedure', '{oa_nsp, proc}', '{int4}'),
    ('function', '{pg_catalog, pg_identify_object}', '{pg_catalog.oid, pg_catalog.oid, int4}'),
    ('type', '{pg_catalog._int4}', '{}'),
    ('type', '{oa_nsp.d}', '{}'),
    ('cast', '{int8}', '{int4}'),
    ('collation', '{default}', '{}'),
    ('table constraint', '{oa_nsp, t, a_chk}', '{}'),
    ('domain constraint', '{oa_nsp.d}', '{dc}'),
    ('conversion', '{pg_catalog, koi8_r_to_utf8}', '{}'),
    ('default value', '{oa_nsp, t, b}', '{}'),
    ('language', '{plpgsql}', '{}'),
    ('operator', '{+}', '{int4, int4}'),
    ('operator class', '{btree, int4_ops}', '{}'),
    ('operator family', '{btree, integer_ops}', '{}'),
    ('operator of access method', '{btree,integer_ops,1}', '{integer,integer}'),
    ('function of access method', '{btree,integer_ops,2}', '{integer,integer}'),
    ('access method', '{btree}', '{}'),
    ('schema', '{oa_nsp}', '{}'),
    ('text search parser', '{oa_nsp, tsp}', '{}'),
    ('text search dictionary', '{oa_nsp, tsd}', '{}'),
    ('text search template', '{oa_nsp, tst}', '{}'),
    ('text search configuration', '{oa_nsp, tsc}', '{}'),
    ('role', '{objaddr_r1}', '{}'),
    ('foreign-data wrapper', '{oa_fdw}', '{}'),
    ('server', '{oa_srv}', '{}'),
    ('user mapping', '{objaddr_r1}', '{oa_srv}'),
    ('default acl', '{objaddr_r1,oa_nsp}', '{r}'),
    ('default acl', '{objaddr_r1}', '{r}'),
    ('statistics object', '{oa_nsp, st}', '{}')
  )
SELECT (pg_identify_object(addr1.classid, addr1.objid, addr1.objsubid)).*,
       ROW(pg_identify_object(addr1.classid, addr1.objid, addr1.objsubid)) =
         ROW(pg_identify_object(addr2.classid, addr2.objid, addr2.objsubid)) AS roundtrip,
       pg_describe_object(addr1.classid, addr1.objid, addr1.objsubid)
FROM objects,
     pg_get_object_address(type, name, args) AS addr1,
     pg_identify_object_as_address(classid, objid, objsubid) AS ioa (typ, nms, args),
     pg_get_object_address(typ, nms, ioa.args) AS addr2
ORDER BY 1, 2, 3, 4;

-- error cases
SELECT pg_get_object_address('table', '{}', '{}');
SELECT pg_get_object_address('table', '{NULL}', '{}');
SELECT pg_get_object_address('view', '{oa_nsp, t}', '{}');
SELECT pg_get_object_address('index', '{oa_nsp, t}', '{}');
SELECT pg_get_object_address('materialized view column', '{one}', '{}');
SELECT pg_get_object_address('stone', '{}', '{}');
SELECT pg_get_object_address('operator of access method', '{btree,integer_ops,1}', '{int4,bool}');
SELECT pg_get_object_address('operator of access method', '{btree,integer_ops,99}', '{int4,int4}');
SELECT pg_get_object_address('function of access method', '{btree,integer_ops,99}', '{int4,int4}');
SELECT pg_get_object_address('default acl', '{objaddr_r1}', '{i}');
SELECT pg_get_object_address('default acl', '{objaddr_r1}', '{S}');
SELECT pg_get_object_address('default acl', '{objaddr_r1,oa_nsp}', '{S}');
SELECT pg_get_object_address('user mapping', '{nobody}', '{oa_srv}');
SELECT pg_get_object_address('user mapping', '{objaddr_r1}', '{nosrv}');
SELECT pg_get_object_address('cast', '{int4}', '{}');
SELECT pg_get_object_address('cast', '{int4}', '{text}');
SELECT pg_get_object_address('domain constraint', '{oa_nsp.d}', '{nope}');
SELECT pg_get_object_address('domain constraint', '{int4}', '{nope}');
SELECT pg_get_object_address('transform', '{int4}', '{sql}');
SELECT pg_get_object_address('conversion', '{nope}', '{}');
SELECT pg_get_object_address('operator', '{+}', '{int4}');
SELECT pg_get_object_address('operator', '{+}', '{text, boolean}');
SELECT pg_get_object_address('operator class', '{nope}', '{}');
SELECT pg_get_object_address('operator class', '{btree, nope}', '{}');
SELECT pg_get_object_address('operator family', '{nope, x}', '{}');
SELECT pg_get_object_address('text search parser', '{nope}', '{}');
SELECT pg_get_object_address('text search configuration', '{a,b,c}', '{}');
SELECT pg_get_object_address('aggregate', '{nope}', '{}');
SELECT pg_get_object_address('procedure', '{nope}', '{int4}');
SELECT pg_get_object_address('function', '{oa_nsp, agg}', '{int4}');
SELECT pg_get_object_address('rule', '{nope}', '{}');
SELECT pg_get_object_address('trigger', '{oa_nsp, t, nope}', '{}');
SELECT pg_get_object_address('table constraint', '{oa_nsp, t, nope}', '{}');
SELECT pg_get_object_address('type', '{a,b}', '{}');
SELECT pg_get_object_address('language', '{one,two}', '{}');
SELECT pg_get_object_address('access method', '{one}', '{}');
SELECT pg_get_object_address('subscription', '{one}', '{}');
SELECT pg_get_object_address('tablespace', '{one}', '{}');
SELECT pg_get_object_address('large object', '{123}', '{}');
SELECT pg_get_object_address('large object', '{123,456}', '{}');
SELECT pg_get_object_address('large object', '{blargh}', '{}');
SELECT pg_get_object_address('default value', '{oa_nsp, t, a}', '{}');
SELECT pg_get_object_address('default value', '{t}', '{}');
SELECT pg_get_object_address('table column', '{oa_nsp, t, nope}', '{}');

-- tablespaces and large objects
SELECT (pg_identify_object(a.classid, a.objid, a.objsubid)).type
  FROM pg_get_object_address('tablespace', '{pg_default}', '{}') a;
SELECT lo_create(424242);
SELECT (pg_identify_object(a.classid, a.objid, a.objsubid)).*
  FROM pg_get_object_address('large object', '{424242}', '{}') a;
SELECT pg_describe_object('pg_largeobject'::regclass, 424242, 0);
SELECT lo_unlink(424242);

-- invalid objects: the type is still reported, the rest is NULL
\pset null NULL
WITH objects (classid, objid, objsubid) AS (VALUES
    ('pg_class'::regclass, 0, 0), ('pg_class'::regclass, 'pg_class'::regclass, 100),
    ('pg_proc'::regclass, 0, 0), ('pg_type'::regclass, 0, 0), ('pg_cast'::regclass, 0, 0),
    ('pg_collation'::regclass, 0, 0), ('pg_constraint'::regclass, 0, 0),
    ('pg_conversion'::regclass, 0, 0), ('pg_attrdef'::regclass, 0, 0),
    ('pg_language'::regclass, 0, 0), ('pg_largeobject'::regclass, 0, 0),
    ('pg_operator'::regclass, 0, 0), ('pg_opclass'::regclass, 0, 0),
    ('pg_opfamily'::regclass, 0, 0), ('pg_am'::regclass, 0, 0), ('pg_amop'::regclass, 0, 0),
    ('pg_amproc'::regclass, 0, 0), ('pg_rewrite'::regclass, 0, 0), ('pg_trigger'::regclass, 0, 0),
    ('pg_namespace'::regclass, 0, 0), ('pg_statistic_ext'::regclass, 0, 0),
    ('pg_ts_parser'::regclass, 0, 0), ('pg_ts_dict'::regclass, 0, 0),
    ('pg_ts_template'::regclass, 0, 0), ('pg_ts_config'::regclass, 0, 0),
    ('pg_authid'::regclass, 0, 0), ('pg_auth_members'::regclass, 0, 0),
    ('pg_database'::regclass, 0, 0), ('pg_tablespace'::regclass, 0, 0),
    ('pg_foreign_data_wrapper'::regclass, 0, 0), ('pg_foreign_server'::regclass, 0, 0),
    ('pg_user_mapping'::regclass, 0, 0), ('pg_default_acl'::regclass, 0, 0),
    ('pg_extension'::regclass, 0, 0), ('pg_event_trigger'::regclass, 0, 0),
    ('pg_parameter_acl'::regclass, 0, 0), ('pg_policy'::regclass, 0, 0),
    ('pg_publication'::regclass, 0, 0), ('pg_publication_namespace'::regclass, 0, 0),
    ('pg_publication_rel'::regclass, 0, 0), ('pg_subscription'::regclass, 0, 0),
    ('pg_transform'::regclass, 0, 0)
  )
SELECT ROW(pg_identify_object(objects.classid, objects.objid, objects.objsubid)) AS ident,
       ROW(pg_identify_object_as_address(objects.classid, objects.objid, objects.objsubid)) AS addr,
       pg_describe_object(objects.classid, objects.objid, objects.objsubid) AS descr
FROM objects
ORDER BY objects.classid, objects.objid, objects.objsubid;
\pset null ''

-- pg_get_acl
CREATE TABLE oa_acl (x int, y int);
SELECT pg_get_acl('pg_class'::regclass, 'oa_acl'::regclass::oid, 0);
GRANT SELECT ON oa_acl TO objaddr_r1;
GRANT UPDATE (y) ON oa_acl TO objaddr_r1;
SELECT unnest(pg_get_acl('pg_class'::regclass, 'oa_acl'::regclass::oid, 0));
SELECT unnest(pg_get_acl('pg_class'::regclass, 'oa_acl'::regclass::oid, 1));
SELECT unnest(pg_get_acl('pg_class'::regclass, 'oa_acl'::regclass::oid, 2));
SELECT pg_get_acl('pg_class'::regclass, 0, 0);
SELECT pg_get_acl(0, 0, 0);
SELECT pg_get_acl('pg_am'::regclass, 403, 0);
GRANT USAGE ON SCHEMA oa_nsp TO objaddr_r1;
SELECT unnest(pg_get_acl('pg_namespace'::regclass, 'oa_nsp'::regnamespace::oid, 0));
SELECT lo_create(424243);
GRANT SELECT ON LARGE OBJECT 424243 TO objaddr_r1;
SELECT unnest(pg_get_acl('pg_largeobject'::regclass, 424243, 0));
SELECT lo_unlink(424243);
