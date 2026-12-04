-- generate_series(timestamp[tz]) row estimates (generate_series_timestamp_support)
explain (costs off, analyze off) select * from generate_series(timestamptz '2024-02-01', timestamptz '2024-03-01', interval '7 day') g(s);
explain select * from generate_series(timestamp '2024-02-01', timestamp '2024-03-01', interval '1 day') g(s);
explain select * from generate_series(timestamptz '2024-03-01', timestamptz '2024-02-01', interval '-1 day', 'UTC') g(s);
-- SQLValueFunction precision warnings
SELECT current_time = current_time(7);
SELECT localtimestamp = localtimestamp(7);
SELECT current_timestamp(7) is not null, localtime(8) is not null;
-- hashed / non-hashed ScalarArrayOp with a PL operator function
begin;

create type myint;
create function myintin(cstring) returns myint strict immutable language
  internal as 'int4in';
create function myintout(myint) returns cstring strict immutable language
  internal as 'int4out';
create function myinthash(myint) returns integer strict immutable language
  internal as 'hashint4';

create type myint (input = myintin, output = myintout, like = int4);

create cast (int4 as myint) without function;
create cast (myint as int4) without function;

create function myinteq(myint, myint) returns bool as $$
begin
  if $1 is null and $2 is null then
    return true;
  else
    return $1::int = $2::int;
  end if;
end;
$$ language plpgsql immutable;

create function myintne(myint, myint) returns bool as $$
begin
  return not myinteq($1, $2);
end;
$$ language plpgsql immutable;

create operator = (
  leftarg    = myint,
  rightarg   = myint,
  commutator = =,
  negator    = <>,
  procedure  = myinteq,
  restrict   = eqsel,
  join       = eqjoinsel,
  merges
);

create operator <> (
  leftarg    = myint,
  rightarg   = myint,
  commutator = <>,
  negator    = =,
  procedure  = myintne,
  restrict   = eqsel,
  join       = eqjoinsel,
  merges
);

create operator class myint_ops
default for type myint using hash as
  operator    1   =  (myint, myint),
  function    1   myinthash(myint);

create table inttest (a myint);

select
  a,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed
from inttest;

select
  a,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
 from inttest;

select
  a,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed
from inttest;

select
  a,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
from inttest;

create or replace function myinteq(myint, myint) returns bool as $$
begin
  if $1 is null and $2 is null then
    return false;
  else
    return $1::int = $2::int;
  end if;
end;
$$ language plpgsql immutable;

select
  a,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed
from inttest;

select
  a,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
 from inttest;

select
  a,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed
from inttest;

select
  a,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
from inttest;

create or replace function myinteq(myint, myint) returns bool as $$
begin
  if $1 is null and $2 is null then
    return false;
  else
    return coalesce($1::int,0) = coalesce($2::int, 0);
  end if;
end;
$$ language plpgsql immutable;

