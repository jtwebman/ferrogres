-- P2-4c: FOREIGN KEY constraints (CREATE TABLE, ALTER TABLE ADD/DROP/VALIDATE
-- CONSTRAINT), their pg_constraint/pg_trigger/pg_depend rows (through regclass
-- casts, so OIDs don't show), RI enforcement (MATCH SIMPLE/FULL, ON DELETE/UPDATE
-- actions), deferred checks and SET CONSTRAINTS.

create table pk (id int primary key, name text);
create table fk (a int references pk, b text);
select conname, contype, condeferrable, condeferred, conenforced, convalidated,
  conindid::regclass, confrelid::regclass, confupdtype, confdeltype, confmatchtype,
  conislocal, coninhcount, connoinherit, conkey, confkey, conpfeqop, conppeqop,
  conffeqop, confdelsetcols, conbin
  from pg_constraint where conrelid = 'fk'::regclass;
select tgrelid::regclass, regexp_replace(tgname, '\d+$', 'N') as tgname, tgfoid::regproc,
  tgtype, tgenabled, tgisinternal, tgconstrrelid::regclass, tgconstrindid::regclass,
  tgdeferrable, tginitdeferred, tgnargs, tgattr, tgargs, tgqual
  from pg_trigger t where tgconstraint = (select oid from pg_constraint where conname = 'fk_a_fkey')
  order by tgname, tgrelid::regclass::text;
select (select regexp_replace(tgname, '\d+$', 'N') from pg_trigger where oid = d.objid) is not null as trig,
  d.classid::regclass, d.objsubid, d.refclassid::regclass,
  case when d.refclassid = 'pg_class'::regclass then d.refobjid::regclass::text
       when d.refclassid = 'pg_constraint'::regclass then (select conname from pg_constraint where oid = d.refobjid)::text
       else d.refobjid::regproc::text end as ref,
  d.refobjsubid, d.deptype
  from pg_depend d
  where (d.classid = 'pg_constraint'::regclass and d.objid = (select oid from pg_constraint where conname = 'fk_a_fkey'))
     or (d.classid = 'pg_trigger'::regclass and d.objid in (select oid from pg_trigger where tgconstraint = (select oid from pg_constraint where conname = 'fk_a_fkey')))
  order by 1, 2, 4, 5, 6, 7;
select relname, relhastriggers from pg_class where oid in ('pk'::regclass, 'fk'::regclass) order by 1;
select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'fk'::regclass or confrelid = 'fk'::regclass order by 1, 2;
select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'pk'::regclass or confrelid = 'pk'::regclass order by 1, 2;
-- enforcement
insert into pk values (1, 'one'), (2, 'two'), (3, 'three');
insert into fk values (1, 'a'), (2, 'b'), (null, 'c');
insert into fk values (4, 'd');
update fk set a = 5 where a = 1;
update fk set b = 'aa' where a = 1;
update fk set a = 3 where a = 1;
select * from fk order by b;
delete from pk where id = 2;
update pk set id = 20 where id = 2;
update pk set name = 'TWO' where id = 2;
delete from pk where id = 1;
update pk set id = id;
select * from pk order by id;
-- copy
copy fk from stdin;
2	x
\N	y
\.
copy fk from stdin;
7	z
\.
-- multi-column, MATCH SIMPLE and FULL
create table pk2 (x int, y int, primary key (x, y));
insert into pk2 values (1, 1), (1, 2);
create table fk2 (x int, y int, foreign key (x, y) references pk2);
insert into fk2 values (1, 1), (1, null), (null, 5), (9, null);
insert into fk2 values (1, 3);
create table fk3 (x int, y int, constraint fk3_full foreign key (x, y) references pk2 match full);
insert into fk3 values (1, 1), (null, null);
insert into fk3 values (1, null);
insert into fk3 values (2, 2);
update fk3 set y = null where x = 1;
-- column list order, unique constraint
create table pk3 (a int, b int, c int unique, unique (b, a));
insert into pk3 values (1, 2, 3);
create table fk4 (p int, q int, foreign key (p, q) references pk3 (b, a), r int references pk3 (c));
insert into fk4 values (2, 1, 3);
insert into fk4 values (1, 2, 3);
insert into fk4 values (2, 1, 4);
select conname, conkey, confkey, conindid::regclass from pg_constraint
  where conrelid = 'fk4'::regclass order by conname;
-- definition errors
create table bad (a int references pk3);
create table bad (a int references pk3 (a));
create table bad (a int references pk (nosuch));
create table bad (nosuch int, foreign key (zz) references pk);
create table bad (a int, b int, foreign key (a, b) references pk);
create table bad (a int, foreign key (a) references pk (id, id));
create table bad (a text references pk);
create table bad (a int references nosuch);
create table bad (a int references pk_pkey);
create table bad (a int, foreign key (ctid) references pk);
create table bad (a int, foreign key (a) references pk on delete set null (b));
create table bad (a int references pk on update set null (a));
create table bad (a int references pk match partial);
create temp table tbad (a int references pk);
create table bad (a bigint references pk, b numeric references pk, c smallint references pk);
select conname, conpfeqop::regoper[], conppeqop::regoper[], conffeqop::regoper[] from pg_constraint
  where conrelid = 'bad'::regclass order by conname;
