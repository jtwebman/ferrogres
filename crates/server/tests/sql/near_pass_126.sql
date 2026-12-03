-- DROP COLLATION CASCADE takes an index using it with it
create collation np_c from "C";
create table np_t (a int, b text);
create index np_i on np_t (b collate np_c);
drop collation np_c cascade;
select relname from pg_class where relname like 'np\_%' order by 1;
select count(*) from pg_index where indrelid not in (select oid from pg_class);
drop table np_t;

-- COPY: unpopulated matview, FREEZE on a foreign table, overlong constant default
create materialized view np_mv as select 1 as id with no data;
copy np_mv(id) to stdout with (header);
refresh materialized view np_mv;
copy np_mv(id) to stdout with (header);
drop materialized view np_mv;
create foreign data wrapper np_w;
create server np_s foreign data wrapper np_w;
create foreign table np_ft (a int) server np_s;
begin;
copy np_ft from stdin (freeze);
rollback;
drop server np_s cascade;
drop foreign data wrapper np_w;
create temp table np_over (col1 varchar(5) default 'more than 5 chars', col2 varchar(5));
copy np_over (col2) from stdin;
copy np_over from stdin (default '');

-- REINDEX CONCURRENTLY refuses a transaction block
create table np_r (a int primary key);
begin;
reindex table concurrently np_r;
rollback;
reindex table concurrently np_r;
drop table np_r;
