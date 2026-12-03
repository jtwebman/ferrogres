-- P1-126: statements that panicked ("index out of bounds") or failed with
-- "variable not found in subplan target list". Compared with stock
-- statement by statement.

-- composite results of FROM functions (rangefuncs, rowtypes, join) and
-- window function defaults / named arguments (window)
create table i8t (q1 int8, q2 int8); insert into i8t values (1,2);
create function mki8(bigint, bigint) returns i8t as
$$select row($1,$2)::i8t$$ language sql;
select * from mki8(1,2);
create table i4t (f1 int);
create function mki4(int) returns i4t as
$$select row($1)::i4t$$ language sql;
select * from mki4(42);
select mki4(42), mki8(3, 4);
create type rngfunc_type as (f1 numeric(35,6), f2 numeric(35,2));
create function testrngfunc() returns rngfunc_type as $$
  select 7.136178319899999964, 7.136178319899999964;
$$ language sql immutable;
select * from testrngfunc();
create or replace function testrngfunc() returns rngfunc_type as $$
  select 7.136178319899999964, 7.136178319899999964;
$$ language sql volatile;
select * from testrngfunc();
create or replace function rngfuncbar(out integer, out numeric) as
$$ select (1, 2.1) $$ language sql;
select * from rngfuncbar();
create or replace function rngfuncbar(out integer, out numeric) as
$$ select (1, 2) $$ language sql;
select * from rngfuncbar();  -- fail
create or replace function rngfuncbar(out integer, out numeric) as
$$ select (1, 2.1, 3) $$ language sql;
select * from rngfuncbar();  -- fail
with a(b) as (values (row(1,2,3)))
select * from a, coalesce(b) as c(d int, e int);  -- fail
with a(b) as (values (row(1,2,3)))
select * from a, coalesce(b) as c(d int, e int, f int, g int);  -- fail
with a(b) as (values (row(1,2,3)))
select * from a, coalesce(b) as c(d int, e int, f float);  -- fail
select * from i8t, coalesce(row(1)) as (a int, b int);  -- fail
with a(b) as (values (row(1,2,3)))
select * from a, coalesce(b) as c(d int, e int, f int);
select * from coalesce(row(1,2)::i8t);
select * from coalesce(null::i8t);
select *
  from unnest(array[row(1, row(2), array[row(3)], row(row(4))),
                    row(2, row(3), array[row(4)], row(row(5)))])
    as q(a int, b record, c record[], d record);
create table ten (ten int, four int);
insert into ten select g % 10, g % 4 from generate_series(1,10) g;
CREATE FUNCTION nth_value_def(val anyelement, n integer = 1) RETURNS anyelement
  LANGUAGE internal WINDOW IMMUTABLE STRICT AS 'window_nth_value';
SELECT nth_value_def(n := 2, val := ten) OVER (PARTITION BY four), ten, four
  FROM (SELECT * FROM ten ORDER BY four, ten) s;
SELECT nth_value_def(ten) OVER (PARTITION BY four), ten, four
  FROM (SELECT * FROM ten ORDER BY four, ten) s;
drop table ten;
drop function nth_value_def(anyelement, integer);

-- ON CONFLICT on partitions with other column orders (insert_conflict)


-- check ON CONFLICT handling with partitioned tables
create table parted_conflict_test (a int unique, b char) partition by list (a);
create table parted_conflict_test_1 partition of parted_conflict_test (b unique) for values in (1, 2);

-- no indexes required here
insert into parted_conflict_test values (1, 'a') on conflict do nothing;

-- index on a required, which does exist in parent
insert into parted_conflict_test values (1, 'a') on conflict (a) do nothing;
insert into parted_conflict_test values (1, 'a') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test values (1, 'a') on conflict (a) do select returning *;
insert into parted_conflict_test values (1, 'a') on conflict (a) do select for update returning *;

-- targeting partition directly will work
insert into parted_conflict_test_1 values (1, 'a') on conflict (a) do nothing;
insert into parted_conflict_test_1 values (1, 'b') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test_1 values (1, 'b') on conflict (a) do select returning b;

-- index on b required, which doesn't exist in parent
insert into parted_conflict_test values (2, 'b') on conflict (b) do update set a = excluded.a; -- fail
insert into parted_conflict_test values (2, 'b') on conflict (b) do select returning b; -- fail

-- targeting partition directly will work
insert into parted_conflict_test_1 values (2, 'b') on conflict (b) do update set a = excluded.a;

-- should see (2, 'b')
select * from parted_conflict_test order by a;

