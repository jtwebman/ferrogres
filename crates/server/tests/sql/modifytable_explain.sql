-- P1-272: ModifyTable target naming, per-target lines and MERGE's child row.

-- a DO ALSO rule on an auto-updatable view: NULL for the multi-row
-- DEFAULTs the view has no default for (rewriteValuesRTEToNulls)
create table mt_def (a int, b text default 'Table default', c text default 'Table default');
create view mt_def_v as select * from mt_def;
alter view mt_def_v alter b set default 'View default';
create rule mt_def_r as on insert to mt_def_v
  do also insert into mt_def values (new.a, new.b, new.c);
insert into mt_def_v values (1, default, default), (2, default, default);
insert into mt_def_v values (3);
select * from mt_def order by a, c nulls last;
drop table mt_def cascade;

-- a childless inheritance parent read by a rule action is named after
-- the target (stock scans its member entry)
create temp table mt_foo (f1 int, f2 text, f3 int, f4 bigint);
create temp table mt_fooc () inherits (mt_foo);
drop table mt_fooc;
insert into mt_foo values (4, 'x', 1, 2);
create rule mt_foo_del as on delete to mt_foo do instead
  update mt_foo set f2 = f2 || ' (deleted)', f3 = -1 where f1 = old.f1 returning *;
explain (verbose, costs off) delete from mt_foo where f1 = 4 returning old.*, new.*, *;
delete from mt_foo where f1 = 4 returning old.*, new.*, *;
drop table mt_foo;

-- every member excluded: the parent is the one target
create table mt_some (a int, b int);
create table mt_some_c () inherits (mt_some);
insert into mt_some_c values (1, 2);
explain (verbose, costs off) update mt_some set a = a + 1 where false;
explain (verbose, costs off) update mt_some set a = a + 1 where false returning b, a;
explain (costs on) update mt_some set a = a + 1 where a = 1 and a = 2;
update mt_some set a = a + 1 where false returning b, a;
delete from mt_some where false returning *;
create table mt_pt (a int, b char) partition by list (a);
create table mt_pt1 partition of mt_pt for values in (1);
create table mt_pt2 partition of mt_pt for values in (2);
insert into mt_pt values (1, 'a');
explain update mt_pt set a = 2 where false;
explain delete from mt_pt where false;
update mt_pt set a = 2 where false returning *;
update mt_pt set b = 'z' where a = 1 returning *;
drop table mt_some, mt_pt cascade;

-- an INSTEAD OF trigger view's target is the appended copy
create table mt_base (a int primary key, b text);
insert into mt_base values (1, 'one'), (2, 'two');
create view mt_v1 as select * from mt_base;
create function mt_v1_trig() returns trigger language plpgsql as
$$begin
  if tg_op = 'UPDATE' then
    update mt_base set a = new.a, b = new.b where a = old.a;
    return new;
  else
    delete from mt_base where a = old.a;
    return old;
  end if;
end$$;
create trigger mt_v1_t instead of update or delete on mt_v1
  for each row execute function mt_v1_trig();
create view mt_v2 as select * from mt_v1 where a < 10;
explain (costs off) update mt_v2 set a = 3 where a = 2;
explain (costs off) delete from mt_v2 where a = 2;
update mt_v2 set b = 'deux' where a = 2 returning *;
delete from mt_v2 where a = 1 returning *;
select * from mt_base;
drop table mt_base cascade;
drop function mt_v1_trig();

-- MERGE into a table reads the target row by its ctid
create table mt_tgt (tid int primary key, balance int, val text);
create table mt_src (sid int, delta int);
insert into mt_tgt values (1, 10, 'a'), (2, 20, 'b'), (3, 30, 'c');
insert into mt_src values (1, 1), (2, 2), (4, 4);
explain (verbose, costs off)
merge into mt_tgt t using mt_src s on t.tid = s.sid
  when matched and t.balance > 15 then update set balance = t.balance + s.delta
  when matched then delete
  when not matched then insert values (s.sid, s.delta, 'new');
merge into mt_tgt t using mt_src s on t.tid = s.sid
  when matched and t.balance > 15 then update set balance = t.balance + s.delta
  when matched then delete
  when not matched then insert values (s.sid, s.delta, 'new')
  returning merge_action(), old.*, new.*, t.*;
select * from mt_tgt order by tid;
create table mt_ptgt (tid int primary key, val text) partition by list (tid);
create table mt_ptgtp partition of mt_ptgt default;
explain (verbose, costs off)
merge into mt_ptgt t using mt_src s on t.tid = s.sid
  when not matched then insert values (s.sid);
merge into mt_ptgt t using mt_src s on t.tid = s.sid
  when not matched then insert values (s.sid, 'x');
merge into mt_ptgt t using mt_src s on t.tid = s.sid
  when matched then update set val = t.val || s.delta returning t.*;
explain (verbose, costs off)
merge into mt_ptgt t using mt_src s on t.tid = s.sid
  when matched then delete;
drop table mt_tgt, mt_src, mt_ptgt;
