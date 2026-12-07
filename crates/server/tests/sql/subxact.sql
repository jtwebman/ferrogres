-- Subtransactions (P2-7): the savepoint parts of upstream transactions.sql
-- (no SQL cursors yet), exception blocks from plpgsql_trap.sql (no timeout) and
-- plpgsql.sql (not leaker_1: field of a record-returning call), then ferrogres
-- additions. Must match stock.
--
-- TRANSACTIONS
--

BEGIN;

CREATE TABLE xacttest (a smallint, b real);
INSERT INTO xacttest VALUES
  (56, 7.8),
  (100, 99.097),
  (0, 0.09561),
  (42, 324.78);
INSERT INTO xacttest (a, b) VALUES (777, 777.777);

END;


-- Read-only tests

CREATE TABLE writetest (a int);
CREATE TEMPORARY TABLE temptest (a int);

BEGIN;
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ ONLY, DEFERRABLE; -- ok
SELECT * FROM writetest; -- ok
SET TRANSACTION READ WRITE; --fail
COMMIT;

BEGIN;
SET TRANSACTION READ ONLY; -- ok
SET TRANSACTION READ WRITE; -- ok
SET TRANSACTION READ ONLY; -- ok
SELECT * FROM writetest; -- ok
SAVEPOINT x;
SET TRANSACTION READ ONLY; -- ok
SELECT * FROM writetest; -- ok
SET TRANSACTION READ ONLY; -- ok
SET TRANSACTION READ WRITE; --fail
COMMIT;

BEGIN;
SET TRANSACTION READ WRITE; -- ok
SAVEPOINT x;
SET TRANSACTION READ WRITE; -- ok
SET TRANSACTION READ ONLY; -- ok
SELECT * FROM writetest; -- ok
SET TRANSACTION READ ONLY; -- ok
SET TRANSACTION READ WRITE; --fail
COMMIT;

BEGIN;
SET TRANSACTION READ WRITE; -- ok
SAVEPOINT x;
SET TRANSACTION READ ONLY; -- ok
SELECT * FROM writetest; -- ok
ROLLBACK TO SAVEPOINT x;
SHOW transaction_read_only;  -- off
SAVEPOINT y;
SET TRANSACTION READ ONLY; -- ok
SELECT * FROM writetest; -- ok
RELEASE SAVEPOINT y;
SHOW transaction_read_only;  -- off
-- Subtransactions, basic tests
-- create & drop tables
SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE;
CREATE TABLE trans_foobar (a int);
BEGIN;
	CREATE TABLE trans_foo (a int);
	SAVEPOINT one;
		DROP TABLE trans_foo;
		CREATE TABLE trans_bar (a int);
	ROLLBACK TO SAVEPOINT one;
	RELEASE SAVEPOINT one;
	SAVEPOINT two;
		CREATE TABLE trans_baz (a int);
	RELEASE SAVEPOINT two;
	drop TABLE trans_foobar;
	CREATE TABLE trans_barbaz (a int);
COMMIT;
-- should exist: trans_barbaz, trans_baz, trans_foo
SELECT * FROM trans_foo;		-- should be empty
SELECT * FROM trans_bar;		-- shouldn't exist
SELECT * FROM trans_barbaz;	-- should be empty
SELECT * FROM trans_baz;		-- should be empty

-- inserts
BEGIN;
	INSERT INTO trans_foo VALUES (1);
	SAVEPOINT one;
		INSERT into trans_bar VALUES (1);
	ROLLBACK TO one;
	RELEASE SAVEPOINT one;
	SAVEPOINT two;
		INSERT into trans_barbaz VALUES (1);
	RELEASE two;
	SAVEPOINT three;
		SAVEPOINT four;
			INSERT INTO trans_foo VALUES (2);
		RELEASE SAVEPOINT four;
	ROLLBACK TO SAVEPOINT three;
	RELEASE SAVEPOINT three;
	INSERT INTO trans_foo VALUES (3);
COMMIT;
SELECT * FROM trans_foo;		-- should have 1 and 3
SELECT * FROM trans_barbaz;	-- should have 1

