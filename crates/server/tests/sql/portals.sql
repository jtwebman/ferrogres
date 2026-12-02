-- P1-88: SQL cursors (portals.sql and transactions.sql's cursor cases,
-- over small tables of our own instead of tenk1/tenk2).
CREATE TABLE ptk (unique1 int, unique2 int, stringu1 text);
INSERT INTO ptk SELECT i, (i * 7) % 50, 'str' || i FROM generate_series(1, 50) i;
CREATE TABLE ptk2 (a int, b text);
INSERT INTO ptk2 SELECT i, 'b' || i FROM generate_series(1, 30) i;

BEGIN;
DECLARE foo1 SCROLL CURSOR FOR SELECT * FROM ptk ORDER BY unique2;
DECLARE foo2 SCROLL CURSOR FOR SELECT * FROM ptk2;
DECLARE foo3 SCROLL CURSOR FOR SELECT * FROM ptk ORDER BY unique2;
DECLARE foo4 CURSOR FOR SELECT * FROM ptk2;
FETCH 1 in foo1;
FETCH 2 in foo2;
FETCH 3 in foo3;
FETCH 4 in foo4;
FETCH backward 1 in foo4;
FETCH backward 2 in foo3;
FETCH backward 3 in foo2;
FETCH backward 4 in foo1;
FETCH 5 FROM foo2;
FETCH ABSOLUTE 3 FROM foo2;
FETCH ABSOLUTE -2 FROM foo2;
FETCH RELATIVE -3 FROM foo2;
FETCH RELATIVE 0 FROM foo2;
FETCH PRIOR FROM foo2;
FETCH NEXT FROM foo2;
FETCH FIRST FROM foo2;
FETCH LAST FROM foo2;
FETCH FORWARD 2 FROM foo2;
FETCH BACKWARD 2 FROM foo2;
FETCH FORWARD -1 FROM foo2;
FETCH BACKWARD -1 FROM foo2;
FETCH ABSOLUTE 0 FROM foo2;
FETCH 0 FROM foo2;
MOVE FORWARD ALL IN foo2;
FETCH 1 FROM foo2;
FETCH BACKWARD 1 FROM foo2;
MOVE BACKWARD ALL IN foo2;
FETCH 2 FROM foo2;
MOVE 0 IN foo2;
MOVE ABSOLUTE 10 IN foo2;
MOVE RELATIVE -2 IN foo2;
MOVE FORWARD 100 IN foo2;
MOVE BACKWARD 100 IN foo2;
FETCH ALL FROM foo3;
FETCH BACKWARD ALL FROM foo3;
CLOSE foo1;
CLOSE foo2;
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors ORDER BY 1;
END;
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
FETCH 1 FROM foo3;
CLOSE foo3;

-- NO SCROLL disallows backward fetching
BEGIN;
DECLARE foo24 NO SCROLL CURSOR FOR SELECT * FROM ptk ORDER BY unique2;
FETCH 1 FROM foo24;
FETCH BACKWARD 1 FROM foo24; -- should fail
END;
BEGIN;
DECLARE foo24 NO SCROLL CURSOR FOR SELECT * FROM ptk ORDER BY unique2;
FETCH 1 FROM foo24;
FETCH ABSOLUTE 2 FROM foo24; -- allowed
FETCH ABSOLUTE 1 FROM foo24; -- should fail
END;
BEGIN;
-- an aggregate can't scan backward: NO SCROLL by default
DECLARE foo27 CURSOR FOR SELECT count(*) FROM ptk;
SELECT name, is_scrollable FROM pg_cursors;
FETCH 1 FROM foo27;
FETCH RELATIVE 0 FROM foo27;
END;

-- Cursors outside transaction blocks
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
DECLARE nohold CURSOR FOR SELECT 1;
BEGIN;
DECLARE foo25 SCROLL CURSOR WITH HOLD FOR SELECT * FROM ptk2;
FETCH FROM foo25;
FETCH FROM foo25;
COMMIT;
FETCH FROM foo25;
FETCH BACKWARD FROM foo25;
FETCH ABSOLUTE -1 FROM foo25;
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
CLOSE foo25;
BEGIN;
DECLARE foo25ns NO SCROLL CURSOR WITH HOLD FOR SELECT * FROM ptk2;
FETCH FROM foo25ns;
FETCH FROM foo25ns;
COMMIT;
FETCH FROM foo25ns;
FETCH ABSOLUTE 4 FROM foo25ns;
FETCH ABSOLUTE 4 FROM foo25ns; -- fail
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
FETCH FROM foo25ns; -- failed
CLOSE foo25ns;
DECLARE implicit_hold CURSOR WITH HOLD FOR SELECT a FROM ptk2 WHERE a < 4;
FETCH ALL FROM implicit_hold;
FETCH ALL FROM implicit_hold;
CLOSE implicit_hold;