drop table bad;
-- names
create table fk5 (a int, b int, foreign key (a) references pk, foreign key (a) references pk,
  constraint named foreign key (b) references pk, foreign key (a, b) references pk2);
select conname from pg_constraint where conrelid = 'fk5'::regclass order by conname;
create table fk6 (a int constraint named references pk, b int constraint named references pk);
-- ON DELETE / ON UPDATE actions
create table act (id int primary key, d int default 0);
insert into act values (0), (1), (2), (3);
create table act_c (a int references act on delete cascade on update cascade, t text);
create table act_n (a int references act on delete set null on update set null, t text);
create table act_d (a int default 0 references act on delete set default on update set default, t text);
create table act_r (a int references act on delete restrict on update restrict, t text);
insert into act_c values (1, 'c1'), (2, 'c2'), (1, 'c1b');
insert into act_n values (1, 'n1'), (2, 'n2');
insert into act_d values (1, 'd1'), (2, 'd2');
insert into act_r values (3, 'r3');
delete from act where id = 1;
select * from act_c order by t;
select * from act_n order by t;
select * from act_d order by t;
update act set id = 12 where id = 2;
select * from act_c order by t;
select * from act_n order by t;
select * from act_d order by t;
delete from act where id = 3;
update act set id = 13 where id = 3;
delete from act where id = 0;
delete from act_d;
delete from act where id = 0;
select * from act order by id;
-- SET NULL / SET DEFAULT column lists
create table sp (a int, b int, primary key (a, b));
insert into sp values (1, 1), (1, 2);
create table sc (x int, a int, b int default 2, foreign key (a, b) references sp on delete set null (b));
insert into sc values (1, 1, 1);
delete from sp where b = 1;
select * from sc;
alter table sc drop constraint sc_a_b_fkey;
alter table sc add foreign key (a, b) references sp on delete set default (b, b);
select conname, confdelsetcols from pg_constraint where conrelid = 'sc'::regclass;
update sc set b = 2;
insert into sp values (1, 3);
insert into sc values (2, 1, 3);
delete from sp where b = 3;
select * from sc order by x;
-- cascades that fail
create table nn (id int primary key);
create table nn_c (a int not null references nn on delete set null);
insert into nn values (1);
insert into nn_c values (1);
delete from nn;
-- cascade chains and self reference
create table tree (id int primary key, parent int references tree on delete cascade);
insert into tree values (1, null), (2, 1), (3, 2), (4, 1), (5, null);
delete from tree where id = 1;
select * from tree order by id;
insert into tree values (6, 7);
insert into tree values (7, 7), (8, 7);
update tree set id = 9 where id = 7;
-- user triggers and RI triggers together
create table log (t text);
create function act_log() returns trigger language plpgsql as $$
begin insert into log values (tg_table_name || ' ' || tg_op || ' ' || coalesce(old.t, '-')); return null; end $$;
create trigger act_c_log after delete on act_c for each row execute function act_log();
insert into act values (20);
insert into act_c values (20, 'x20'), (20, 'y20');
delete from act where id = 20;
select * from log order by t;
-- ALTER TABLE ADD/VALIDATE/DROP
create table v (a int, b text);
insert into v values (1, 'ok'), (42, 'bad'), (null, 'null');
alter table v add constraint v_a_fkey foreign key (a) references pk;
alter table v add constraint v_a_fkey foreign key (a) references pk not valid;
select conname, convalidated from pg_constraint where conrelid = 'v'::regclass;
insert into v values (43, 'bad2');
update v set b = 'still bad' where a = 42;
alter table v validate constraint v_a_fkey;
delete from v where a > 40;
alter table v validate constraint v_a_fkey;
select conname, convalidated from pg_constraint where conrelid = 'v'::regclass;
alter table v add foreign key (a) references pk;
alter table v drop constraint v_a_fkey1;
alter table v add column c int references pk;
alter table v add column d int default 99 references pk;
alter table v drop constraint v_a_fkey;
select conname from pg_constraint where conrelid = 'v'::regclass order by 1;
select count(*) from pg_trigger where tgrelid in ('v'::regclass, 'pk'::regclass) and tgisinternal;
insert into v values (500, 'no check');
alter table v add constraint v_ne foreign key (a) references pk not enforced;
select conname, conenforced, convalidated from pg_constraint where conname = 'v_ne';
select count(*) from pg_trigger where tgconstraint = (select oid from pg_constraint where conname = 'v_ne');
-- dropping things the constraint depends on
create table dp (id int primary key);
create table dc (a int references dp);
drop table dp;
alter table dp drop constraint dp_pkey;
alter table dp drop column id;
begin;
alter table dp drop constraint dp_pkey cascade;
select conname from pg_constraint where conrelid = 'dc'::regclass;
rollback;
begin;
alter table dp drop column id cascade;
rollback;
drop table dp cascade;
select conname from pg_constraint where conrelid = 'dc'::regclass;
select count(*) from pg_trigger where tgrelid = 'dc'::regclass;
create table dp (id int primary key);
alter table dc add foreign key (a) references dp;
drop table dc;
select count(*) from pg_trigger where tgrelid = 'dp'::regclass;
create table dc (a int references dp);
alter table dc drop column a;
select count(*) from pg_constraint where conrelid = 'dc'::regclass;
drop table dc, dp;
-- deferred constraints
create table dpk (id int primary key);
create table dfk (a int references dpk deferrable initially deferred);
create table ifk (a int references dpk deferrable);
select conname, condeferrable, condeferred from pg_constraint where conrelid in ('dfk'::regclass, 'ifk'::regclass) order by 1;
select tgfoid::regproc, tgdeferrable, tginitdeferred from pg_trigger
  where tgconstraint = (select oid from pg_constraint where conname = 'dfk_a_fkey') order by 1;