-- test whole-tree commit
BEGIN;
	SAVEPOINT one;
		SELECT trans_foo;
	ROLLBACK TO SAVEPOINT one;
	RELEASE SAVEPOINT one;
	SAVEPOINT two;
		CREATE TABLE savepoints (a int);
		SAVEPOINT three;
			INSERT INTO savepoints VALUES (1);
			SAVEPOINT four;
				INSERT INTO savepoints VALUES (2);
				SAVEPOINT five;
					INSERT INTO savepoints VALUES (3);
				ROLLBACK TO SAVEPOINT five;
COMMIT;
COMMIT;		-- should not be in a transaction block
SELECT * FROM savepoints;

-- test whole-tree rollback
BEGIN;
	SAVEPOINT one;
		DELETE FROM savepoints WHERE a=1;
	RELEASE SAVEPOINT one;
	SAVEPOINT two;
		DELETE FROM savepoints WHERE a=1;
		SAVEPOINT three;
			DELETE FROM savepoints WHERE a=2;
ROLLBACK;
COMMIT;		-- should not be in a transaction block

SELECT * FROM savepoints;

-- test whole-tree commit on an aborted subtransaction
BEGIN;
	INSERT INTO savepoints VALUES (4);
	SAVEPOINT one;
		INSERT INTO savepoints VALUES (5);
		SELECT trans_foo;
COMMIT;
SELECT * FROM savepoints;

BEGIN;
	INSERT INTO savepoints VALUES (6);
	SAVEPOINT one;
		INSERT INTO savepoints VALUES (7);
	RELEASE SAVEPOINT one;
	INSERT INTO savepoints VALUES (8);
COMMIT;
-- rows 6 and 8 should have been created by the same xact
SELECT a.xmin = b.xmin FROM savepoints a, savepoints b WHERE a.a=6 AND b.a=8;
-- rows 6 and 7 should have been created by different xacts
SELECT a.xmin = b.xmin FROM savepoints a, savepoints b WHERE a.a=6 AND b.a=7;

BEGIN;
	INSERT INTO savepoints VALUES (9);
	SAVEPOINT one;
		INSERT INTO savepoints VALUES (10);
	ROLLBACK TO SAVEPOINT one;
		INSERT INTO savepoints VALUES (11);
COMMIT;
SELECT a FROM savepoints WHERE a in (9, 10, 11);
-- rows 9 and 11 should have been created by different xacts
SELECT a.xmin = b.xmin FROM savepoints a, savepoints b WHERE a.a=9 AND b.a=11;

BEGIN;
	INSERT INTO savepoints VALUES (12);
	SAVEPOINT one;
		INSERT INTO savepoints VALUES (13);
		SAVEPOINT two;
			INSERT INTO savepoints VALUES (14);
	ROLLBACK TO SAVEPOINT one;
		INSERT INTO savepoints VALUES (15);
		SAVEPOINT two;
			INSERT INTO savepoints VALUES (16);
			SAVEPOINT three;
				INSERT INTO savepoints VALUES (17);
COMMIT;
SELECT a FROM savepoints WHERE a BETWEEN 12 AND 17;

BEGIN;
	INSERT INTO savepoints VALUES (18);
	SAVEPOINT one;
		INSERT INTO savepoints VALUES (19);
		SAVEPOINT two;
			INSERT INTO savepoints VALUES (20);
	ROLLBACK TO SAVEPOINT one;
		INSERT INTO savepoints VALUES (21);
	ROLLBACK TO SAVEPOINT one;
		INSERT INTO savepoints VALUES (22);
COMMIT;
SELECT a FROM savepoints WHERE a BETWEEN 18 AND 22;

DROP TABLE savepoints;

-- only in a transaction block:
SAVEPOINT one;
ROLLBACK TO SAVEPOINT one;
RELEASE SAVEPOINT one;