-- ROLLBACK should close holdable cursors
BEGIN;
DECLARE foo26 CURSOR WITH HOLD FOR SELECT * FROM ptk ORDER BY unique2;
ROLLBACK;
-- should fail
FETCH FROM foo26;

-- volatile and stable functions inside a cursor, and at commit of a
-- holdable cursor
create temp table tt1(f1 int);
create function count_tt1_v() returns int8 as
'select count(*) from tt1' language sql volatile;
create function count_tt1_s() returns int8 as
'select count(*) from tt1' language sql stable;
begin;
insert into tt1 values(1);
declare c1 cursor for select count_tt1_v(), count_tt1_s();
insert into tt1 values(2);
fetch all from c1;
rollback;
begin;
insert into tt1 values(1);
declare c2 cursor with hold for select count_tt1_v(), count_tt1_s();
insert into tt1 values(2);
commit;
delete from tt1;
fetch all from c2;
drop function count_tt1_v();
drop function count_tt1_s();

-- the cursor's snapshot is the DECLARE's
BEGIN;
DECLARE snap CURSOR FOR SELECT a FROM ptk2 WHERE a > 27;
INSERT INTO ptk2 VALUES (100, 'new');
DELETE FROM ptk2 WHERE a = 29;
FETCH ALL FROM snap;
ROLLBACK;

-- BINARY cursors and pg_cursors
BEGIN;
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
DECLARE bc BINARY CURSOR FOR SELECT a, b FROM ptk2 WHERE a < 3;
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors ORDER BY 1;
FETCH ALL FROM bc;
ROLLBACK;

-- the portal behind EXECUTE is not in pg_cursors
PREPARE cprep AS
  SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors;
EXECUTE cprep;

-- CLOSE ALL
SELECT name FROM pg_cursors ORDER BY 1;
CLOSE ALL;
SELECT name FROM pg_cursors ORDER BY 1;
BEGIN;
DECLARE foo1 CURSOR WITH HOLD FOR SELECT 1;
DECLARE foo2 CURSOR WITHOUT HOLD FOR SELECT 1;
SELECT name FROM pg_cursors ORDER BY 1;
CLOSE ALL;
SELECT name FROM pg_cursors ORDER BY 1;
COMMIT;

-- errors
BEGIN;
DECLARE dup CURSOR FOR SELECT 1;
DECLARE dup CURSOR FOR SELECT 2;
ROLLBACK;
BEGIN;
DECLARE bad SCROLL NO SCROLL CURSOR FOR SELECT 1;
ROLLBACK;
BEGIN;
DECLARE bad ASENSITIVE INSENSITIVE CURSOR FOR SELECT 1;
ROLLBACK;
DECLARE bad CURSOR WITH HOLD FOR SELECT * FROM ptk2 FOR UPDATE;
BEGIN;
DECLARE bad SCROLL CURSOR FOR SELECT * FROM ptk2 FOR SHARE;
ROLLBACK;
BEGIN;
DECLARE bad INSENSITIVE CURSOR FOR SELECT * FROM ptk2 FOR NO KEY UPDATE;
ROLLBACK;
FETCH 1 FROM nosuch;
MOVE 1 IN nosuch;
CLOSE nosuch;
BEGIN;
DECLARE c CURSOR FOR SELECT nosuchcol FROM ptk2;
ROLLBACK;

-- check non-transactional behavior of cursors
BEGIN;
	DECLARE c CURSOR FOR SELECT unique2 FROM ptk ORDER BY unique2;
	SAVEPOINT one;
		FETCH 10 FROM c;
	ROLLBACK TO SAVEPOINT one;
		FETCH 10 FROM c;
	RELEASE SAVEPOINT one;
	FETCH 10 FROM c;
	CLOSE c;
	DECLARE c CURSOR FOR SELECT unique2/0 FROM ptk ORDER BY unique2;
	SAVEPOINT two;
		FETCH 10 FROM c;
	ROLLBACK TO SAVEPOINT two;
	-- c is now dead to the world ...
		FETCH 10 FROM c;
	ROLLBACK TO SAVEPOINT two;
	RELEASE SAVEPOINT two;
	FETCH 10 FROM c;
