-- P1-119: what catalog_rewrite.sql left, read back (after a reconnect, a
-- crash recovery or by stock).
select relname, relkind from pg_class
  where relname in ('before_t', 'after_t', 'after_t_pkey') order by 1;
select attname, atttypid::regtype from pg_attribute
  where attrelid = 'after_t'::regclass and attnum > 0 order by attnum;
select count(*), sum(a), sum(c) from after_t;
select a, length(b), md5(b) from before_t order by a;
select f_before() = 'body ' || repeat('of a long function ', 200), f_after();
select obj_description('before_t'::regclass, 'pg_class'), obj_description('after_t'::regclass, 'pg_class');
select datname from pg_database where datname in ('postgres', 'template1') order by 1;
select amname from pg_am where amname in ('btree', 'heap') order by 1;
create table check_t (x int);
insert into check_t values (1);
select * from check_t;
drop table check_t;