select
  a,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed,
  a in (0::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed_zero,
  a in (0::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed_zero
from inttest;

select
  a,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
 from inttest;

select
  a,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as not_hashed,
  a not in (1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint,9::myint) as hashed,
  a not in (0::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed_zero,
  a not in (0::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed_zero
from inttest;

select
  a,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint) as not_hashed,
  a not in (null::myint,1::myint,2::myint,3::myint,4::myint,5::myint,6::myint,7::myint,8::myint) as hashed
from inttest;


rollback;
-- DEFAULT kept in multi-row VALUES of a rule action
create temp table rules_log (f1 int, f2 int, tag text, id serial, t2 bigint default 7);
create temp table rules_src(f1 int, f2 int default 0);
create rule r1 as on update to rules_src do also insert into rules_log values (old.f1, old.f2, 'old', default, default), (new.f1, new.f2, 'new', default, 3);
insert into rules_src values (1, 2);
update rules_src set f2 = f2 + 1;
select * from rules_log;
insert into rules_log values (1,1,'x',default,default), (2,2,'y',5,default);
insert into rules_log (tag, id) values ('a', default), ('b', default);
select * from rules_log order by id;
select definition from pg_rules where tablename = 'rules_src';
-- multiple-column SET with indirection deparsed
create temp table rule_t1(f1 int, f2 int);
create temp table rule_dest(f1 int, f2 int[], tag text);
create rule rr as on update to rule_t1 do instead UPDATE rule_dest trgt
  SET (f2[1], f1, tag) = (SELECT new.f2, new.f1, 'updated'::varchar)
  WHERE trgt.f1 = new.f1 RETURNING new.*;
select definition from pg_rules where tablename = 'rule_t1';
-- pg_get_functiondef with SET parameters
CREATE FUNCTION func_with_set_params() RETURNS integer
    AS 'select 1;'
    LANGUAGE SQL
    SET search_path TO PG_CATALOG
    SET extra_float_digits TO 2
    SET work_mem TO '4MB'
    SET datestyle to iso, mdy
    SET temp_tablespaces to NULL
    SET local_preload_libraries TO "Mixed/Case", 'c:/''a"/path', '', '0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789'
    SET DateStyle to 'ISO, dmy'
    IMMUTABLE STRICT;
SELECT proconfig, pg_get_functiondef('func_with_set_params()'::regprocedure) FROM pg_proc WHERE proname = 'func_with_set_params';
drop function func_with_set_params;
-- planner support function (regress.c test_support_func)
create table ts_tenk (unique1 int, unique2 int, hundred int);
insert into ts_tenk select (i * 7919) % 10000, i, i % 100 from generate_series(0, 9999) i;
create unique index ts_tenk_unique1 on ts_tenk (unique1); create table ts_tenk2 as select * from ts_tenk; create unique index ts_tenk2_unique1 on ts_tenk2 (unique1); vacuum analyze ts_tenk2;
vacuum analyze ts_tenk;
CREATE FUNCTION my_int_eq(int, int) RETURNS bool LANGUAGE internal STRICT IMMUTABLE PARALLEL SAFE AS $$int4eq$$;
EXPLAIN (COSTS OFF) SELECT * FROM ts_tenk a JOIN ts_tenk2 b ON a.unique1 = b.unique1 WHERE my_int_eq(a.unique2, 42);
CREATE FUNCTION test_support_func(internal) RETURNS internal AS '@REGRESSLIB@', 'test_support_func' LANGUAGE C STRICT;
ALTER FUNCTION my_int_eq(int, int) SUPPORT test_support_func;
EXPLAIN (COSTS OFF) SELECT * FROM ts_tenk a JOIN ts_tenk2 b ON a.unique1 = b.unique1 WHERE my_int_eq(a.unique2, 42);
CREATE FUNCTION my_gen_series(int, int) RETURNS SETOF integer LANGUAGE internal STRICT IMMUTABLE PARALLEL SAFE AS $$generate_series_int4$$ SUPPORT test_support_func;
EXPLAIN (COSTS OFF) SELECT * FROM ts_tenk a JOIN my_gen_series(1,1000) g ON a.unique1 = g;
EXPLAIN (COSTS OFF) SELECT * FROM ts_tenk a JOIN my_gen_series(1,10) g ON a.unique1 = g;
-- pg_log_backend_memory_contexts of the checkpointer
SELECT pg_log_backend_memory_contexts(pid) FROM pg_stat_activity WHERE backend_type = 'checkpointer';
SELECT backend_type, datid, usename, state FROM pg_stat_activity WHERE backend_type = 'checkpointer';
-- MERGE in a BEGIN ATOMIC body (stored tree round trip, deparse)
CREATE TABLE rule_merge1 (a int, b text);
CREATE TABLE sf_target(id int, data text, filling int[]);
CREATE FUNCTION merge_sf_test()
 RETURNS TABLE(action text, a int, b text,
               id int, data text, filling int[],
               old_id int, old_data text, old_filling int[],
               new_id int, new_data text, new_filling int[])
 LANGUAGE sql
BEGIN ATOMIC
 MERGE INTO sf_target t
   USING rule_merge1 s
   ON (s.a = t.id)
WHEN MATCHED
   AND (s.a + t.id) = 42
   THEN UPDATE SET data = repeat(t.data, s.a) || s.b, id = length(s.b)
WHEN NOT MATCHED
   AND (s.b IS NOT NULL)
   THEN INSERT (data, id)
   VALUES (s.b, s.a)
WHEN MATCHED
   AND length(s.b || t.data) > 10
   THEN UPDATE SET data = s.b
WHEN MATCHED
   AND s.a > 200
   THEN UPDATE SET filling[s.a] = t.id
WHEN MATCHED
   AND s.a > 100
   THEN DELETE
WHEN MATCHED
   THEN DO NOTHING
WHEN NOT MATCHED
   AND s.a > 200
   THEN INSERT DEFAULT VALUES
WHEN NOT MATCHED
   AND s.a > 100
   THEN INSERT (id, data) OVERRIDING USER VALUE
   VALUES (s.a, DEFAULT)
WHEN NOT MATCHED
   AND s.a > 0
   THEN INSERT
   VALUES (s.a, s.b, DEFAULT)
WHEN NOT MATCHED
   THEN INSERT (filling[1], id)
   VALUES (s.a, s.a)
RETURNING
   WITH (OLD AS o, NEW AS n)
   merge_action() AS action, *, o.*, n.*;
END;
CREATE FUNCTION merge_sf_test2()
 RETURNS void
 LANGUAGE sql
BEGIN ATOMIC
 MERGE INTO sf_target t
   USING rule_merge1 s
   ON (s.a = t.id)
WHEN NOT MATCHED
   THEN INSERT (data, id)
   VALUES (s.a, s.a)
WHEN MATCHED
   THEN UPDATE SET data = s.b
WHEN NOT MATCHED BY SOURCE
SELECT pg_get_functiondef('merge_sf_test'::regproc);
insert into rule_merge1 values (1,'a'),(2,'bb'),(300,'c');
select * from merge_sf_test();
CREATE FUNCTION merge_sf_test2() RETURNS void LANGUAGE sql BEGIN ATOMIC MERGE INTO sf_target t USING rule_merge1 s ON (s.a = t.id) WHEN NOT MATCHED THEN INSERT (data, id) VALUES (s.a, s.a) WHEN MATCHED THEN UPDATE SET data = s.b WHEN NOT MATCHED BY SOURCE THEN DELETE; END;
SELECT pg_get_functiondef('merge_sf_test2'::regproc);
DROP FUNCTION merge_sf_test;
DROP FUNCTION merge_sf_test2;
DROP TABLE sf_target;
DROP TABLE rule_merge1;
-- multi-row VALUES DEFAULT through views and generated columns
create table d (a int default 5, b int default 9);
create view dv as select * from d;
insert into dv values (default, 1), (2, default);
alter view dv alter a set default 100;
insert into dv values (default, 1), (2, default);
select * from d order by a, b;
create table gt1 (a int, b int generated always as (a*2) stored);
create view gt1v as select * from gt1;
insert into gt1v values (6, default), (7, default);
insert into gt1v values (6, default), (7, 7);
insert into gt1 values (8, default), (9, default);
select * from gt1 order by a;
drop view gt1v, dv;
drop table gt1, d;
