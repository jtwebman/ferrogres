-- Triggers (P1-65 slice 1): CREATE/DROP/ALTER TRIGGER, ENABLE/DISABLE,
-- BEFORE/AFTER/INSTEAD OF, ROW/STATEMENT, WHEN, UPDATE OF, TRUNCATE,
-- COPY, PL/pgSQL trigger functions (NEW/OLD, TG_*). Must match stock.
-- Left out: transition tables, deferred constraint triggers, FK triggers,
-- event triggers.
create table tt (a int, b text);
create function trig_note() returns trigger language plpgsql as $$
begin
  raise notice '% % % % on %.% (%) nargs=% argv=%', tg_name, tg_when, tg_level, tg_op,
    tg_table_schema, tg_table_name, tg_relname, tg_nargs, tg_argv;
  if tg_level = 'ROW' then
    raise notice 'new=% old=%', new, old;
  end if;
  if tg_op = 'DELETE' then return old; end if;
  return new;
end $$;
create trigger t_bs before insert or update or delete on tt for each statement execute function trig_note('s1', 'x y');
create trigger t_br before insert or update or delete on tt for each row execute procedure trig_note(1, 2, 'three');
create trigger t_ar after insert or update or delete on tt for each row execute function trig_note();
create trigger t_as after insert or update or delete on tt for each statement execute function trig_note();
select tgname, tgtype, tgenabled, tgisinternal, tgnargs, tgattr, tgargs, tgqual, tgconstraint, tgdeferrable, tginitdeferred, tgoldtable, tgnewtable, tgfoid::regproc from pg_trigger where tgrelid = 'tt'::regclass order by tgname;
select relhastriggers from pg_class where oid = 'tt'::regclass;
select classid::regclass, refclassid::regclass, case when refclassid = 'pg_class'::regclass then refobjid::regclass::text when refclassid = 'pg_proc'::regclass then refobjid::regproc::text else refobjid::text end, refobjsubid, deptype from pg_depend where classid = 'pg_trigger'::regclass order by objid, refclassid, refobjsubid;
insert into tt values (1, 'one');
insert into tt values (2, 'two'), (3, 'three') returning *;
update tt set b = b || '!' where a >= 2;
delete from tt where a = 3;
select * from tt order by a;
-- BEFORE ROW can change NEW or skip the row
create function trig_mod() returns trigger language plpgsql as $$
begin
  if new.a < 0 then return null; end if;
  new.b := upper(new.b);
  new.a := new.a * 10;
  return new;
end $$;
create table tm (a int, b text);
create trigger tm_br before insert or update on tm for each row execute function trig_mod();
insert into tm values (1, 'x'), (-1, 'skipped'), (2, 'y') returning *;
update tm set b = 'z' where a = 10 returning a, b;
select * from tm order by a;
-- AFTER ROW triggers see the statement's rows; they fire at statement end
create table log (msg text);
create function trig_log() returns trigger language plpgsql as $$
declare n int;
begin
  select count(*) into n from tm;
  insert into log values (tg_name || ' ' || tg_op || ' ' || coalesce(new.a::text, old.a::text, '-') || ' count=' || n);
  return null;