-- Only "rollback to" allowed in aborted state
BEGIN;
  SAVEPOINT one;
  SELECT 0/0;
  SAVEPOINT two;    -- ignored till the end of ...
  RELEASE SAVEPOINT one;      -- ignored till the end of ...
  ROLLBACK TO SAVEPOINT one;
  SELECT 1;
COMMIT;
SELECT 1;			-- this should work

-- check non-transactional behavior of cursors
-- test case for problems with revalidating an open relation during abort
create function inverse(int) returns float8 as
$$
begin
  analyze revalidate_bug;
  return 1::float8/$1;
exception
  when division_by_zero then return 0;
end$$ language plpgsql volatile;

create table revalidate_bug (c float8 unique);
insert into revalidate_bug values (1);
insert into revalidate_bug values (inverse(0));

drop table revalidate_bug;
drop function inverse(int);


-- verify that cursors created during an aborted subtransaction are
-- closed, but that we do not rollback the effect of any FETCHs
-- performed in the aborted subtransaction
begin;

savepoint x;

-- Tests for AND CHAIN

CREATE TABLE trans_abc (a int);

-- set nondefault value so we have something to override below
SET default_transaction_read_only = on;

START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE, DEFERRABLE;
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES (1);
INSERT INTO trans_abc VALUES (2);
COMMIT AND CHAIN;  -- TBLOCK_END
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES ('error');
INSERT INTO trans_abc VALUES (3);  -- check it's really aborted
COMMIT AND CHAIN;  -- TBLOCK_ABORT_END
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES (4);
COMMIT;

START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE, DEFERRABLE;
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
SAVEPOINT x;
INSERT INTO trans_abc VALUES ('error');
COMMIT AND CHAIN;  -- TBLOCK_ABORT_PENDING
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES (5);
COMMIT;

START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE, DEFERRABLE;
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
SAVEPOINT x;
COMMIT AND CHAIN;  -- TBLOCK_SUBCOMMIT
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
COMMIT;

START TRANSACTION ISOLATION LEVEL READ COMMITTED, READ WRITE, DEFERRABLE;
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
SAVEPOINT x;
COMMIT AND CHAIN;  -- TBLOCK_SUBCOMMIT
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
COMMIT;

-- different mix of options just for fun
START TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ WRITE, NOT DEFERRABLE;
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES (6);
ROLLBACK AND CHAIN;  -- TBLOCK_ABORT_PENDING
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
INSERT INTO trans_abc VALUES ('error');
ROLLBACK AND CHAIN;  -- TBLOCK_ABORT_END
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
ROLLBACK;

-- failed transaction with characteristics set by START TRANSACTION.
START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE, DEFERRABLE;
INSERT INTO trans_abc VALUES ('error');
COMMIT AND CHAIN;  -- TBLOCK_ABORT_END
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
ROLLBACK;

-- failed transaction with characteristics set by SET TRANSACTION.
START TRANSACTION;
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE, READ WRITE, DEFERRABLE;
INSERT INTO trans_abc VALUES ('error');
ROLLBACK AND CHAIN;  -- TBLOCK_ABORT_END
SHOW transaction_isolation;
SHOW transaction_read_only;
SHOW transaction_deferrable;
ROLLBACK;

-- read-only set in a subtransaction, not inherited by the next transaction
START TRANSACTION READ WRITE;
SAVEPOINT x;
SET TRANSACTION READ ONLY;
COMMIT AND CHAIN;  -- TBLOCK_SUBCOMMIT
SHOW transaction_read_only;
ROLLBACK;

START TRANSACTION READ WRITE;
SAVEPOINT x;
SET TRANSACTION READ ONLY;
ROLLBACK AND CHAIN;  -- TBLOCK_ABORT_PENDING
SHOW transaction_read_only;
ROLLBACK;

-- not allowed outside a transaction block
COMMIT AND CHAIN;  -- error
ROLLBACK AND CHAIN;  -- error

SELECT * FROM trans_abc ORDER BY 1;

RESET default_transaction_read_only;

-- plpgsql_trap.sql
--
-- Test error trapping
--

