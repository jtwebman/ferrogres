-- P1-53: every catalog row about objects from ddl_catalog.sql, and the data.
\pset tuples_only on
\pset format unaligned
select 'nsp', oid, nspname, nspowner, nspacl from pg_namespace where oid >= 16384 order by oid;
select 'class', oid, relname, relnamespace, reltype, reloftype, relowner, relam, relfilenode, reltablespace, relpages, reltuples, relallvisible, relallfrozen, reltoastrelid, relhasindex, relisshared, relpersistence, relkind, relnatts, relchecks, relhasrules, relhastriggers, relhassubclass, relrowsecurity, relforcerowsecurity, relispopulated, relreplident, relispartition, relrewrite, relfrozenxid <> 0, relminmxid, relacl, reloptions, relpartbound from pg_class where oid >= 16384 order by oid;
select 'att', attrelid, attname, atttypid, attlen, attnum, atttypmod, attndims, attbyval, attalign, attstorage, attcompression, attnotnull, atthasdef, atthasmissing, attidentity, attgenerated, attisdropped, attislocal, attinhcount, attcollation, attstattarget, attacl, regexp_replace(attoptions::text, 'pg_attver=[0-9]+', 'pg_attver=V'), attfdwoptions, attmissingval from pg_attribute where attrelid >= 16384 order by attrelid, attnum;
select 'type', * from pg_type where oid >= 16384 order by oid;
select 'con', * from pg_constraint where oid >= 16384 order by oid;
select 'def', * from pg_attrdef where oid >= 16384 order by oid;
select 'idx', * from pg_index where indexrelid >= 16384 order by indexrelid;
select 'dep', * from pg_depend where objid >= 16384 or refobjid >= 16384 order by 2,3,4,5,6,7,8;
select 'shdep', * from pg_shdepend where objid >= 16384 order by 2,3,4,5,6,7;
select 't1', * from t1 order by aa;
select 't2r', x, y, z from t2r order by x;
select 't3', * from t3 order by a;
select 't5', * from t5;
select 't6', * from t6;
select 'c1', * from c1;
select 'c3', * from c3;
select 'u1', * from u1;
