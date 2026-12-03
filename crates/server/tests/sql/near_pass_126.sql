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

-- ALTER TYPE ALTER ATTRIBUTE: a composite used by an expression index column,
-- or as a partition key expression's result type
CREATE TYPE np_ty AS (a int, b text);
CREATE TABLE np_t1 (x int, y text);
CREATE INDEX np_t1_idx ON np_t1((row(x,y)::np_ty));
ALTER TYPE np_ty ALTER ATTRIBUTE b TYPE varchar;
DROP INDEX np_t1_idx;
CREATE FUNCTION np_f(int) RETURNS np_ty IMMUTABLE LANGUAGE sql AS $$ SELECT ROW($1, 'x')::np_ty $$;
CREATE TABLE np_p (c int) PARTITION BY LIST (np_f(c));
ALTER TYPE np_ty ALTER ATTRIBUTE b TYPE varchar;
DROP TABLE np_p;
DROP FUNCTION np_f(int);
DROP TABLE np_t1;
DROP TYPE np_ty;

-- CLUSTER on an expression index calls the expression once per row
create function np_fn(int) returns int immutable language plpgsql as $$
  begin raise notice 'called %', $1; return $1; end; $$;
create table np_cl (i int);
insert into np_cl values (2), (1);
create index np_cl_idx on np_cl (np_fn(i));
cluster np_cl using np_cl_idx;
select * from np_cl;
drop table np_cl;
drop function np_fn(int);
