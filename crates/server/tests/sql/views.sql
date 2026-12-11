-- Views (P1-31): system views expanded from stock's pg_rewrite trees,
-- CREATE [OR REPLACE] VIEW storing the same pg_class/pg_rewrite/pg_depend
-- rows as stock, DROP VIEW, ALTER VIEW RENAME, WITH options.
select * from pg_tables order by schemaname, tablename;
select * from pg_roles order by rolname;
select * from pg_user;
select * from pg_shadow;
select * from pg_group;
select name, setting, unit, category, short_desc, extra_desc, context, vartype, source,
    min_val, max_val, enumvals, boot_val, reset_val, sourceline, pending_restart
  from pg_settings
  where name not in ('port', 'data_directory', 'config_file', 'hba_file', 'ident_file',
    'hosts_file', 'unix_socket_directories', 'listen_addresses', 'num_os_semaphores',
    'shared_memory_size', 'shared_memory_size_in_huge_pages', 'transaction_isolation',
    'transaction_read_only', 'transaction_deferrable',
    -- our post-quantum TLS defaults (DEVIATIONS.md)
    'ssl_groups', 'ssl_min_protocol_version');
select count(*) from pg_settings;
select name, setting from pg_settings where name like 'enable%';
create table t1(a int, b text, c numeric);
create table t2(x int, y int);
create view v1 as select a, b || 'x' as bx from t1 where c > 0;
create view v2 as select t1.a, count(*) as n from t1 join t2 on t1.a = t2.x
  left join t2 t3 on t3.y = t1.a where t2.y > 1 group by t1.a having count(*) > 0 order by 1;
create view v3 as select a from t1 where a in (select x from t2 where y = t1.a) union all select 1;
create view v4 (p, q) as select * from t2;
create view v5 as select x, sum(y) over (partition by x) as s from t2;
create view v6 as select * from t1 full join t2 on t1.a = t2.x;
create view v7 as select x, y, sum(y), (select x) as sx, (select x + y) as sxy
  from t2 group by rollup(x, y);
create view v8 as select not (x > 1) as nx, (select not (x > 1)) as snx from t2
  group by not (x > 1) having not not (x > 1);
insert into t1 values (1, 'a', 1), (2, 'b', -1), (3, null, 5);
insert into t2 values (1, 2), (1, 5), (3, 3);
select * from v1 order by 1;
select * from v2;
select * from v3 order by 1;
select * from v4 order by 1, 2;
select * from v5 order by 1, 2;
select * from v6 order by 1, 4;
select * from v7 order by 1, 2;
select * from v8;
select v1.a, v4.q from v1 join v4 on v1.a = v4.p order by 1, 2;
select (select count(*) from v1) as n;
select c.relname, r.rulename, r.ev_type, r.ev_enabled, r.is_instead, r.ev_qual, r.ev_action
  from pg_rewrite r join pg_class c on c.oid = r.ev_class where c.relname like 'v_' order by 1;
select relname, relkind, relam, relfilenode, reltablespace, relpages, reltuples, reltoastrelid,
    relpersistence, relnatts, relhasrules, relreplident, relfrozenxid, relminmxid, reloptions
  from pg_class where relname like 'v_' order by 1;
select attrelid::regclass, attname, attnum, atttypid, atttypmod, attcollation, attstorage
  from pg_attribute where attrelid in (select oid from pg_class where relname like 'v_')
  order by 1, 3;
select c.relname, d.deptype, d.refclassid::regclass, d.refobjsubid,
    (select relname from pg_class where oid = d.refobjid)
  from pg_depend d join pg_rewrite r on r.oid = d.objid join pg_class c on c.oid = r.ev_class
  where c.relname like 'v_' order by 1, 3, 5, 4, 2;
select classid::regclass, refclassid::regclass, deptype from pg_depend
  where objid = 'v1'::regclass;
-- errors and OR REPLACE
create view v1 as select 1;
create or replace view v1 as select a from t1;
create or replace view v1 as select b as a, b || 'x' as bx from t1;
create or replace view v1 as select a, b as bx from t1;
create or replace view v1 as select a, (b || 'y')::varchar as bx from t1;
create or replace view v1 as select a, b || 'y' as bx, c from t1;
select * from v1 order by 1;
select attname, attnum from pg_attribute where attrelid = 'v1'::regclass order by 2;
create or replace view t1 as select 1 as a;
create view v7 (a, b, c) as select 1, 2;
create view v8 as select * from t1 into foo;
create unlogged view v9 as select 1;
-- WITH options
create view v10 with (security_barrier) as select * from t2;
create view v11 with (check_option=bad) as select * from t2;
create view v12 as select * from t2 with check option;
create view v13 as select count(*) from t2 with local check option;
create view v14 with (fillfactor = 10) as select 1;
create view v15 with (security_invoker = maybe) as select 1;
select relname, reloptions from pg_class where relname in ('v10', 'v12') order by 1;
-- temp
create temp table tt(z int);
create view v16 as select * from tt;
select relpersistence from pg_class where relname = 'v16';
-- rename, drop
alter view v1 rename to v1r;
alter view t1 rename to t1x;
alter view nope rename to x;
alter view if exists nope rename to x;
select * from v1r order by 1;
create view v17 as select * from v1r;
select * from v17 order by 1;
drop view v4;
drop view t1;
drop table v1r;
drop view nope;
drop view if exists nope;
drop view v17, v1r;
drop view v16;
select relname from pg_class c join pg_namespace n on n.oid = relnamespace
  where relname like 'v%' and nspname = 'public' order by 1;
-- writing through a view
insert into v2 values (1, 2);
create table b(id int, name text default 'dflt', n int default 7);
create view bv as select id, name, n + 1 as n1 from b where id < 100;
create view bv2 as select name as nm, id from bv where id > 0;
insert into bv values (1, 'one');
insert into bv (id) values (2);
insert into bv2 values ('three', 3);
insert into bv2 (id) values (200);
insert into bv values (4, 'x', 5);
insert into bv (n1) values (5);
select * from b order by id;
update bv set name = 'uno' where id = 1;
update bv2 set nm = 'two' where id = 2 returning *;
update bv set n1 = 3;
update bv set id = id + 10 returning id, name, n1;
select * from b order by id;
delete from bv2 where nm = 'two';
delete from bv where id = 200;
delete from bv where id > 10 returning *;
select * from b order by id;
create view agg as select count(*) from b;
insert into agg values (1);
update agg set count = 1;
delete from agg;
create table t1(a int, b text);
create table t2(x int);
create view v1 as select a from t1;
create view v2 as select * from v1;
create view v3 as select b from t1 join t2 on a = x;
create view v4 as select count(*) from t1;
drop table t1;
drop view v1;
drop table t2;
drop table t1 cascade;
select relname from pg_class c join pg_namespace n on n.oid = relnamespace where nspname = 'public' order by 1;
create view v5 as select * from t2;
drop view v5, t2;
drop table t2 cascade;
select pg_relation_is_updatable('pg_class'::regclass, false), pg_relation_is_updatable('pg_tables'::regclass, false);
create table b2(id int, name text);
create view bw as select id, name, id + 1 as i1 from b2;
create view bw2 as select i1, name from bw;
create view bw3 as select i1 from bw;
select c.relname, pg_relation_is_updatable(c.oid, false), pg_column_is_updatable(c.oid, 1::int2, false), pg_column_is_updatable(c.oid, 2::int2, false)
  from pg_class c where relname like 'bw%' order by 1;
