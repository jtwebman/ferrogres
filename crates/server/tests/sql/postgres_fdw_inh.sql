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