-- now check that DO UPDATE and DO SELECT work correctly for target partition
-- with different attribute numbers
create table parted_conflict_test_2 (b char, a int unique);
alter table parted_conflict_test attach partition parted_conflict_test_2 for values in (3);
truncate parted_conflict_test;
insert into parted_conflict_test values (3, 'a') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test values (3, 'b') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test values (3, 'a') on conflict (a) do select returning b;
insert into parted_conflict_test values (3, 'a') on conflict (a) do select where excluded.b = 'a' returning parted_conflict_test;
insert into parted_conflict_test values (3, 'a') on conflict (a) do select where parted_conflict_test.b = 'b' returning b;

-- should see (3, 'b')
select * from parted_conflict_test order by a;

-- case where parent will have a dropped column, but the partition won't
alter table parted_conflict_test drop b, add b char;
create table parted_conflict_test_3 partition of parted_conflict_test for values in (4);
truncate parted_conflict_test;
insert into parted_conflict_test (a, b) values (4, 'a') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test (a, b) values (4, 'b') on conflict (a) do update set b = excluded.b where parted_conflict_test.b = 'a';
insert into parted_conflict_test (a, b) values (4, 'b') on conflict (a) do select returning b;

-- should see (4, 'b')
select * from parted_conflict_test order by a;

-- case with multi-level partitioning
create table parted_conflict_test_4 partition of parted_conflict_test for values in (5) partition by list (a);
create table parted_conflict_test_4_1 partition of parted_conflict_test_4 for values in (5);
truncate parted_conflict_test;
insert into parted_conflict_test (a, b) values (5, 'a') on conflict (a) do update set b = excluded.b;
insert into parted_conflict_test (a, b) values (5, 'b') on conflict (a) do update set b = excluded.b where parted_conflict_test.b = 'a';
insert into parted_conflict_test (a, b) values (5, 'b') on conflict (a) do select where parted_conflict_test.b = 'a' returning b;

-- should see (5, 'b')
select * from parted_conflict_test order by a;

-- test with multiple rows
truncate parted_conflict_test;
insert into parted_conflict_test (a, b) values (1, 'a'), (2, 'a'), (4, 'a') on conflict (a) do update set b = excluded.b where excluded.b = 'b';
insert into parted_conflict_test (a, b) values (1, 'b'), (2, 'c'), (4, 'b') on conflict (a) do update set b = excluded.b where excluded.b = 'b';

-- should see (1, 'b'), (2, 'a'), (4, 'b')
select * from parted_conflict_test order by a;

-- test DO SELECT with multiple rows hitting different partitions
truncate parted_conflict_test;
insert into parted_conflict_test (a, b) values (1, 'a'), (2, 'b'), (4, 'c');
insert into parted_conflict_test (a, b) values (1, 'x'), (2, 'y'), (4, 'z')
  on conflict (a) do select returning *, tableoid::regclass;

-- should see original values (1, 'a'), (2, 'b'), (4, 'c')
select * from parted_conflict_test order by a;

-- test DO SELECT with WHERE filtering across partitions
insert into parted_conflict_test (a, b) values (1, 'n') on conflict (a) do select where parted_conflict_test.b = 'a' returning *;
insert into parted_conflict_test (a, b) values (2, 'n') on conflict (a) do select where parted_conflict_test.b = 'x' returning *;

-- test DO SELECT with EXCLUDED in WHERE across partitions with different layouts
insert into parted_conflict_test (a, b) values (3, 't') on conflict (a) do select where excluded.b = 't' returning *;

-- test DO SELECT FOR UPDATE across different partition layouts
insert into parted_conflict_test (a, b) values (1, 'l') on conflict (a) do select for update returning *;
insert into parted_conflict_test (a, b) values (3, 'l') on conflict (a) do select for update returning *;

drop table parted_conflict_test;

-- test behavior of inserting a conflicting tuple into an intermediate

-- hash clauses over subplans (join_hash), FULL JOIN USING (join), RLS on
-- ctid (rowsecurity), tableoid in CHECK (constraints), system columns in
-- index expressions (create_index)
BEGIN;
SET LOCAL enable_sort = OFF;
SET LOCAL from_collapse_limit = 1;
CREATE TABLE hjtest_1 (a text, b int, id int, c bool);
CREATE TABLE hjtest_2 (a bool, id int, b text, c int);
INSERT INTO hjtest_1(a, b, id, c) VALUES ('text', 2, 1, false);
INSERT INTO hjtest_1(a, b, id, c) VALUES ('text', 1, 2, false);
INSERT INTO hjtest_1(a, b, id, c) VALUES ('text', 20, 1, false);
INSERT INTO hjtest_1(a, b, id, c) VALUES ('text', 1, 1, false);
INSERT INTO hjtest_2(a, id, b, c) VALUES (true, 1, 'another', 2);
INSERT INTO hjtest_2(a, id, b, c) VALUES (true, 3, 'another', 7);
INSERT INTO hjtest_2(a, id, b, c) VALUES (true, 1, 'another', 90);
INSERT INTO hjtest_2(a, id, b, c) VALUES (true, 1, 'another', 3);
INSERT INTO hjtest_2(a, id, b, c) VALUES (true, 1, 'text', 1);
SELECT hjtest_1.a a1, hjtest_2.a a2,hjtest_1.tableoid::regclass t1, hjtest_2.tableoid::regclass t2
FROM hjtest_1, hjtest_2
WHERE
    hjtest_1.id = (SELECT 1 WHERE hjtest_2.id = 1)
    AND (SELECT hjtest_1.b * 5) = (SELECT hjtest_2.c*5)
    AND (SELECT hjtest_1.b * 5) < 50
    AND (SELECT hjtest_2.c * 5) < 55
    AND hjtest_1.a <> hjtest_2.b;
