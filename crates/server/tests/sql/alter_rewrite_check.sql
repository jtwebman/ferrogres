create extension if not exists amcheck;
select bt_index_check(c.oid, true) from pg_class c
  where relname in ('ra_pkey', 'ra_b', 'ra_e', 'rb_pkey', 'rb_v', 'rc_pkey') order by relname;
select gin_index_check('ra_c');
select relname, relkind, relpersistence from pg_class
  where relname like 'r_\_%' order by 1;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*), sum(a) from ra where b = 'x17';
select count(*) from ra where e = 400;
select a from ra where a in (1, 2000, 3999) order by 1;
select count(*) from rb where k = 'k77';
select count(*) from rb where v = 'w42';
select count(*) from rc where id between 100 and 199;
reset enable_bitmapscan;
select count(*) from ra where c @> array[7::bigint];
select count(*) from ra where d <@ box '((0,0),(10,10))';
select count(*) from ra where b = 'x5';