create function trap_zero_divide(int) returns int as $$
declare x int;
	sx smallint;
begin
	begin	-- start a subtransaction
		raise notice 'should see this';
		x := 100 / $1;
		raise notice 'should see this only if % <> 0', $1;
		sx := $1;
		raise notice 'should see this only if % fits in smallint', $1;
		if $1 < 0 then
			raise exception '% is less than zero', $1;
		end if;
	exception
		when division_by_zero then
			raise notice 'caught division_by_zero';
			x := -1;
		when NUMERIC_VALUE_OUT_OF_RANGE then
			raise notice 'caught numeric_value_out_of_range';
			x := -2;
	end;
	return x;
end$$ language plpgsql;

select trap_zero_divide(50);
select trap_zero_divide(0);
select trap_zero_divide(100000);
select trap_zero_divide(-100);

create table match_source as
  select x as id, x*10 as data, x/10 as ten from generate_series(1,100) x;

create function trap_matching_test(int) returns int as $$
declare x int;
	sx smallint;
	y int;
begin
	begin	-- start a subtransaction
		x := 100 / $1;
		sx := $1;
		select into y data from match_source where id =
			(select id from match_source b where ten = $1);
	exception
		when data_exception then  -- category match
			raise notice 'caught data_exception';
			x := -1;
		when NUMERIC_VALUE_OUT_OF_RANGE OR CARDINALITY_VIOLATION then
			raise notice 'caught numeric_value_out_of_range or cardinality_violation';
			x := -2;
	end;
	return x;
end$$ language plpgsql;

select trap_matching_test(50);
select trap_matching_test(0);
select trap_matching_test(100000);
select trap_matching_test(1);

create temp table foo (f1 int);

create function subxact_rollback_semantics() returns int as $$
declare x int;
begin
  x := 1;
  insert into foo values(x);
  begin
    x := x + 1;
    insert into foo values(x);
    raise exception 'inner';
  exception
    when others then
      x := x * 10;
  end;
  insert into foo values(x);
  return x;
end$$ language plpgsql;

select subxact_rollback_semantics();
select * from foo;
drop table foo;

-- Test for pass-by-ref values being stored in proper context
create function test_variable_storage() returns text as $$
declare x text;
begin
  x := '1234';
  begin
    x := x || '5678';
    -- force error inside subtransaction SPI context
    perform trap_zero_divide(-100);
  exception
    when others then
      x := x || '9012';
  end;
  return x;
end$$ language plpgsql;

select test_variable_storage();

--
-- test foreign key error trapping
--

create temp table root(f1 int primary key);

create temp table leaf(f1 int references root deferrable);

insert into root values(1);
insert into leaf values(1);
insert into leaf values(2);	-- fails

create function trap_foreign_key(int) returns int as $$
begin
	begin	-- start a subtransaction
		insert into leaf values($1);
	exception
		when foreign_key_violation then
			raise notice 'caught foreign_key_violation';
			return 0;
	end;
	return 1;
end$$ language plpgsql;

create function trap_foreign_key_2() returns int as $$
begin
	begin	-- start a subtransaction
		set constraints all immediate;
	exception
		when foreign_key_violation then
			raise notice 'caught foreign_key_violation';
			return 0;
	end;
	return 1;
end$$ language plpgsql;

select trap_foreign_key(1);
select trap_foreign_key(2);	-- detects FK violation

begin;
  set constraints all deferred;
  select trap_foreign_key(2);	-- should not detect FK violation
  savepoint x;
    set constraints all immediate; -- fails
  rollback to x;
  select trap_foreign_key_2();  -- detects FK violation
commit;				-- still fails

drop function trap_foreign_key(int);
drop function trap_foreign_key_2();

-- plpgsql.sql
-- Test for appropriate cleanup of non-simple expression evaluations
-- (bug in all versions prior to August 2010)

CREATE FUNCTION nonsimple_expr_test() RETURNS text[] AS $$
DECLARE
  arr text[];
  lr text;
  i integer;