SELECT hjtest_1.a a1, hjtest_2.a a2,hjtest_1.tableoid::regclass t1, hjtest_2.tableoid::regclass t2
FROM hjtest_2, hjtest_1
WHERE
    hjtest_1.id = (SELECT 1 WHERE hjtest_2.id = 1)
    AND (SELECT hjtest_1.b * 5) = (SELECT hjtest_2.c*5)
    AND (SELECT hjtest_1.b * 5) < 50
    AND (SELECT hjtest_2.c * 5) < 55
    AND hjtest_1.a <> hjtest_2.b;
ROLLBACK;
create table i8 (q1 int8, q2 int8);
insert into i8 values (123, 456), (123, 4567890123456789), (4567890123456789, 123), (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
create table tk (unique1 int, unique2 int);
insert into tk select g, g from generate_series(0, 999) g;
SELECT qq, unique1
  FROM
  ( SELECT COALESCE(q1, 0) AS qq FROM i8 a ) AS ss1
  FULL OUTER JOIN
  ( SELECT COALESCE(q2, -1) AS qq FROM i8 b ) AS ss2
  USING (qq)
  INNER JOIN tk c ON qq = unique2;
BEGIN;
CREATE TABLE current_check_2 (a int, b text);
INSERT INTO current_check_2 VALUES (1, 'Apple');
ALTER TABLE current_check_2 ENABLE ROW LEVEL SECURITY;
ALTER TABLE current_check_2 FORCE ROW LEVEL SECURITY;
CREATE POLICY p1 ON current_check_2 AS PERMISSIVE
  USING (ctid IN ('(0,1)', '(0,2)', '(4294967295,0)'));
SELECT ctid, * FROM current_check_2;
DECLARE current_check_cursor CURSOR FOR SELECT * FROM current_check_2;
FETCH FROM current_check_cursor;
UPDATE current_check_2 SET b = 'Manzana' WHERE CURRENT OF current_check_cursor;
SELECT ctid, * FROM current_check_2;
ROLLBACK;
CREATE TABLE SYS_COL_CHECK_TBL (city text, state text, is_capital bool,
                  altitude int,
                  CHECK (NOT (is_capital AND tableoid::regclass::text = 'sys_col_check_tbl')));
INSERT INTO SYS_COL_CHECK_TBL VALUES ('Seattle', 'Washington', false, 100);
INSERT INTO SYS_COL_CHECK_TBL VALUES ('Olympia', 'Washington', true, 100);
SELECT *, tableoid::regclass::text FROM SYS_COL_CHECK_TBL;
DROP TABLE SYS_COL_CHECK_TBL;
CREATE TABLE syscol_table (a INT);
CREATE INDEX ON syscol_table (ctid);
CREATE INDEX ON syscol_table ((ctid >= '(1000,0)'));
CREATE INDEX ON syscol_table (a) WHERE ctid >= '(1000,0)';
DROP TABLE syscol_table;

CREATE ROLE regress_p126_user;
GRANT CREATE ON SCHEMA public TO regress_p126_user;
SET SESSION AUTHORIZATION regress_p126_user;
BEGIN;
CREATE TABLE current_check_2 (a int, b text);
INSERT INTO current_check_2 VALUES (1, 'Apple');
ALTER TABLE current_check_2 ENABLE ROW LEVEL SECURITY;
ALTER TABLE current_check_2 FORCE ROW LEVEL SECURITY;
CREATE POLICY p1 ON current_check_2 AS PERMISSIVE
  USING (ctid IN ('(0,1)', '(0,2)', '(4294967295,0)'));
SELECT ctid, * FROM current_check_2;
DECLARE current_check_cursor CURSOR FOR SELECT * FROM current_check_2;
FETCH FROM current_check_cursor;
UPDATE current_check_2 SET b = 'Manzana' WHERE CURRENT OF current_check_cursor;
SELECT ctid, * FROM current_check_2;
ROLLBACK;
RESET SESSION AUTHORIZATION;
REVOKE CREATE ON SCHEMA public FROM regress_p126_user;
DROP ROLE regress_p126_user;

-- RETURNING of other tables through a view's INSTEAD OF trigger (triggers)
create table t1 (id int, x int);
create table t2 (id int, y text);
insert into t1 values (1, 10), (2, 20);
insert into t2 values (1, 'a'), (2, 'b');
create view v as select t1.id, x, y from t1 left join t2 on t1.id = t2.id;
create function v_upd() returns trigger language plpgsql as $$
begin
  update t1 set x = new.x where id = old.id;
  return new;
end $$;
create trigger v_upd instead of update on v for each row execute procedure v_upd();
create function v_del() returns trigger language plpgsql as $$
begin
  delete from t1 where id = old.id;
  return old;
end $$;
create trigger v_del instead of delete on v for each row execute procedure v_del();
update v v1 set x = v2.x from v v2 where v2.id = 2 and v1.id = 1 returning *;
update v v1 set x = t2.id + 100 from t2 where t2.id = 2 and v1.id = 1 returning old.*, new.*, t2.*, v1.*;
delete from v v1 using t2 where t2.id = v1.id and t2.y = 'b' returning t2.y, v1.*, old.x;


-- polymorphic OUT parameters outside FROM, a record function's column
-- definition list coercing the result (rangefuncs)
CREATE FUNCTION dup (f1 anyelement, f2 out anyelement, f3 out anyarray)
AS 'select $1, array[$1,$1]' LANGUAGE sql;
SELECT dup(22);
SELECT dup('xyz'::text);
SELECT * FROM dup('xyz'::text);
DROP FUNCTION dup(anyelement);
CREATE FUNCTION dup (f1 anycompatible, f2 anycompatiblearray, f3 out anycompatible, f4 out anycompatiblearray)
AS 'select $1, $2' LANGUAGE sql;
SELECT dup(4.5, array[44]);
SELECT dup(22, array[44::bigint]);
DROP FUNCTION dup(anycompatible, anycompatiblearray);
create function array_to_set(anyarray) returns setof record as $$
  select i AS "index", $1[i] AS "value" from generate_subscripts($1, 1) i
$$ language sql strict immutable;
select * from array_to_set(array['one', 'two']) as t(f1 int,f2 text);
select * from array_to_set(array['one', 'two']) as t(f1 numeric(4,2),f2 text);
select * from array_to_set(array['one', 'two']) as t(f1 point,f2 text);
create function rec_row() returns setof record as $$ select row(1, 'a'::text) $$ language sql;
select * from rec_row() as t(a int, b text);
select * from rec_row() as t(a int, b int);

-- P1-131: INSERT through a view over a partitioned or inheritance parent
-- (updatable_views: INSERTs never inherit, rewriteTargetView)
create table uv_pt (a int, b int) partition by range (a);
create table uv_pt1 partition of uv_pt for values from (0) to (10);
create view uv_ptv as select * from uv_pt;
insert into uv_ptv values (1, 2);
insert into uv_ptv values (1, 3) returning *;
select tableoid::regclass, * from uv_pt order by b;
create view uv_ptv_wco as select * from uv_pt where a = 0 with check option;
insert into uv_ptv_wco values (1, 2);
create table uv_inh (a int);
create table uv_inh1 () inherits (uv_inh);
create view uv_inhv as select * from uv_inh where a < 10 with check option;
insert into uv_inhv values (1);
insert into uv_inhv values (11);
select tableoid::regclass, * from uv_inh;
-- polymorphic OUT parameters coerced to the resolved type (create_procedure)
CREATE PROCEDURE ptest6c(inout a anyelement, inout b anyelement)
LANGUAGE SQL
AS $$
SELECT $1, 1;
$$;
CALL ptest6c(1, null);
CALL ptest6c(1.1, null);
-- DISTINCT on aclitem, a type with only a hash opclass (hash_func)
SELECT count(*) FROM (SELECT DISTINCT(relacl[1]) FROM pg_class WHERE relname LIKE 'pg_%') x;
SELECT hash_aclitem(relacl[1]), hash_aclitem_extended(relacl[1], 0),
       hash_aclitem_extended(relacl[1], 1), relacl[1] = relacl[1]
FROM pg_class WHERE relname = 'pg_class';
-- a stored ROW() of a view whose row type has gained a column since
-- (alter_table): the new column reads as NULL in the row, not a panic
create table at_base_table(id int, stuff text);
insert into at_base_table values (23, 'skidoo');
create view at_view_1 as select * from at_base_table bt;
create view at_view_2 as select *, to_json(v1) as j from at_view_1 v1;
select * from at_view_2;
create or replace view at_view_1 as select *, 2+2 as more from at_base_table bt;
select id, stuff, j->>'id' from at_view_2;
