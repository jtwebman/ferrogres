-- P1-340i: postgres_fdw: row marks and UPDATE/DELETE through inheritance parents with foreign children (postgres_fdw.sql's inheritance section), over a loopback server.
create extension postgres_fdw;
do $d$ begin
  execute $$create server loopback foreign data wrapper postgres_fdw options (dbname '$$ || current_database()
    || $$', port '$$ || current_setting('port') || $$', host '$$ || current_setting('unix_socket_directories') || $$')$$;
end $d$;
create user mapping for current_user server loopback options (user 'postgres');
CREATE OR REPLACE FUNCTION trigger_data()  RETURNS trigger
LANGUAGE plpgsql AS $$

declare
	oldnew text[];
	relid text;
    argstr text;
begin

	relid := TG_relid::regclass;
	argstr := '';
	for i in 0 .. TG_nargs - 1 loop
		if i > 0 then
			argstr := argstr || ', ';
		end if;
		argstr := argstr || TG_argv[i];
	end loop;

    RAISE NOTICE '%(%) % % % ON %',
		tg_name, argstr, TG_when, TG_level, TG_OP, relid;
    oldnew := '{}'::text[];
	if TG_OP != 'INSERT' then
		oldnew := array_append(oldnew, format('OLD: %s', OLD));
	end if;

	if TG_OP != 'DELETE' then
		oldnew := array_append(oldnew, format('NEW: %s', NEW));
	end if;

    RAISE NOTICE '%', array_to_string(oldnew, ',');

	if TG_OP = 'DELETE' then
		return OLD;
	else
		return NEW;
	end if;
end;
$$;
-- Check SELECT FOR UPDATE/SHARE with an inherited source table
create table loct1 (f1 int, f2 int, f3 int);
create table loct2 (f1 int, f2 int, f3 int);

alter table loct1 set (autovacuum_enabled = 'false');
alter table loct2 set (autovacuum_enabled = 'false');

create table foo (f1 int, f2 int);
create foreign table foo2 (f3 int) inherits (foo)
  server loopback options (table_name 'loct1');
create table bar (f1 int, f2 int);
create foreign table bar2 (f3 int) inherits (bar)
  server loopback options (table_name 'loct2');

alter table foo set (autovacuum_enabled = 'false');
alter table bar set (autovacuum_enabled = 'false');

insert into foo values(1,1);
insert into foo values(3,3);
insert into foo2 values(2,2,2);
insert into foo2 values(4,4,4);
insert into bar values(1,11);
insert into bar values(2,22);
insert into bar values(6,66);
insert into bar2 values(3,33,33);
insert into bar2 values(4,44,44);
insert into bar2 values(7,77,77);
-- whole rows and row marks of the parent
explain (verbose, costs off) select bar from bar;
select bar from bar order by 1;
explain (verbose, costs off) select foo2 from foo2;
explain (verbose, costs off) select * from bar for update;
explain (verbose, costs off) select * from ONLY bar, bar2 where bar.f1 = bar2.f1 for update of bar;
-- a parent with a foreign member on the nullable side of a join, not locked
begin;
update loct1 set f2 = bar.f2 from loct2 left join bar on loct2.f1 = bar.f1 where loct1.f1 = loct2.f1 returning loct1.*, bar;
rollback;
select loct1.f1, bar from loct1 left join bar on loct1.f1 = bar.f1 order by 1 for update of loct1;

explain (verbose, costs off)
select * from bar where f1 in (select f1 from foo) for update;
select * from bar where f1 in (select f1 from foo) for update;

explain (verbose, costs off)
select * from bar where f1 in (select f1 from foo) for share;
select * from bar where f1 in (select f1 from foo) for share;

-- Now check SELECT FOR UPDATE/SHARE with an inherited source table,
-- where the parent is itself a foreign table
create table loct4 (f1 int, f2 int, f3 int);
create foreign table foo2child (f3 int) inherits (foo2)
  server loopback options (table_name 'loct4');

explain (verbose, costs off)
select * from bar where f1 in (select f1 from foo2) for share;
select * from bar where f1 in (select f1 from foo2) for share;

drop foreign table foo2child;

-- And with a local child relation of the foreign table parent
create table foo2child (f3 int) inherits (foo2);

explain (verbose, costs off)
select * from bar where f1 in (select f1 from foo2) for share;
select * from bar where f1 in (select f1 from foo2) for share;

drop table foo2child;

-- Check UPDATE with inherited target and an inherited source table
explain (verbose, costs off)
update bar set f2 = f2 + 100 where f1 in (select f1 from foo);
update bar set f2 = f2 + 100 where f1 in (select f1 from foo);

select tableoid::regclass, * from bar order by 1,2;

-- Check UPDATE with inherited target and an appendrel subquery
-- (ponytail: no EXPLAIN: the UNION ALL's whole-row mark shows ss.*, stock
-- computes ROW(foo.f1) in its members)
update bar set f2 = f2 + 100
from
  ( select f1 from foo union all select f1+3 from foo ) ss
where bar.f1 = ss.f1;

select tableoid::regclass, * from bar order by 1,2;


-- P1-385: UPDATE/DELETE with inherited target and row-level triggers on the
-- foreign child (its old row is the wholerow junk column)
-- P1-340k: without them, the foreign member is modified directly
explain (verbose, costs off)
update bar set f2 = f2 + 100 returning *;
update bar set f2 = f2 + 100 returning *;
explain (verbose, costs off)
update bar set f2 = f2 + 100;
update bar set f2 = f2 + 100;
begin;
explain (verbose, costs off)
delete from foo where f1 < 5 returning *;
delete from foo where f1 < 5 returning *;
delete from foo where f1 < 5;
rollback;
CREATE TRIGGER trig_row_before
BEFORE UPDATE OR DELETE ON bar2
FOR EACH ROW EXECUTE PROCEDURE trigger_data(23,'skidoo');

CREATE TRIGGER trig_row_after
AFTER UPDATE OR DELETE ON bar2
FOR EACH ROW EXECUTE PROCEDURE trigger_data(23,'skidoo');

explain (verbose, costs off)
update bar set f2 = f2 + 100;
update bar set f2 = f2 + 100;
-- every member excluded: the row identity columns are NULLs
explain (verbose, costs off)
update bar set f2 = f2 + 100 where false;
update bar set f2 = f2 + 100 where false;

explain (verbose, costs off)
delete from bar where f2 < 400;
delete from bar where f2 < 400;
select tableoid::regclass, * from bar order by 1,2;
-- a foreign member whose columns are in another order than the parent's
create table loct3 (f3 int, f2 int, f1 int);
create foreign table bar3 (f3 int, f2 int, f1 int)
  server loopback options (table_name 'loct3');
alter foreign table bar3 inherit bar;
insert into bar3 values (30, 300, 3), (80, 800, 8);
CREATE TRIGGER trig_row_before
BEFORE UPDATE OR DELETE ON bar3
FOR EACH ROW EXECUTE PROCEDURE trigger_data(23,'skidoo');
explain (verbose, costs off)
update bar set f2 = f2 + 1 where f1 = 3;
update bar set f2 = f2 + 1 where f1 = 3;
select * from loct3 order by 1;
update bar set f1 = f1 + 10 where f1 = 8 returning *;
select * from loct3 order by 1;
delete from bar where f1 = 3;
select tableoid::regclass, * from bar order by 1,2;
-- no row triggers left (ponytail: stock's Foreign Delete of members under
-- the Append, direct modify, is not done yet)
drop trigger trig_row_before on bar2;
drop trigger trig_row_after on bar2;
drop trigger trig_row_before on bar3;
delete from bar where f1 = 18;
select tableoid::regclass, * from bar order by 1,2;
-- foreign partitions with row triggers, some pruned
create table pt (a int, b int, c text) partition by list (a);
create table loct_p1 (a int, b int, c text);
create foreign table pt1 partition of pt for values in (1)
  server loopback options (table_name 'loct_p1');
create table pt2 partition of pt for values in (2);
create table pt3 partition of pt for values in (3);
insert into pt values (1, 10, 'one'), (2, 20, 'two'), (3, 30, 'three');
CREATE TRIGGER trig_row_before
BEFORE UPDATE OR DELETE ON pt1
FOR EACH ROW EXECUTE PROCEDURE trigger_data(23,'skidoo');
explain (verbose, costs off)
update pt set b = b + 1 where a in (1, 3);
update pt set b = b + 1 where a in (1, 3);
-- (the foreign partition pruned: no wholerow)
explain (verbose, costs off)
update pt set b = b + 1 where a = 3;
update pt set b = b + 1 where a = 1;
update pt set b = b + 1 from (values (1), (2)) v(x) where a = x;
create table ptx (x int);
insert into ptx values (1), (3);
explain (verbose, costs off)
update pt set b = b + 1 from ptx where a = x;
update pt set b = b + 1 from ptx where a = x;
select * from pt order by 1;
delete from pt where a in (1, 2);
select * from pt order by 1;
-- UPDATE through a view of a foreign table reads its old row whole too
create table loctv (a int, b int, c text);
create foreign table ftv (a int, b int, c text) server loopback options (table_name 'loctv');
insert into ftv values (1, 5, 'x'), (2, 1, 'y');
create view vv as select a, b from ftv where a < b with check option;
explain (verbose, costs off)
update vv set b = b + 1;
update vv set b = b + 1;
select * from loctv order by 1;
-- P1-340j: check option of a row routed into a foreign partition: checked on the row the remote returns
create function wco_trig() returns trigger as $$begin new.a := new.a + 10; return new; end$$ language plpgsql;
create table wco_loc (a int, b int);
create trigger wco_trig before insert or update on wco_loc for each row execute procedure wco_trig();
create foreign table wco_ft (a int, b int) server loopback options (table_name 'wco_loc');
create table wco_parent (a int, b int) partition by range(a);
alter table wco_parent attach partition wco_ft for values from (0) to (100);
create view wco_v as select * from wco_parent where a < b with check option;
explain (verbose, costs off) insert into wco_v values (0, 5);
insert into wco_v values (0, 5);
insert into wco_v values (0, 15);
alter server loopback options (add batch_size '10');
explain (verbose, costs off) insert into wco_v values (0, 15), (0, 5);
insert into wco_v values (0, 15), (0, 5);
alter server loopback options (drop batch_size);
select * from wco_loc order by 1, 2;
-- P1-340j: a PlaceHolderVar evaluated at the top of a foreign join is computed by its Foreign Scan
create table phv_loc (c1 int, c2 int);
insert into phv_loc select i, i from generate_series(1, 30) i;
create foreign table phv_f1 (c1 int, c2 int) server loopback options (table_name 'phv_loc');
create foreign table phv_f2 (c1 int, c2 int) server loopback options (table_name 'phv_loc');
select t.c1, q.* from phv_loc t left join (select 13, phv_f1.c1, phv_f2.c1 from phv_f1 right join phv_f2 on (phv_f1.c1 = phv_f2.c1) where phv_f1.c1 = 12) q(a, b, c) on (t.c1 = q.b) where t.c1 between 10 and 15 order by 1;
select t.c1, ss.* from phv_loc t left join (select phv_f1.c1, coalesce(phv_f1.c2 + phv_f2.c2, 0) from phv_f1 inner join phv_f2 on (phv_f1.c1 = phv_f2.c1 and phv_f1.c1 < 5)) ss on (t.c1 = ss.c1) where t.c1 < 8 order by 1;
-- FOR UPDATE OF one table: the subquery is flattened, its foreign tables' whole rows are row marks
select t.c1, ss.* from phv_loc t left join (select phv_f1.c1, coalesce(phv_f1.c2 + phv_f2.c2, 0) from phv_f1 inner join phv_f2 on (phv_f1.c1 = phv_f2.c1 and phv_f1.c1 < 5)) ss on (t.c1 = ss.c1) where t.c1 < 8 order by 1 for update of t;
-- P1-340k: direct modify of a foreign partition; no routing into it
create table utrtest (a int, b text) partition by list (a);
create table loct (a int check (a in (1)), b text);
create foreign table remp (a int check (a in (1)), b text) server loopback options (table_name 'loct');
create table locp (a int check (a in (2)), b text);
alter table utrtest attach partition remp for values in (1);
alter table utrtest attach partition locp for values in (2);
insert into utrtest values (1, 'foo');
insert into utrtest values (2, 'qux');
update utrtest set a = 1 where b = 'qux' returning *;
explain (verbose, costs off)
update utrtest set a = 1 where a = 1 or a = 2 returning *;
update utrtest set a = 1 where a = 1 or a = 2 returning *;
explain (verbose, costs off)
update utrtest set a = 1 returning *;
update utrtest set a = 1 returning *;
explain (verbose, costs off)
update utrtest set b = b || '!' where a = 1 returning *;
update utrtest set b = b || '!' where a = 1 returning *;
prepare upd(int) as update utrtest set b = b || '?' where a = $1 returning tableoid::regclass, a, b;
explain (verbose, costs off) execute upd(1);
execute upd(1);
select tableoid::regclass, * from utrtest order by 2, 3;
-- a row routed into a foreign partition: RETURNING reads the remote's row
create function br_ins() returns trigger language plpgsql as $$ begin new.b := new.b || ' triggered !'; return new; end $$;
create trigger loct_br_insert_trigger before insert on loct for each row execute procedure br_ins();
delete from utrtest;
insert into utrtest values (2, 'qux');
update utrtest set a = 1 where a = 2 returning *;
drop table utrtest;
drop table loct;
-- ON CONFLICT DO NOTHING routed into a foreign partition
create table itrtest (a int, b text) partition by list (a);
create table iloct (a int, b text);
create foreign table iremp (a int, b text) server loopback options (table_name 'iloct');
alter table itrtest attach partition iremp for values in (1);
create unique index iloct_idx on iloct (a);
insert into itrtest values (1, 'foo') on conflict do nothing returning *;
insert into itrtest values (1, 'foo') on conflict do nothing returning *;
drop table itrtest;
drop table iloct;
-- WHERE CURRENT OF reaching a foreign member's scan
insert into bar2 values (70, 1, 1);
begin;
declare c cursor for select * from bar where f1 = 70;
fetch from c;
update bar set f2 = null where current of c;
rollback;
-- UPDATE of a foreign table with generated columns: they are SET to
-- DEFAULT, its wholerow column is its whole row
create table gloc1 (a int, b int generated always as (a * 2) stored, c int);
create foreign table grem1 (a int, b int generated always as (a * 2) stored, c int generated always as (a * 3) virtual) server loopback options(table_name 'gloc1');
insert into grem1 (a) values (1), (2);
explain (verbose, costs off) update grem1 set a = 22 where a = 2;
update grem1 set a = 22 where a = 2;
select * from gloc1 order by a;
select * from grem1 order by a;
explain (verbose, costs off) select grem1 from grem1;
drop foreign table grem1;
drop table gloc1;
-- P1-340l: partitionwise joins of foreign partitions (postgres_fdw.sql's
-- section): child joins pushed down per partition pair, sorted when one
-- is left, the final target computed by the child joins
SET enable_partitionwise_join=on;

CREATE TABLE fprt1 (a int, b int, c varchar) PARTITION BY RANGE(a);
CREATE TABLE fprt1_p1 (LIKE fprt1);
CREATE TABLE fprt1_p2 (LIKE fprt1);
ALTER TABLE fprt1_p1 SET (autovacuum_enabled = 'false');
ALTER TABLE fprt1_p2 SET (autovacuum_enabled = 'false');
INSERT INTO fprt1_p1 SELECT i, i, to_char(i/50, 'FM0000') FROM generate_series(0, 249, 2) i;
INSERT INTO fprt1_p2 SELECT i, i, to_char(i/50, 'FM0000') FROM generate_series(250, 499, 2) i;
CREATE FOREIGN TABLE ftprt1_p1 PARTITION OF fprt1 FOR VALUES FROM (0) TO (250)
	SERVER loopback OPTIONS (table_name 'fprt1_p1', use_remote_estimate 'true');
CREATE FOREIGN TABLE ftprt1_p2 PARTITION OF fprt1 FOR VALUES FROM (250) TO (500)
	SERVER loopback OPTIONS (TABLE_NAME 'fprt1_p2');
ANALYZE fprt1;
ANALYZE fprt1_p1;
ANALYZE fprt1_p2;

CREATE TABLE fprt2 (a int, b int, c varchar) PARTITION BY RANGE(b);
CREATE TABLE fprt2_p1 (LIKE fprt2);
CREATE TABLE fprt2_p2 (LIKE fprt2);
ALTER TABLE fprt2_p1 SET (autovacuum_enabled = 'false');
ALTER TABLE fprt2_p2 SET (autovacuum_enabled = 'false');
INSERT INTO fprt2_p1 SELECT i, i, to_char(i/50, 'FM0000') FROM generate_series(0, 249, 3) i;
INSERT INTO fprt2_p2 SELECT i, i, to_char(i/50, 'FM0000') FROM generate_series(250, 499, 3) i;
CREATE FOREIGN TABLE ftprt2_p1 (b int, c varchar, a int)
	SERVER loopback OPTIONS (table_name 'fprt2_p1', use_remote_estimate 'true');
ALTER TABLE fprt2 ATTACH PARTITION ftprt2_p1 FOR VALUES FROM (0) TO (250);
CREATE FOREIGN TABLE ftprt2_p2 PARTITION OF fprt2 FOR VALUES FROM (250) TO (500)
	SERVER loopback OPTIONS (table_name 'fprt2_p2', use_remote_estimate 'true');
ANALYZE fprt2;
ANALYZE fprt2_p1;
ANALYZE fprt2_p2;
-- inner join three tables
EXPLAIN (COSTS OFF)
SELECT t1.a,t2.b,t3.c FROM fprt1 t1 INNER JOIN fprt2 t2 ON (t1.a = t2.b) INNER JOIN fprt1 t3 ON (t2.b = t3.a) WHERE t1.a % 25 =0 ORDER BY 1,2,3;
SELECT t1.a,t2.b,t3.c FROM fprt1 t1 INNER JOIN fprt2 t2 ON (t1.a = t2.b) INNER JOIN fprt1 t3 ON (t2.b = t3.a) WHERE t1.a % 25 =0 ORDER BY 1,2,3;

-- left outer join + nullable clause
EXPLAIN (COSTS OFF)
SELECT t1.a,t2.b,t2.c FROM fprt1 t1 LEFT JOIN (SELECT * FROM fprt2 WHERE a < 10) t2 ON (t1.a = t2.b and t1.b = t2.a) WHERE t1.a < 10 ORDER BY 1,2,3;
SELECT t1.a,t2.b,t2.c FROM fprt1 t1 LEFT JOIN (SELECT * FROM fprt2 WHERE a < 10) t2 ON (t1.a = t2.b and t1.b = t2.a) WHERE t1.a < 10 ORDER BY 1,2,3;

-- with whole-row reference; partitionwise join does not apply
EXPLAIN (COSTS OFF)
SELECT t1.wr, t2.wr FROM (SELECT t1 wr, a FROM fprt1 t1 WHERE t1.a % 25 = 0) t1 FULL JOIN (SELECT t2 wr, b FROM fprt2 t2 WHERE t2.b % 25 = 0) t2 ON (t1.a = t2.b) ORDER BY 1,2;
SELECT t1.wr, t2.wr FROM (SELECT t1 wr, a FROM fprt1 t1 WHERE t1.a % 25 = 0) t1 FULL JOIN (SELECT t2 wr, b FROM fprt2 t2 WHERE t2.b % 25 = 0) t2 ON (t1.a = t2.b) ORDER BY 1,2;

-- join with lateral reference
EXPLAIN (COSTS OFF)
SELECT t1.a,t1.b FROM fprt1 t1, LATERAL (SELECT t2.a, t2.b FROM fprt2 t2 WHERE t1.a = t2.b AND t1.b = t2.a) q WHERE t1.a%25 = 0 ORDER BY 1,2;
SELECT t1.a,t1.b FROM fprt1 t1, LATERAL (SELECT t2.a, t2.b FROM fprt2 t2 WHERE t1.a = t2.b AND t1.b = t2.a) q WHERE t1.a%25 = 0 ORDER BY 1,2;

-- with PHVs, partitionwise join selected but no join pushdown
EXPLAIN (COSTS OFF)
SELECT t1.a, t1.phv, t2.b, t2.phv FROM (SELECT 't1_phv' phv, * FROM fprt1 WHERE a % 25 = 0) t1 FULL JOIN (SELECT 't2_phv' phv, * FROM fprt2 WHERE b % 25 = 0) t2 ON (t1.a = t2.b) ORDER BY t1.a, t2.b;
explain (verbose, costs off) select t1.a+1, t2.c||'x' from fprt1 t1 join fprt1 t2 on t1.a=t2.a;
select t1.a+1, t2.c||'x' from fprt1 t1 join fprt1 t2 on t1.a=t2.a order by 1 limit 3;
RESET enable_partitionwise_join;
-- cross-partition UPDATE into a foreign partition pruned from the result relations
create table bcu (a int) partition by list (a);
create table bcu1 (like bcu);
create foreign table bcu1_f partition of bcu for values in (1) server loopback options (table_name 'bcu1', batch_size '10');
create table bcu2 partition of bcu for values in (2);
create table bcu3 (like bcu);
create foreign table bcu3_f partition of bcu for values in (3) server loopback options (table_name 'bcu3', batch_size '1');
insert into bcu values (2), (2);
update bcu t set a = 1 from (values (1), (2)) s(a) where t.a = s.a and s.a = 2;
insert into bcu values (2), (2);
update bcu t set a = 3 from (values (1), (2)) s(a) where t.a = s.a and s.a = 2;
select tableoid::regclass, * from bcu order by 1;
drop table bcu;
drop table bcu1;
drop table bcu3;
-- P1-340m: sorted foreign scans under ordered Append / Merge Append
SET enable_partitionwise_join=on;
EXPLAIN (COSTS OFF)
SELECT t1.a, t2.b FROM fprt1 t1 INNER JOIN fprt2 t2 ON (t1.a = t2.b) WHERE t1.a % 25 = 0 ORDER BY 1,2 FOR UPDATE OF t1;
SELECT t1.a, t2.b FROM fprt1 t1 INNER JOIN fprt2 t2 ON (t1.a = t2.b) WHERE t1.a % 25 = 0 ORDER BY 1,2 FOR UPDATE OF t1;
RESET enable_partitionwise_join;
CREATE TABLE sort_t1 (c1 int PRIMARY KEY, c2 int NOT NULL, c3 text);
INSERT INTO sort_t1 SELECT i, i % 10, to_char(i, 'FM00000') FROM generate_series(1, 1000) i;
ANALYZE sort_t1;
CREATE FOREIGN TABLE sort_ft1 (c1 int NOT NULL, c2 int NOT NULL, c3 text)
	SERVER loopback OPTIONS (table_name 'sort_t1');
CREATE FOREIGN TABLE sort_ft2 (c1 int NOT NULL, c2 int NOT NULL, cx int, c3 text)
	SERVER loopback OPTIONS (table_name 'sort_t1');
ALTER FOREIGN TABLE sort_ft2 DROP COLUMN cx;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM (
    SELECT 1 AS type,c1 FROM sort_ft1
    UNION ALL
    SELECT 2 AS type,c1 FROM sort_ft2
) a ORDER BY type,c1;
EXPLAIN (VERBOSE, COSTS OFF)
SELECT * FROM (
    SELECT 1 AS type,c1 FROM sort_ft1
    UNION ALL
    SELECT 2 AS type,c1 FROM sort_ft2
) a ORDER BY type;
CREATE TABLE pagg_tab (a int, b int, c text) PARTITION BY RANGE(a);
CREATE TABLE pagg_tab_p1 (LIKE pagg_tab);
CREATE TABLE pagg_tab_p2 (LIKE pagg_tab);
CREATE TABLE pagg_tab_p3 (LIKE pagg_tab);
INSERT INTO pagg_tab_p1 SELECT i % 30, i % 50, to_char(i/30, 'FM0000') FROM generate_series(1, 3000) i WHERE (i % 30) < 10;
INSERT INTO pagg_tab_p2 SELECT i % 30, i % 50, to_char(i/30, 'FM0000') FROM generate_series(1, 3000) i WHERE (i % 30) < 20 and (i % 30) >= 10;
INSERT INTO pagg_tab_p3 SELECT i % 30, i % 50, to_char(i/30, 'FM0000') FROM generate_series(1, 3000) i WHERE (i % 30) < 30 and (i % 30) >= 20;
CREATE FOREIGN TABLE fpagg_tab_p1 PARTITION OF pagg_tab FOR VALUES FROM (0) TO (10) SERVER loopback OPTIONS (table_name 'pagg_tab_p1');
CREATE FOREIGN TABLE fpagg_tab_p2 PARTITION OF pagg_tab FOR VALUES FROM (10) TO (20) SERVER loopback OPTIONS (table_name 'pagg_tab_p2');
CREATE FOREIGN TABLE fpagg_tab_p3 PARTITION OF pagg_tab FOR VALUES FROM (20) TO (30) SERVER loopback OPTIONS (table_name 'pagg_tab_p3');
ANALYZE pagg_tab;
ANALYZE fpagg_tab_p1;
ANALYZE fpagg_tab_p2;
ANALYZE fpagg_tab_p3;
SET enable_partitionwise_aggregate TO false;
EXPLAIN (COSTS OFF)
SELECT a, sum(b), min(b), count(*) FROM pagg_tab GROUP BY a HAVING avg(b) < 22 ORDER BY 1;
SET enable_partitionwise_aggregate TO true;
EXPLAIN (COSTS OFF)
SELECT a, sum(b), min(b), count(*) FROM pagg_tab GROUP BY a HAVING avg(b) < 22 ORDER BY 1;
SELECT a, sum(b), min(b), count(*) FROM pagg_tab GROUP BY a HAVING avg(b) < 22 ORDER BY 1;
-- (ponytail: no EXPLAIN VERBOSE: stock's scan returns t1.* and prints
-- count(((t1.*)::pagg_tab)); ours returns the columns)
SELECT a, count(t1) FROM pagg_tab t1 GROUP BY a HAVING avg(b) < 22 ORDER BY 1;
EXPLAIN (COSTS OFF)
SELECT b, avg(a), max(a), count(*) FROM pagg_tab GROUP BY b HAVING sum(a) < 700 ORDER BY 1;
RESET enable_partitionwise_aggregate;
-- P1-387: an inherited UPDATE target scanned by a Merge Append (a sorted
-- foreign member): each member computes its `wholerow` (the foreign one
-- its own row, the local NULL::record), not one NULL over the Merge Append
create table mloc1 (f1 int, f2 int, f3 int);
create table mloc2 (f1 int, f2 int, f3 int);
create table mfoo (f1 int, f2 int);
create foreign table mfoo2 (f3 int) inherits (mfoo)
  server loopback options (table_name 'mloc1', use_remote_estimate 'true');
create table mbar (f1 int, f2 int);
create foreign table mbar2 (f3 int) inherits (mbar)
  server loopback options (table_name 'mloc2', use_remote_estimate 'true');
insert into mloc1 select g, g, g from generate_series(2, 2000, 2) g;
insert into mfoo select g, g from generate_series(1, 2000, 2) g;
insert into mloc2 select g, g, g from generate_series(1, 2000, 3) g;
insert into mbar select g, g from generate_series(2, 2000, 3) g;
create index on mloc1 (f1);
create index on mfoo (f1);
create index on mloc2 (f1);
create index on mbar (f1);
analyze mloc1, mloc2, mfoo, mbar, mfoo2, mbar2;
set enable_hashjoin = off;
set enable_nestloop = off;
set enable_sort = off;
explain (costs off)
update mbar set f2 = f2 + 100 from (select f1 from mfoo union all select f1 + 3 from mfoo) ss where mbar.f1 = ss.f1;
begin;
update mbar set f2 = f2 + 100 from (select f1 from mfoo union all select f1 + 3 from mfoo) ss
  where mbar.f1 = ss.f1 and mbar.f1 < 30 returning mbar.*, ss;
select tableoid::regclass, * from mbar where f1 < 30 order by 1, 2;
rollback;
begin;
update mbar set f2 = mfoo.f2 from mfoo where mbar.f1 = mfoo.f1 and mbar.f1 < 30 returning mbar.*, mfoo;
rollback;
explain (costs off)
select b from mbar b order by f1 limit 5;
select b from mbar b order by f1 limit 5;
explain (costs off)
select ss from (select f1, f2 from mfoo union all select f1 + 1, f2 from mfoo) ss order by f1 limit 5;
select ss from (select f1, f2 from mfoo union all select f1 + 1, f2 from mfoo) ss order by f1 limit 5;
reset enable_hashjoin;
reset enable_nestloop;
reset enable_sort;
-- P1-340n: parameterized foreign scans (use_remote_estimate): nested loops
-- passing join columns as $n, class-made clause orientation, parameterized
-- Appends over foreign partitions
create table pl (c1 int primary key, c2 int not null, c3 text, c7 char(10));
insert into pl select id, id % 10, to_char(id, 'FM00000'), id % 10 from generate_series(1, 1000) id;
analyze pl;
create foreign table pf (c1 int, c2 int, c3 text, c7 char(10)) server loopback
  options (table_name 'pl', use_remote_estimate 'true');
explain (verbose, costs off) select * from pl a, pf b where a.c1 = 47 and b.c1 = a.c2;
select * from pl a, pf b where a.c1 = 47 and b.c1 = a.c2;
explain (verbose, costs off) select * from pf a, pf b
  where a.c2 = 6 and b.c1 = a.c1 and b.c7 = upper(a.c7);
explain (verbose, costs off) select * from pf a, pf b where a.c2 = 6 and b.c3 = a.c3 and b.c1 = a.c1;
select count(*) from pf a, pf b where a.c2 = 6 and b.c3 = a.c3 and b.c1 = a.c1;
create table ppt (a int, b int, c text) partition by range (a);
create table pbase1 (a int, b int, c text);
create table pbase2 (a int, b int, c text);
create foreign table pp1 partition of ppt for values from (1000) to (2000)
  server loopback options (table_name 'pbase1');
create foreign table pp2 partition of ppt for values from (2000) to (3000)
  server loopback options (table_name 'pbase2');
insert into pp1 select 1000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
insert into pp2 select 2000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
create table pp3 partition of ppt for values from (3000) to (4000);
insert into pp3 select 3000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
analyze ppt;
create table plocal (a int, b int, c text);
insert into plocal values (1505, 505, 'foo'), (2505, 505, 'bar');
analyze plocal;
create index on pbase1 (a);
create index on pbase2 (a);
create index on pp3 (a);
analyze pbase1;
analyze pbase2;
analyze pp3;
alter foreign table pp1 options (use_remote_estimate 'true');
alter foreign table pp2 options (use_remote_estimate 'true');
explain (verbose, costs off) select * from plocal, ppt where plocal.a = ppt.a and plocal.c = 'bar';
select * from plocal, ppt where plocal.a = ppt.a and plocal.c = 'bar';
select * from plocal, ppt where plocal.a = ppt.a order by 1;
-- P1-340o: scans read as the view owner (checkAsUser): no join pushdown
-- across users, the owner's user mapping
create table vo_l1 (c1 int, c2 int);
create table vo_l2 (c1 int, c2 int);
insert into vo_l1 select g, g from generate_series(1, 20) g;
insert into vo_l2 select g, g from generate_series(1, 20) g;
create foreign table vo_f1 (c1 int, c2 int) server loopback options (table_name 'vo_l1');
create foreign table vo_f2 (c1 int, c2 int) server loopback options (table_name 'vo_l2');
create role regress_vo_owner superuser;
create user mapping for regress_vo_owner server loopback options (user 'postgres');
create view vo_v1 as select * from vo_f1;
create view vo_v2 as select * from vo_f2;
alter view vo_v2 owner to regress_vo_owner;
explain (verbose, costs off) select t1.c1, t2.c2 from vo_v1 t1 left join vo_v2 t2 on t1.c1 = t2.c1 order by 1, 2 limit 3;
select t1.c1, t2.c2 from vo_v1 t1 left join vo_v2 t2 on t1.c1 = t2.c1 order by 1, 2 limit 3;
alter view vo_v1 owner to regress_vo_owner;
explain (verbose, costs off) select t1.c1, t2.c2 from vo_v1 t1 left join vo_v2 t2 on t1.c1 = t2.c1 order by 1, 2 limit 3;
explain (verbose, costs off) select t1.c1, t2.c2 from vo_v1 t1 left join vo_f2 t2 on t1.c1 = t2.c1 order by 1, 2 limit 3;
alter view vo_v1 owner to current_user;
explain (verbose, costs off) select t1.c1, t2.c2 from vo_v1 t1 left join vo_f2 t2 on t1.c1 = t2.c1 order by 1, 2 limit 3;
create role regress_vo_other;
grant select on vo_f1 to regress_vo_other;
alter view vo_v1 owner to regress_vo_other;
alter foreign table vo_f1 options (add use_remote_estimate 'true');
explain (verbose, costs off) select * from vo_v1;
explain (verbose, costs off) select * from (select * from vo_v1 union all select * from vo_v1) s;
drop view vo_v1, vo_v2;
drop user mapping for regress_vo_owner server loopback;
drop role regress_vo_owner, regress_vo_other;
-- P1-340o: a sort operator of an extension's operator class ships once the extension holds it
create table so_a(c1 int, c2 int);
insert into so_a select g, g % 7 from generate_series(1, 100) g;
create foreign table so_fa(c1 int, c2 int) server loopback options (table_name 'so_a');
create operator public.<^ (leftarg = int4, rightarg = int4, procedure = int4eq);
create operator public.=^ (leftarg = int4, rightarg = int4, procedure = int4lt);
create operator public.>^ (leftarg = int4, rightarg = int4, procedure = int4gt);
create operator family so_family using btree;
create function so_cmp(a int, b int) returns int as $$begin return btint4cmp(a, b); end $$ language plpgsql;
create operator class so_class for type int using btree family so_family as
 operator 1 public.<^, operator 3 public.=^, operator 5 public.>^, function 1 so_cmp(int, int);
comment on operator class so_class using btree is 'c';
comment on operator family so_family using btree is 'f';
select d.description from pg_description d join pg_opclass c on c.oid = d.objoid and d.classoid = 'pg_opclass'::regclass where c.opcname = 'so_class';
select d.description from pg_description d join pg_opfamily f on f.oid = d.objoid and d.classoid = 'pg_opfamily'::regclass where f.opfname = 'so_family';
explain (verbose, costs off) select * from so_fa order by c1 using operator(public.<^);
explain (verbose, costs off) select array_agg(c1 order by c1 using operator(public.<^)) from so_fa where c2 = 6 group by c2;
alter extension postgres_fdw add operator class so_class using btree;
alter extension postgres_fdw add function so_cmp(a int, b int);
alter extension postgres_fdw add operator family so_family using btree;
alter extension postgres_fdw add operator public.<^(int, int);
alter extension postgres_fdw add operator public.=^(int, int);
alter extension postgres_fdw add operator public.>^(int, int);
alter server loopback options (add extensions 'postgres_fdw');
explain (verbose, costs off) select * from so_fa order by c1 using operator(public.<^);
select * from so_fa order by c1 using operator(public.<^) limit 3;
alter extension postgres_fdw drop operator class so_class using btree;
alter extension postgres_fdw drop function so_cmp(a int, b int);
alter extension postgres_fdw drop operator family so_family using btree;
alter extension postgres_fdw drop operator public.<^(int, int);
alter extension postgres_fdw drop operator public.=^(int, int);
alter extension postgres_fdw drop operator public.>^(int, int);
alter server loopback options (drop extensions);
drop operator class so_class using btree;
drop operator family so_family using btree;
drop function so_cmp(int, int);
drop operator public.<^(int, int);
drop operator public.=^(int, int);
drop operator public.>^(int, int);
drop foreign table so_fa;
drop table so_a;
-- P1-340o: implicit casts in references, DISTINCT keys made redundant, a merge join's Material
create table pc(a int, b text, c int);
insert into pc select g, g::text, g from generate_series(1, 50) g;
analyze pc;
create foreign table fpc(a int, b text, c int) server loopback options (table_name 'pc');
explain (verbose, costs off) select * from pc order by a, b collate "C";
explain (verbose, costs off) select * from fpc order by a, b collate "C" limit 3;
explain (verbose, costs off) select distinct x.a, y.a from pc x, pc y where x.a = y.a;
select count(*) from (select distinct x.a, y.a from pc x, pc y where x.a = y.a) s;
create text search configuration public.pc_search (copy = pg_catalog.english);
explain (verbose, costs off) select a from fpc where length(to_tsvector('pc_search'::regconfig, b)) > 0;
alter extension postgres_fdw add text search configuration public.pc_search;
alter server loopback options (add extensions 'postgres_fdw');
explain (verbose, costs off) select a from fpc where length(to_tsvector('pc_search'::regconfig, b)) > 0;
alter server loopback options (drop extensions);
alter extension postgres_fdw drop text search configuration public.pc_search;
drop text search configuration public.pc_search;
set enable_hashjoin = off; set enable_nestloop = off;
explain (verbose, costs off) select x.a, y.a from fpc x join fpc y on x.a = y.a;
reset enable_hashjoin; reset enable_nestloop;
drop foreign table fpc;
drop table pc;
-- P1-340o: a grouping over a sorted foreign scan; a semi join's class member order
create table pg1(a int, b int);
insert into pg1 select g, g % 10 from generate_series(1, 1000) g;
analyze pg1;
create foreign table fpg1(a int, b int) server loopback options (table_name 'pg1');
create aggregate pg_my_sum(int) (sfunc = int4pl, stype = int);
set enable_hashagg = off;
explain (verbose, costs off) select b, pg_my_sum(a) from fpg1 group by b order by b;
select b, pg_my_sum(a) from fpg1 group by b order by b limit 3;
reset enable_hashagg;
create table pg2(c1 int, c2 int); create table pg4(c1 int, c2 int);
insert into pg2 select g, g % 10 from generate_series(1, 1000) g;
insert into pg4 select g, g from generate_series(1, 100) g;
analyze pg2, pg4;
set enable_mergejoin = off; set enable_nestloop = off;
explain (verbose, costs off) select pg2.*, pg4.* from pg2 join pg4 on pg2.c2 = pg4.c1
  where pg2.c1 > 900 and exists (select 1 from pg1 where pg4.c1 = pg1.a) order by pg2.c1;
reset enable_mergejoin; reset enable_nestloop;
drop aggregate pg_my_sum(int);
drop foreign table fpg1;
drop table pg1, pg2, pg4;
-- P1-340o: INSERT ... SELECT ... LIMIT keeps its subquery scan; application_name %c and %C
create table pi1(a int, b int, c int default 5, d text);
explain (verbose, costs off) insert into pi1 (a, b) select a + 1, b from pi1 limit 3;
drop table pi1;
create table pi2(a int);
create foreign table fpi2(a int) server loopback options (table_name 'pi2');
alter server loopback options (add application_name 'fdw_%C%c');
select * from fpi2;
select count(*) from pg_stat_activity
  where application_name = substring('fdw_' || current_setting('cluster_name') ||
    to_hex(trunc(extract(epoch from (select backend_start from
    pg_stat_get_activity(pg_backend_pid()))))::integer) || '.' ||
    to_hex(pg_backend_pid()) for current_setting('max_identifier_length')::int);
alter server loopback options (drop application_name);
drop foreign table fpi2;
drop table pi2;