BEGIN
  arr := array[array['foo','bar'], array['baz', 'quux']];
  lr := 'fool';
  i := 1;
  -- use sub-SELECTs to make expressions non-simple
  arr[(SELECT i)][(SELECT i+1)] := (SELECT lr);
  RETURN arr;
END;
$$ LANGUAGE plpgsql;

SELECT nonsimple_expr_test();

DROP FUNCTION nonsimple_expr_test();

CREATE FUNCTION nonsimple_expr_test() RETURNS integer AS $$
declare
   i integer NOT NULL := 0;
begin
  begin
    i := (SELECT NULL::integer);  -- should throw error
  exception
    WHEN OTHERS THEN
      i := (SELECT 1::integer);
  end;
  return i;
end;
$$ LANGUAGE plpgsql;

SELECT nonsimple_expr_test();

DROP FUNCTION nonsimple_expr_test();

create function error1(text) returns text language sql as
$$ SELECT relname::text FROM pg_class c WHERE c.oid = $1::regclass $$;

create function error2(p_name_table text) returns text language plpgsql as $$
begin
  return error1(p_name_table);
end$$;

BEGIN;
create table public.stuffs (stuff text);
SAVEPOINT a;
select error2('nonexistent.stuffs');
ROLLBACK TO a;
select error2('public.stuffs');
rollback;

drop function error2(p_name_table text);
drop function error1(text);

-- Test for proper handling of cast-expression caching

create function sql_to_date(integer) returns date as $$
select $1::text::date
$$ language sql immutable strict;

create cast (integer as date) with function sql_to_date(integer) as assignment;

create function cast_invoker(integer) returns date as $$
begin
  return $1;
end$$ language plpgsql;

select cast_invoker(20150717);
select cast_invoker(20150718);  -- second call crashed in pre-release 9.5

begin;
select cast_invoker(20150717);
select cast_invoker(20150718);
savepoint s1;
select cast_invoker(20150718);
select cast_invoker(-1); -- fails
rollback to savepoint s1;
select cast_invoker(20150719);
select cast_invoker(20150720);
commit;

drop function cast_invoker(integer);
drop function sql_to_date(integer) cascade;


-- ferrogres additions
-- catalog changes undone by ROLLBACK TO
create table sp_keep (a int, b text);
insert into sp_keep values (1, 'one'), (2, 'two');
begin;
savepoint s1;
drop table sp_keep;
select * from sp_keep;
rollback to s1;
select * from sp_keep order by a;
savepoint s2;
alter table sp_keep add column c int default 7;
alter table sp_keep rename to sp_renamed;
select * from sp_renamed order by a;
rollback to s2;
select * from sp_keep order by a;
select * from sp_renamed;
rollback to s2;
create table sp_new (x int);
insert into sp_new values (1);
release s2;
savepoint s3;
update sp_keep set b = 'uno' where a = 1;
delete from sp_keep where a = 2;
insert into sp_keep values (3, 'three');
select * from sp_keep order by a;
rollback to s3;
update sp_keep set b = 'eins' where a = 1;
commit;
select * from sp_keep order by a;
select * from sp_new;
select count(*) from pg_class where relname in ('sp_keep', 'sp_new', 'sp_renamed');

-- SET LOCAL and SET in a savepoint
begin;
set local work_mem = '5MB';
savepoint a;
set local work_mem = '6MB';
set datestyle = 'German';
show work_mem;
rollback to a;
show work_mem;
show datestyle;
savepoint b;
set local work_mem = '7MB';
release b;
show work_mem;
commit;
show work_mem;

-- temp tables and ON COMMIT in a rolled-back savepoint
begin;
savepoint a;
create temp table sp_tmp (a int) on commit drop;
insert into sp_tmp values (1);
rollback to a;
create temp table sp_tmp2 (a int) on commit delete rows;
insert into sp_tmp2 values (1);
savepoint b;
create temp table sp_tmp3 (a int) on commit drop;
release b;
commit;
select * from sp_tmp2;
select count(*) from pg_class where relname like 'sp_tmp%';

