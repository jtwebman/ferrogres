-- P1-73 slice 3: JOIN USING / NATURAL / join aliases, merged FULL JOIN
-- columns, relation alias collisions, functional dependency on a primary
-- key, temporary views, and assorted deparse forms.
create table t1 (a int, b int);
create table t1a (a int, c int);
create table t2 (b int, c int, a int);
create table t3 (b int, c numeric, ax int);
create table t4 (b int, ay int);
create table t7 (x int, y int);
create table t8 (x int, z int);

create view v_using as select * from t1 join t1a using (a);
select pg_get_viewdef('v_using', true);
select pg_get_viewdef('v_using', false);
create view v_using_as as select * from t1 join t1a using (a) as x;
select pg_get_viewdef('v_using_as', true);
create view v_natural as select * from t1 natural join t1a;
select pg_get_viewdef('v_natural', true);
create view v_alias as select y.a, y.b, y.c from (t1 join t1a using (a)) y;
select pg_get_viewdef('v_alias', true);
create view v_alias2 as select * from (t1 join t1a using (a) as x) y;
select pg_get_viewdef('v_alias2', true);
create view v_multi as select * from t2 join t3 using (b, c) join t4 using (b);
select pg_get_viewdef('v_multi', true);
create view v_multi_alias as select * from (t2 join t3 using (b, c) join t4 using (b)) j;
select pg_get_viewdef('v_multi_alias', true);
create view v_full as select * from t7 full join t8 using (x);
select pg_get_viewdef('v_full', true);
create view v_full2 as select x as a from t7 full join t8 using (x);
select pg_get_viewdef('v_full2', true);
create view v_full_alias as select * from (t7 full join t8 using (x)) f;
select pg_get_viewdef('v_full_alias', true);
create view v_aliascols as select * from (t7 full join t8 using (x)) f(p, q, r);
select pg_get_viewdef('v_aliascols', true);

-- aliases that collide with an outer query's
create view v_same as
select ss.b, ss.y, same.z, same.c from (select * from (t4 cross join t7) same) ss, (t8 cross join t1a) same;
select pg_get_viewdef('v_same', true);

-- functional dependency on the primary key
create table pk (key int primary key, data varchar(20));
create view v_pk as select * from pk group by key;
alter table pk drop constraint pk_pkey;
create view v_pk2 as select from pk group by key having length(data) > 0;
select pg_get_viewdef('v_pk', true);
alter table pk drop constraint pk_pkey cascade;
select count(*) from pg_class where relname = 'v_pk';

-- temporary views
create temp table tmp (a int);
create temp sequence tmpseq;
create view v_tmp as select * from tmp;
create view v_tmpseq as select nextval('tmpseq');
create schema vs;
create view vs.v_tmp as select * from tmp;
select relname from pg_class where relname like 'v\_tmp%' order by 1;

-- assorted
create view v_any as
select 'foo'::text = any((select array['abc','def','foo']::text[])::text[]) c1;
select pg_get_viewdef('v_any', true);
create view v_rowany as select (x, y) <= any (values (1, 2), (3, 4)) as c from t7;
select pg_get_viewdef('v_rowany', true);
create view v_funcs as
select * from collation for ('x'::text) col, system_user, substring('foo' from 'oo') as ss;
select pg_get_viewdef('v_funcs', true);

create table ct (f1 text, f2 text, f3 text, f4 text);
alter table ct drop column f2;
create function ctf() returns setof ct language sql as $$ select 'foo'::text, 'bar'::text, '42'::text $$;
create view v_ct as select t.* from ctf() t;
select pg_get_viewdef('v_ct', true);
alter table ct drop column f3;  -- fails, the view names it
select pg_get_viewdef('v_ct', true);
