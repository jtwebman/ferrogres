-- P1-178: EXPLAIN [ANALYZE] of SELECT INTO / CREATE TABLE AS / EXECUTE, and
-- hash partition keys with user-defined operator classes.
create table src (a int);
insert into src values (1), (2), (3);
explain (costs off) select a into t1 from src;
explain (analyze, costs off, timing off, summary off, buffers off) select a into t1 from src;
select count(*) from t1;
explain (costs off) create table t2 as select a from src with no data;
explain (analyze, costs off, timing off, summary off, buffers off) create table t2 as select a from src with no data;
select count(*) from t2;
prepare p as select generate_series(1, 3);
explain (analyze, costs off, timing off, summary off, buffers off) create table t3 (a) as execute p;
select count(*) from t3;
explain (analyze, costs off, timing off, summary off, buffers off) create table t4 (a) as execute p with no data;
explain (costs off) create materialized view mv1 as select a from src;
explain (analyze, costs off, timing off, summary off, buffers off) create materialized view mv1 as select a from src;
select count(*) from mv1;
declare c cursor for select 1 into t5;

create function dummy_hashint4(a int4, seed int8) returns int8 as
$$ begin return (a + seed); end; $$ language plpgsql immutable;
create operator class custom_opclass for type int4 using hash as
operator 1 = , function 2 dummy_hashint4(int4, int8);
create table hp (a int, b int) partition by hash (a custom_opclass, b custom_opclass);
create table hp1 partition of hp for values with (modulus 2, remainder 1);
create table hp2 partition of hp for values with (modulus 4, remainder 2);
create table hp3 partition of hp for values with (modulus 8, remainder 0);
create table hp4 partition of hp for values with (modulus 8, remainder 4);
insert into hp1 values (1, 1);
insert into hp2 values (2, 5);
insert into hp4 values (3, 4);
update hp1 set a = 3, b = 4 where a = 1;
update hp set b = b - 1 where b = 1;
update hp set b = b + 8 where b = 1;
select tableoid::regclass, * from hp order by a, b;
insert into hp values (7, 7);
select tableoid::regclass, * from hp where a = 7;

create function part_hashint4_error(value int4, seed int8) returns int8
language sql strict immutable as
$$ select value + seed + random()::int/0 $$;
create operator class part_bad_ops for type int4 using hash as
  function 2 part_hashint4_error(int4, int8);
create table pt(i int) partition by hash (i part_bad_ops);
create table pt1 partition of pt for values with (modulus 4, remainder 0);
insert into pt values (1);
insert into pt values (1);
