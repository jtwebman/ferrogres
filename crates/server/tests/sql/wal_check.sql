select count(*), sum(a), sum(length(b)) from t;
select a, b from t where a < 20 or a > 100000 order by a;
select count(*), sum(length(v)), sum(id) from big;
select count(*), sum(a), sum(c) from pop;
-- never a value handed out before the crash
select nextval('s') > 40, nextval('s0') > 2, nextval('s3') > 2, nextval('s4') > 501, nextval('s5') > 300, nextval('s6') > 2;
select * from tr;
select * from tr2;
select relname from pg_class where relname in ('t', 'gone', 'ab', 'ul') order by 1;
select datname from pg_database order by 1;
select * from mx order by id;
select * from mx where id = 2 for update;
select count(*), sum(id) from gd;
create extension amcheck;
select bt_index_check('t_pkey', true), bt_index_check('t_b', true),
  bt_index_check('big_pkey', true), bt_index_check('pop_b', true);
select gin_index_check('t_arr'), gin_index_check('gd_a');
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*) from t where a between 100 and 200;
select count(*) from t where b > 'v39';
select count(*) from t where p <@ box '(0,0),(10,10)';
select count(*), sum(a) from hw where a = 7;
select count(*) from hw where a = 5;
select count(*) from hw where a = 8;
select count(*) from hw where a = 9;
select a from hw where b = md5('4321');
set enable_bitmapscan = on;
select count(*) from t where arr @> '{3}';
select count(*), sum(id) from gd where a @> '{0}';
select count(*), sum(id) from gd where a @> '{2}';
\c waldb
select count(*), sum(x) from indb;