-- errors and notices
begin;
savepoint a;
release a;
release a;
rollback;
begin;
savepoint a;
savepoint a;
release a;
rollback to a;
release a;
rollback to a;
commit;

-- xmin of rows from subtransactions
create table sp_x (a int);
begin;
insert into sp_x values (1);
savepoint a;
insert into sp_x values (2);
release a;
savepoint b;
insert into sp_x values (3);
rollback to b;
insert into sp_x values (4);
commit;
select a from sp_x order by a;
select a.xmin = b.xmin from sp_x a, sp_x b where a.a = 1 and b.a = 4;
select a.xmin::text::int + 1 = b.xmin::text::int from sp_x a, sp_x b where a.a = 1 and b.a = 2;

-- exception blocks that write, many of them (more subxids than the proc
-- array caches), nested, with DDL
create table sp_loop (i int);
do $$
begin
  for i in 1..150 loop
    begin
      insert into sp_loop values (i);
      if i % 3 = 0 then
        raise exception 'skip %', i;
      end if;
    exception when others then
      null;
    end;
  end loop;
end $$;
select count(*), sum(i) from sp_loop;
do $$
begin
  begin
    create table sp_ddl (a int);
    insert into sp_ddl values (1);
    begin
      drop table sp_loop;
      perform 1 / 0;
    exception when division_by_zero then
      raise notice 'inner caught';
    end;
    insert into sp_ddl select count(*) from sp_loop;
    perform 1 / 0;
  exception when division_by_zero then
    raise notice 'outer caught, sp_ddl exists: %', exists (select 1 from pg_class where relname = 'sp_ddl');
  end;
end $$;
select count(*) from sp_loop;
select * from sp_ddl;
create function sp_set() returns text language plpgsql as $$
begin
  begin
    perform set_config('work_mem', '9MB', true);
    raise exception 'x';
  exception when others then
    null;
  end;
  return current_setting('work_mem');
end $$;
select sp_set();
begin;
insert into sp_x values (10);
savepoint a;
insert into sp_x values (11);
select count(*) from sp_loop;
do $$ begin insert into sp_x values (12); perform 1/0; exception when others then insert into sp_x values (13); end $$;
rollback to a;
do $$ begin insert into sp_x values (14); perform 1/0; exception when others then insert into sp_x values (15); end $$;
commit;
select a from sp_x where a >= 10 order by a;
drop function sp_set();
drop table sp_keep, sp_new, sp_tmp2, sp_x, sp_loop, sp_ddl;
-- P2-7b: cursors, transaction_read_only and SET TRANSACTION checks across savepoints
BEGIN;
DECLARE c1 CURSOR FOR SELECT 10 / (3 - g) FROM generate_series(1, 5) g;
DECLARE c2 CURSOR FOR SELECT g FROM generate_series(1, 5) g;
FETCH 1 FROM c2;
SAVEPOINT a;
DECLARE c3 CURSOR FOR SELECT g FROM generate_series(1, 5) g;
FETCH 1 FROM c2;
FETCH 5 FROM c1;
ROLLBACK TO a;
SELECT name FROM pg_cursors ORDER BY 1;
FETCH 1 FROM c1;
FETCH 1 FROM c2;
FETCH 1 FROM c3;
ROLLBACK TO a;
SAVEPOINT b;
DECLARE c4 CURSOR FOR SELECT g FROM generate_series(1, 5) g;
RELEASE b;
SELECT name FROM pg_cursors ORDER BY 1;
ROLLBACK TO a;
SELECT name FROM pg_cursors ORDER BY 1;
CLOSE c1;
COMMIT;
-- read only
BEGIN READ ONLY;
SAVEPOINT x;
SET transaction_read_only = on;
SHOW transaction_read_only;
ROLLBACK TO x;
SHOW transaction_read_only;
COMMIT;
BEGIN;
SAVEPOINT x;
SET TRANSACTION READ ONLY;
SHOW transaction_read_only;
RELEASE x;
SHOW transaction_read_only;
CREATE TEMP TABLE zz(a int);
COMMIT;
BEGIN;
SAVEPOINT x;
SET TRANSACTION READ ONLY;
SAVEPOINT y;
SHOW transaction_read_only;
ROLLBACK TO x;
SHOW transaction_read_only;
COMMIT;
-- plpgsql
DO $$
DECLARE c refcursor := 'pc'; d refcursor := 'pd'; r int;
BEGIN
  OPEN d FOR SELECT 1;
  BEGIN
    OPEN c FOR SELECT g FROM generate_series(1,3) g;
    FETCH c INTO r;
    RAISE NOTICE 'r=%', r;
    FETCH d INTO r;
    PERFORM 1/0;
  EXCEPTION WHEN division_by_zero THEN
    RAISE NOTICE 'caught';
  END;
  BEGIN
    FETCH c INTO r;
    RAISE NOTICE 'r2=%', r;
  EXCEPTION WHEN others THEN RAISE NOTICE 'err: %', SQLERRM;
  END;
  FETCH d INTO r;
  RAISE NOTICE 'd=%', r;
  BEGIN
    OPEN c FOR SELECT 1;
    RAISE NOTICE 'reopened';
  EXCEPTION WHEN others THEN RAISE NOTICE 'err2: %', SQLERRM;
  END;