insert into dfk values (1);
begin;
insert into dfk values (1);
insert into dpk values (1);
commit;
begin;
insert into dfk values (2);
commit;
select * from dfk;
begin;
insert into ifk values (2);
rollback;
begin;
set constraints ifk_a_fkey deferred;
insert into ifk values (2);
insert into dpk values (2);
commit;
begin;
set constraints all deferred;
insert into ifk values (3);
delete from ifk where a = 3;
commit;
begin;
insert into dfk values (5);
set constraints dfk_a_fkey immediate;
rollback;
begin;
set constraints all deferred;
delete from dpk where id = 1;
insert into dpk values (1);
commit;
begin;
delete from dpk where id = 1;
set constraints all immediate;
rollback;
begin;
set constraints nosuch deferred;
rollback;
begin;
set constraints pk_pkey deferred;
rollback;
begin;
set constraints pk_pkey immediate;
set constraints public.dfk_a_fkey immediate;
insert into dfk values (6);
rollback;
-- truncate
truncate pk;
truncate fk, pk;
select count(*) from pk;
begin;
truncate pk cascade;
select count(*) from fk;
rollback;
truncate only fk;
-- renames keep working
alter table pk rename column id to pid;
alter table pk rename to pkr;
insert into fk values (1, 'after rename');
insert into pkr values (1, 'one');
insert into fk values (1, 'after rename');
delete from pkr;
select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'fk'::regclass or confrelid = 'fk'::regclass order by 1, 2;
drop table pkr;
drop table pkr cascade;
select conrelid::regclass, conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'fk'::regclass or confrelid = 'fk'::regclass order by 1, 2;
-- pending deferred events block ALTER/DROP/TRUNCATE
create table ppk (id int primary key);
create table pfk (a int references ppk deferrable initially deferred);
begin;
insert into pfk values (1);
alter table pfk drop constraint pfk_a_fkey;
rollback;
begin;
delete from ppk;
insert into pfk values (1);
truncate pfk;
rollback;
begin;
insert into pfk values (1);
drop table pfk;
rollback;
-- cascaded rows checked against other constraints, after the statement
create table c1 (id int primary key);
create table c2 (id int primary key, r int references c1 on update cascade);
create table c3 (r int references c2 on update cascade on delete restrict, s int references c1);
insert into c1 values (1), (2);
insert into c2 values (10, 1), (20, 2);
insert into c3 values (10, 1), (20, 2);
update c1 set id = id + 100;
select * from c2 order by id;
update c2 set id = id + 1;
select * from c3 order by r;
delete from c2;
delete from c1 where id = 101;
-- check constraint on a cascaded update
create table k1 (id int primary key);
create table k2 (a int check (a < 5) references k1 on update cascade);
insert into k1 values (1);
insert into k2 values (1);
update k1 set id = 7;
-- user deferred constraint triggers
create function note() returns trigger language plpgsql as $$
begin raise notice 'deferred % on %', tg_op, tg_table_name; return null; end $$;
create constraint trigger ct after insert on ppk deferrable initially deferred
  for each row execute function note();
begin;
insert into ppk values (5);
select 'before commit';
commit;
begin;
insert into ppk values (6);
set constraints ct immediate;
select 'after set';
commit;
-- permissions: the checks run as the referenced table's owner
create role regress_fk_owner;
create table opk (id int primary key, x int);
insert into opk values (1, 1);
create table ofk (a int references opk);
alter table opk owner to regress_fk_owner;
insert into ofk values (1);
revoke select on opk from regress_fk_owner;
insert into ofk values (1);
grant select (id) on opk to regress_fk_owner;
insert into ofk values (1);
revoke update on opk from regress_fk_owner;
insert into ofk values (1);
grant update (x) on opk to regress_fk_owner;
insert into ofk values (1);
delete from opk;
drop table ofk, opk;
drop role regress_fk_owner;