COMMIT;

-- cursors created during an aborted subtransaction are closed, but the
-- effect of FETCHes in one is not rolled back
begin;
savepoint x;
create table trans_abc (a int);
insert into trans_abc values (5);
insert into trans_abc values (10);
declare foo cursor for select * from trans_abc;
fetch from foo;
rollback to x;
-- should fail
fetch from foo;
commit;
begin;
create table trans_abc (a int);
insert into trans_abc values (5);
insert into trans_abc values (10);
insert into trans_abc values (15);
declare foo cursor for select * from trans_abc;
fetch from foo;
savepoint x;
fetch from foo;
rollback to x;
fetch from foo;
abort;

-- a failure in a cursor portal created in an outer subtransaction
CREATE FUNCTION invert(x float8) RETURNS float8 LANGUAGE plpgsql AS
$$ begin return 1/x; end $$;
BEGIN;
DECLARE ok CURSOR FOR SELECT * FROM ptk2 WHERE a < 5;
DECLARE ctt CURSOR FOR SELECT invert(0.0);
FETCH ok;
SAVEPOINT s1;
FETCH ok;  -- should work
FETCH ctt; -- error occurs here
ROLLBACK TO s1;
FETCH ok;  -- should work
FETCH ctt; -- must be rejected
COMMIT;
DROP FUNCTION invert(x float8);

-- rewinding a cursor containing a stable function in LIMIT
begin;
create function nochange(int) returns int
  as 'select $1 limit 1' language sql stable;
declare c cursor for select * from ptk2 limit nochange(3);
fetch all from c;
move backward all in c;
fetch all from c;
rollback;

-- non-backwards-scan-capable plans with scroll cursors
begin;
explain (costs off) declare c1 cursor for select (select 42) as x;
explain (costs off) declare c1 scroll cursor for select (select 42) as x;
declare c1 scroll cursor for select (select 42) as x;
fetch all in c1;
fetch backward all in c1;
rollback;
begin;
declare c2 scroll cursor for select generate_series(1,3) as g;
fetch all in c2;
fetch backward all in c2;
rollback;

-- toasted datums through a held cursor
set default_toast_compression = 'pglz';
create table toasted_data (f1 int[]);
insert into toasted_data
  select array_agg(i) from generate_series(12345678, 12345678 + 1000) i;
begin;
declare local_portal cursor for select length(f1::text) from toasted_data;
fetch all in local_portal;
declare held_portal cursor with hold for select length(f1::text), f1[1000] from toasted_data;
commit;
drop table toasted_data;
fetch all in held_portal;
reset default_toast_compression;