END $$;
DO $$
DECLARE c refcursor := 'pc'; r int;
BEGIN
  OPEN c FOR SELECT 10/(3-g) FROM generate_series(1,5) g;
  BEGIN
    LOOP FETCH c INTO r; EXIT WHEN NOT FOUND; RAISE NOTICE '%', r; END LOOP;
  EXCEPTION WHEN division_by_zero THEN RAISE NOTICE 'caught';
  END;
  FETCH c INTO r;
  RAISE NOTICE 'after %', r;
END $$;
CREATE FUNCTION f_open() RETURNS refcursor LANGUAGE plpgsql AS $$
DECLARE c refcursor := 'fc';
BEGIN
  BEGIN
    OPEN c FOR SELECT 1;
    RAISE EXCEPTION 'boom';
  EXCEPTION WHEN others THEN NULL;
  END;
  RETURN c;
END $$;
BEGIN;
SELECT f_open();
SELECT name FROM pg_cursors;
FETCH ALL FROM fc;
ROLLBACK;
DROP FUNCTION f_open();
BEGIN;
DO $$ BEGIN
  BEGIN
    PERFORM set_config('transaction_read_only','on',true);
    RAISE NOTICE 'in %', current_setting('transaction_read_only');
  EXCEPTION WHEN others THEN NULL;
  END;
  RAISE NOTICE 'out %', current_setting('transaction_read_only');
END $$;
SHOW transaction_read_only;
CREATE TEMP TABLE t1(a int);
ROLLBACK;
BEGIN;
DO $$ BEGIN
  BEGIN
    PERFORM set_config('transaction_read_only','on',true);
    RAISE EXCEPTION 'x';
  EXCEPTION WHEN others THEN NULL;
  END;
  RAISE NOTICE 'out %', current_setting('transaction_read_only');
END $$;
CREATE TEMP TABLE t1(a int);
ROLLBACK;
BEGIN;
SELECT 1;
DO $$ BEGIN
  PERFORM set_config('transaction_read_only','off',true);
END $$;
SET TRANSACTION READ ONLY;
DO $$ BEGIN
  BEGIN
    PERFORM set_config('transaction_read_only','off',true);
  EXCEPTION WHEN others THEN RAISE NOTICE '%', SQLERRM;
  END;
  PERFORM set_config('transaction_read_only','off',true);
END $$;
ROLLBACK;
BEGIN;
SAVEPOINT s;
SELECT set_config('transaction_isolation','serializable',true);
ROLLBACK;
BEGIN;
SELECT set_config('transaction_isolation','serializable',true);
ROLLBACK;
BEGIN;
SELECT set_config('transaction_deferrable','on',true);
SAVEPOINT s;
SELECT set_config('transaction_deferrable','on',true);
ROLLBACK;