end $$;
create trigger tm_ar after insert or delete on tm for each row execute function trig_log();
create trigger tm_as after insert or delete on tm for each statement execute function trig_log();
insert into tm values (3, 'p'), (4, 'q');
delete from tm where a = 30;
select * from log;
truncate log;
-- WHEN conditions with OLD and NEW
create table tw (a int, b int);
create trigger tw_when before update on tw for each row when (old.b is distinct from new.b) execute function trig_note();
create trigger tw_when_ins after insert on tw for each row when (new.a > 1) execute function trig_note('big');
insert into tw values (1, 1), (2, 2);
update tw set b = b where a = 1;
update tw set b = b + 1 where a = 1;
select tgname, tgqual is not null from pg_trigger where tgrelid = 'tw'::regclass order by 1;
-- UPDATE OF columns
create trigger tw_upd_of after update of b on tw for each row execute function trig_note('of b');
update tw set a = a + 100;
update tw set b = 7 where a = 101;
-- enable/disable
alter table tw disable trigger tw_when_ins;
insert into tw values (5, 5);
alter table tw enable trigger tw_when_ins;
alter table tw disable trigger all;
insert into tw values (6, 6);
update tw set b = 0;
alter table tw enable trigger user;
select tgname, tgenabled from pg_trigger where tgrelid = 'tw'::regclass order by 1;
alter table tw enable always trigger tw_upd_of;
alter table tw enable replica trigger tw_when;
select tgname, tgenabled from pg_trigger where tgrelid = 'tw'::regclass order by 1;
alter table tw disable trigger nosuch;
-- rename and drop
alter trigger tw_upd_of on tw rename to tw_upd_b;
alter trigger tw_upd_b on tw rename to tw_when;
alter trigger nosuch on tw rename to x;
drop trigger tw_upd_b on tw;
drop trigger if exists tw_upd_b on tw;
drop trigger if exists x on nosuch;
drop trigger if exists x on nosch.nosuch;
drop trigger nosuch on tw;
select tgname from pg_trigger where tgrelid = 'tw'::regclass order by 1;
-- CREATE OR REPLACE
create trigger tw_when before update on tw for each row execute function trig_note();
create or replace trigger tw_when after update on tw for each row execute function trig_note('replaced');
select tgname, tgtype, tgargs from pg_trigger where tgrelid = 'tw'::regclass order by 1;
-- errors
create trigger e1 before insert on tw for each row execute function nosuch();
create function not_trig() returns int language sql as 'select 1';
create trigger e2 before insert on tw for each row execute function not_trig();
create trigger e3 instead of insert on tw for each row execute function trig_note();
create trigger e4 before truncate on tw for each row execute function trig_note();
create trigger e5 before insert on tw for each row when (old.a > 0) execute function trig_note();
create trigger e6 before delete on tw for each row when (new.a > 0) execute function trig_note();
create trigger e7 before insert on tw for each statement when (new.a > 0) execute function trig_note();
create trigger e8 after update of a, nosuch on tw for each row execute function trig_note();
create trigger e9 after update of a, a on tw for each row execute function trig_note();
create trigger e10 before insert on tw for each row when ((select 1) = 1) execute function trig_note();
create trigger e11 before insert on pg_class for each row execute function trig_note();
create trigger e12 before insert on tw for each row execute function trig_note();
create trigger e12 before insert on tw for each row execute function trig_note();
create view tv as select * from tw;
create trigger e13 before insert on tv for each row execute function trig_note();
create trigger e14 instead of insert on tv for each statement execute function trig_note();
create sequence tseq;
create trigger e15 before insert on tseq for each row execute function trig_note();
create function sql_trig() returns trigger language sql as 'select 1';
select trig_note();
-- trigger function errors
create function trig_noret() returns trigger language plpgsql as $$ begin raise notice 'no return'; end $$;
create table tn (a int);
create trigger tn_br before insert on tn for each row execute function trig_noret();
insert into tn values (1);
drop trigger tn_br on tn;
create function trig_bad() returns trigger language plpgsql as $$ declare r record; begin select 1 as x into r; return r; end $$;
create trigger tn_bad before insert on tn for each row execute function trig_bad();
insert into tn values (1);
drop trigger tn_bad on tn;
create function trig_err() returns trigger language plpgsql as $$ begin raise exception 'nope: %', new.a; end $$;
create trigger tn_err after insert on tn for each row execute function trig_err();
insert into tn values (42);
select * from tn;
-- dependencies: a function with triggers, a table drop
drop function trig_err();
drop function trig_err() cascade;
drop table tn;
select count(*) from pg_trigger where tgname like 'tn_%';
-- TRUNCATE triggers
create table ttr (a int);
insert into ttr values (1);
create trigger ttr_b before truncate on ttr for each statement execute function trig_note();
create trigger ttr_a after truncate on ttr for each statement execute function trig_log();
truncate ttr;
select * from log;
truncate log;
-- COPY fires insert triggers
create table tc (a int, b text);
create trigger tc_br before insert on tc for each row execute function trig_mod();
create trigger tc_as after insert on tc for each statement execute function trig_note();
copy tc from stdin;
1	a
-5	skip
2	b
\.
select * from tc order by a;
-- INSTEAD OF triggers on a view
create table base (id int, v text);
insert into base values (1, 'a'), (2, 'b');
create view bv as select id, v from base;
create function bv_ins() returns trigger language plpgsql as $$
begin
  if tg_op = 'INSERT' then
    insert into base values (new.id, new.v || ' via view');
    return new;
  elsif tg_op = 'UPDATE' then
    update base set v = new.v where id = old.id;
    return new;
  else
    delete from base where id = old.id;
    return old;
  end if;
end $$;
create trigger bv_i instead of insert or update or delete on bv for each row execute function bv_ins();
insert into bv values (3, 'c');
insert into bv values (4, 'd') returning *;
update bv set v = 'B' where id = 2;
update bv set v = v || '?' returning id, v;
delete from bv where id = 1;
delete from bv where id > 2 returning *;
select * from base order by id;
copy bv from stdin;
9	copied
\.
select * from base order by id;
-- constraint triggers
create constraint trigger ct after insert on tt for each row execute function trig_note('ct');
select tgname, tgconstraint <> 0, tgdeferrable, tginitdeferred from pg_trigger where tgname = 'ct';
select conname, contype, condeferrable, condeferred, conrelid::regclass from pg_constraint where contype = 't';
insert into tt values (7, 'seven');
drop trigger ct on tt;
select count(*) from pg_constraint where contype = 't';
-- statement triggers fire with no rows; pg_trigger_depth
create function trig_depth() returns trigger language plpgsql as $$ begin raise notice 'depth %', pg_trigger_depth(); return null; end $$;
create trigger tt_depth after update on tt for each statement execute function trig_depth();
update tt set a = a where false;
select pg_trigger_depth();
drop table tt;
select count(*) from pg_trigger where tgrelid not in (select oid from pg_class);