-- updatable cursors
CREATE TEMP TABLE uctest(f1 int, f2 text);
INSERT INTO uctest VALUES (1, 'one'), (2, 'two'), (3, 'three');
SELECT * FROM uctest;
-- DELETE WHERE CURRENT
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest;
FETCH 2 FROM c1;
DELETE FROM uctest WHERE CURRENT OF c1;
-- should show deletion
SELECT * FROM uctest;
-- cursor did not move
FETCH ALL FROM c1;
-- cursor is insensitive
MOVE BACKWARD ALL IN c1;
FETCH ALL FROM c1;
COMMIT;
-- should still see deletion
SELECT * FROM uctest;
-- UPDATE WHERE CURRENT; this time use FOR UPDATE
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest FOR UPDATE;
FETCH c1;
UPDATE uctest SET f1 = 8 WHERE CURRENT OF c1;
SELECT * FROM uctest;
COMMIT;
SELECT * FROM uctest;
-- repeated-update and update-then-delete cases
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest;
FETCH c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
SELECT * FROM uctest;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
SELECT * FROM uctest;
-- insensitive cursor should not show effects of updates or deletes
FETCH RELATIVE 0 FROM c1;
DELETE FROM uctest WHERE CURRENT OF c1;
SELECT * FROM uctest;
DELETE FROM uctest WHERE CURRENT OF c1; -- no-op
SELECT * FROM uctest;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1; -- no-op
SELECT * FROM uctest;
FETCH RELATIVE 0 FROM c1;
ROLLBACK;
SELECT * FROM uctest;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest FOR UPDATE;
FETCH c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
SELECT * FROM uctest;
DELETE FROM uctest WHERE CURRENT OF c1;
SELECT * FROM uctest;
-- FOR UPDATE cursors can't currently scroll back, so this is an error:
FETCH RELATIVE 0 FROM c1;
ROLLBACK;
-- insensitive cursor with INSERT
BEGIN;
DECLARE c1 INSENSITIVE CURSOR FOR SELECT * FROM uctest;
INSERT INTO uctest VALUES (10, 'ten');
FETCH NEXT FROM c1;
FETCH NEXT FROM c1;
FETCH NEXT FROM c1;  -- insert not visible
COMMIT;
SELECT * FROM uctest;
DELETE FROM uctest WHERE f1 = 10;
-- inheritance
CREATE TEMP TABLE ucchild () inherits (uctest);
INSERT INTO ucchild values(100, 'hundred');
SELECT * FROM uctest;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest FOR UPDATE;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
FETCH 1 FROM c1;
COMMIT;
SELECT * FROM uctest;
-- self-joins
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest a, uctest b WHERE a.f1 = b.f1 + 5;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;  -- fail
ROLLBACK;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest a, uctest b WHERE a.f1 = b.f1 + 5 FOR UPDATE;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;  -- fail
ROLLBACK;
-- error cases
DELETE FROM uctest WHERE CURRENT OF c1;  -- fail, no such cursor
DECLARE cx CURSOR WITH HOLD FOR SELECT * FROM uctest;
DELETE FROM uctest WHERE CURRENT OF cx;  -- fail, can't use held cursor
CLOSE cx;
BEGIN;
DECLARE c CURSOR FOR SELECT * FROM ptk2;
DELETE FROM uctest WHERE CURRENT OF c;  -- fail, cursor on wrong table
ROLLBACK;
BEGIN;
DECLARE c CURSOR FOR SELECT * FROM ptk2 FOR SHARE;
DELETE FROM uctest WHERE CURRENT OF c;  -- fail, cursor on wrong table
ROLLBACK;
BEGIN;
DECLARE c CURSOR FOR SELECT * FROM ptk JOIN ptk2 ON unique1 = a;
DELETE FROM ptk WHERE CURRENT OF c;  -- fail, cursor is on a join
ROLLBACK;
BEGIN;
DECLARE c CURSOR FOR SELECT f1,count(*) FROM uctest GROUP BY f1;
DELETE FROM uctest WHERE CURRENT OF c;  -- fail, cursor is on aggregation
ROLLBACK;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest;
DELETE FROM uctest WHERE CURRENT OF c1; -- fail, no current row
ROLLBACK;
BEGIN;
EXPLAIN (costs off) DECLARE c1 SCROLL CURSOR FOR SELECT * FROM uctest ORDER BY f1;
EXPLAIN (costs off) DECLARE c1 SCROLL CURSOR FOR SELECT f1, count(*) FROM uctest GROUP BY f1;
ROLLBACK;
-- views
CREATE TEMP VIEW ucview AS SELECT * FROM uctest;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM ucview;
FETCH FROM c1;
DELETE FROM ucview WHERE CURRENT OF c1; -- fail, views not supported
ROLLBACK;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM ucview;
FETCH FROM c1;
UPDATE ucview SET f1 = f1 + 10 WHERE CURRENT OF c1; -- fail, views not supported
ROLLBACK;
-- rewinding to a previous child scan node (bug #15395)
BEGIN;
CREATE TABLE current_check (currentid int, payload text);
CREATE TABLE current_check_1 () INHERITS (current_check);
CREATE TABLE current_check_2 () INHERITS (current_check);
INSERT INTO current_check_1 SELECT i, 'p' || i FROM generate_series(1,9) i;
INSERT INTO current_check_2 SELECT i, 'P' || i FROM generate_series(10,19) i;
DECLARE c1 SCROLL CURSOR FOR SELECT * FROM current_check;
FETCH ABSOLUTE 12 FROM c1;
FETCH ABSOLUTE 8 FROM c1;
DELETE FROM current_check WHERE CURRENT OF c1 RETURNING *;
FETCH ABSOLUTE 13 FROM c1;
FETCH ABSOLUTE 1 FROM c1;
DELETE FROM current_check WHERE CURRENT OF c1 RETURNING *;
SELECT * FROM current_check;
ROLLBACK;
