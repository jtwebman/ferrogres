-- P1-89a: foreign key integrity audit (single-session cases): each
-- section in its own schema.

create schema s1;
set search_path = s1;
-- MATCH FULL / SIMPLE with partial nulls
create table mp (a int, b int, primary key (a, b));
insert into mp values (1, 1);
create table mf (a int, b int, foreign key (a, b) references mp match full on delete cascade);
create table ms (a int, b int, foreign key (a, b) references mp match simple on update cascade);
insert into mf values (1, null);
insert into mf values (null, null);
insert into mf values (1, 1);
insert into ms values (1, null), (2, null), (null, null), (1, 1);
insert into ms values (2, 2);
update mf set b = null where a = 1;
update ms set b = 5 where a = 2;
update mp set b = 2;
select * from ms order by 1, 2;
delete from mp;
select * from mf;
-- self-referencing
create table tree (id int primary key, parent int references tree on delete cascade);
insert into tree values (1, null), (2, 1), (3, 2), (4, 3);
insert into tree values (5, 5);
insert into tree values (6, 7), (7, 6);
insert into tree values (8, 9);
update tree set id = 10 where id = 4;
update tree set id = 20 where id = 2;
delete from tree where id = 1;
select * from tree order by 1;
create table tree2 (id int primary key, parent int references tree2 on update cascade);
insert into tree2 values (1, null), (2, 1), (3, 2);
update tree2 set id = id + 10;
select * from tree2 order by 1;
create table tree3 (id int primary key, parent int references tree3 on delete set null);
insert into tree3 values (1, 1), (2, 1);
delete from tree3 where id = 1;
select * from tree3;
-- deferred with savepoints
create table dp (id int primary key);
create table dc (id int references dp deferrable initially deferred);
insert into dp values (1);
begin;
insert into dc values (2);
savepoint s1;
insert into dc values (3);
rollback to s1;
insert into dp values (2);
commit;
begin;
savepoint s1;
insert into dc values (4);
rollback to s1;
commit;
begin;
insert into dc values (5);
savepoint s1;
insert into dp values (5);
release s1;
commit;
begin;
insert into dc values (6);
savepoint s1;
insert into dp values (6);
rollback to s1;
commit;
begin;
savepoint a;
insert into dc values (7);
savepoint b;
insert into dp values (7);
rollback to a;
commit;
begin;
insert into dc values (8);
set constraints all immediate;
rollback;
begin;
insert into dc values (8);
savepoint s;
set constraints all immediate;
rollback to s;
set constraints dc_id_fkey immediate;
rollback;
begin;
savepoint s;
set constraints all immediate;
rollback to s;
insert into dc values (9);
insert into dp values (9);
commit;
begin;
delete from dp where id = 1;
insert into dp values (1);
commit;
begin;
delete from dp where id = 1;
commit;
select * from dc order by 1;
select * from dp order by 1;
-- deferred NO ACTION on the pk side with re-insert
create table dp2 (id int primary key);
create table dc2 (id int references dp2 deferrable initially deferred);
insert into dp2 values (1);
insert into dc2 values (1);
begin;
delete from dp2;
savepoint s;
insert into dp2 values (1);
rollback to s;
commit;
begin;
update dp2 set id = 2;
update dp2 set id = 1;
commit;
-- restrict is never deferred
create table dc3 (id int references dp2 on delete restrict deferrable initially deferred);
insert into dc3 values (1);
begin;
delete from dp2;
insert into dp2 values (1);
commit;
-- truncate
create table tp (id int primary key);
create table tc (id int references tp);
insert into tp values (1);
insert into tc values (1);
truncate tp;
truncate tp, tc;
insert into tp values (1);
insert into tc values (1);
truncate tp cascade;
select count(*) from tc;
-- session_replication_role
insert into tp values (1);
set session_replication_role = replica;
insert into tc values (99);
delete from tp;
reset session_replication_role;
select * from tc;
select * from tp;
delete from tc;
-- NOT ENFORCED / ENFORCED
create table ep (id int primary key);
create table ec (id int references ep not enforced);
insert into ec values (1);
alter table ec alter constraint ec_id_fkey enforced;
delete from ec;
alter table ec alter constraint ec_id_fkey enforced;
insert into ec values (1);
alter table ec alter constraint ec_id_fkey not enforced;
insert into ec values (2);
select conname, conenforced, convalidated from pg_constraint where conrelid = 'ec'::regclass;
alter table ec alter constraint ec_id_fkey enforced;
delete from ec;
insert into ep values (3);
alter table ec alter constraint ec_id_fkey enforced;
select conname, conenforced, convalidated from pg_constraint where conrelid = 'ec'::regclass;
select tgfoid::regproc, tgenabled from pg_trigger where tgconstraint = (select oid from pg_constraint where conname = 'ec_id_fkey') order by 1;
insert into ec values (4);
alter table ec add constraint ec2 foreign key (id) references ep not enforced not valid;
alter table ec add constraint ec3 foreign key (id) references ep not valid not enforced;
alter table ec validate constraint ec3;
-- NOT VALID then VALIDATE
create table vp (id int primary key);
create table vc (id int);
insert into vc values (1);
alter table vc add constraint vfk foreign key (id) references vp not valid;
insert into vc values (2);
alter table vc validate constraint vfk;
insert into vp values (1);
alter table vc validate constraint vfk;
select convalidated from pg_constraint where conname = 'vfk';
-- ALTER COLUMN TYPE
create table atp (id int primary key);
create table atc (id int references atp);
insert into atp values (1);
insert into atc values (1);
alter table atc alter column id type bigint;
alter table atp alter column id type bigint;
insert into atc values (2);
alter table atc alter column id type text;
alter table atc alter column id type numeric;
insert into atc values (2);
select conname, pg_get_constraintdef(oid) from pg_constraint where conrelid = 'atc'::regclass;
alter table atp alter column id type int;
insert into atc values (3);
delete from atp;
-- DROP the index an FK depends on
create table up (id int, constraint up_u unique (id));
create unique index up_ix on up (id);
create table uc (id int references up (id));
drop index up_ix;
alter table up drop constraint up_u;
alter table up drop constraint up_u cascade;
select conname from pg_constraint where conrelid = 'uc'::regclass;
create table up2 (id int);
create unique index up2_ix on up2 (id);
create table uc2 (id int references up2 (id));
drop index up2_ix;
insert into up2 values (1);
insert into uc2 values (1);
insert into uc2 values (2);
create unique index up2_partial on up2 (id) where id > 0;
create table uc3 (id int references up2 (id));
drop index up2_ix cascade;
insert into uc2 values (2);

create schema s2;
set search_path = s2;
-- referenced side partitioned
create table pp (id int primary key) partition by range (id);
create table pp1 partition of pp for values from (0) to (10);
create table pp2 partition of pp for values from (10) to (20);
insert into pp values (1), (11);
create table pc (id int references pp on delete cascade);
insert into pc values (1), (11);
insert into pc values (21);
-- detach a referenced partition with referencing rows
alter table pp detach partition pp2;
delete from pc where id = 11;
alter table pp detach partition pp2;
insert into pc values (11);
-- attach back: no validation needed on the pk side
alter table pp attach partition pp2 for values from (10) to (20);
insert into pc values (11);
-- drop of a referenced partition
drop table pp2;
alter table pp detach partition pp2;
drop table pp2;
-- truncate partition
truncate pp1;
truncate pp1 cascade;
select * from pc;
-- update moves pk row across partitions
insert into pp values (2);
create table pp3 partition of pp for values from (20) to (30);
insert into pc values (2);
update pp set id = 22 where id = 2;
select * from pc;
-- referencing side partitioned
create table rp (id int primary key);
insert into rp values (1), (2), (3);
create table rc (id int, k int) partition by list (k);
create table rc1 partition of rc for values in (1);
alter table rc add foreign key (id) references rp on delete set null;
insert into rc values (1, 1), (4, 1);
create table rc2 (id int, k int);
insert into rc2 values (5, 2);
alter table rc attach partition rc2 for values in (2);
update rc2 set id = 2;
alter table rc attach partition rc2 for values in (2);
insert into rc values (9, 2);
delete from rp where id = 2;
select * from rc order by k;
-- detach keeps the constraint on the partition
alter table rc detach partition rc2;
select conname, conparentid <> 0 as has_parent from pg_constraint where conrelid = 'rc2'::regclass;
insert into rc2 values (9, 2);
alter table rc2 drop constraint rc_id_fkey;
-- partition with its own fk already (merging)
create table rc3 (id int references rp, k int);
alter table rc attach partition rc3 for values in (3);
select conname, conparentid <> 0 from pg_constraint where conrelid = 'rc3'::regclass order by 1;
-- both sides partitioned
create table bp (id int primary key) partition by hash (id);
create table bp0 partition of bp for values with (modulus 2, remainder 0);
create table bp1 partition of bp for values with (modulus 2, remainder 1);
create table bc (id int references bp on delete cascade on update cascade, k int) partition by range (k);
create table bc1 partition of bc for values from (0) to (100);
insert into bp select generate_series(1, 6);
insert into bc select g, g from generate_series(1, 6) g;
insert into bc values (7, 7);
update bp set id = id + 100 where id <= 2;
delete from bp where id = 3;
select * from bc order by k;
create table bc2 partition of bc for values from (100) to (200);
insert into bc values (4, 150), (8, 150);
select * from bc order by k;
-- detach a referencing partition, then drop the referenced
alter table bc detach partition bc2;
delete from bp where id = 4;
select * from bc2;
select * from bc;
-- self-referencing partitioned
create table sp (id int primary key, parent int references sp) partition by range (id);
create table sp1 partition of sp for values from (0) to (100);
insert into sp values (1, null), (2, 1);
insert into sp values (3, 4);
delete from sp where id = 1;

create schema s3;
set search_path = s3;
-- moving a referenced row to another partition
create table pp (id int primary key, v int) partition by range (id);
create table pp1 partition of pp for values from (0) to (10);
create table pp2 partition of pp for values from (10) to (20);
insert into pp values (1, 1), (2, 2), (3, 3), (4, 4);
create table cdel (id int references pp on delete cascade);
create table cupd (id int references pp on delete cascade on update cascade);
create table cnul (id int references pp on delete cascade on update set null);
insert into cdel values (1);
update pp set id = 11 where id = 1;
select * from cdel;
insert into cupd values (2);
update pp set id = 12 where id = 2;
select * from cupd;
insert into cnul values (3);
update pp set id = 13 where id = 3;
select * from cnul;
-- moving the referencing row
create table pc (id int references pp, k int) partition by list (k);
create table pc1 partition of pc for values in (1);
create table pc2 partition of pc for values in (2);
insert into pc values (4, 1);
update pc set k = 2, id = 99;
update pc set k = 2, id = 12;
select * from pc;
-- insert directly into a referencing partition
insert into pc1 values (98, 1);
-- ON CONFLICT DO UPDATE changing the FK
create table oc (k int primary key, id int references pp);
insert into oc values (1, 4);
insert into oc values (1, 4) on conflict (k) do update set id = 97;
insert into oc values (1, 4) on conflict (k) do update set id = 12;
select * from oc;
-- MERGE
merge into oc using (values (1, 96), (2, 4)) s(k, id) on oc.k = s.k
  when matched then update set id = s.id when not matched then insert values (s.k, s.id);
merge into oc using (values (1, 4), (2, 95)) s(k, id) on oc.k = s.k
  when matched then update set id = s.id when not matched then insert values (s.k, s.id);
merge into oc using (values (1, 4), (2, 4)) s(k, id) on oc.k = s.k
  when matched then update set id = s.id when not matched then insert values (s.k, s.id);
select * from oc order by k;
-- COPY
copy oc from stdin;
3	94
\.
-- writable CTEs
with d as (delete from pp where id = 4 returning id) insert into oc select 10, id from d;
with d as (delete from pp where id = 12 returning id) select * from d;
with i as (insert into pp values (5, 5) returning id) insert into oc select 11, id from i;
select * from oc order by k;
-- view over the child
create view ocv as select * from oc;
insert into ocv values (20, 93);
update ocv set id = 93 where k = 11;
-- rule rewriting a delete of the parent
create table rp (id int primary key);
create table rc (id int references rp);
insert into rp values (1);
insert into rc values (1);
create rule r as on delete to rp do instead nothing;
delete from rp;
drop rule r on rp;
delete from rp;
-- DISABLE TRIGGER ALL skips RI (superuser)
alter table rc disable trigger all;
insert into rc values (2);
alter table rc enable trigger all;
select * from rc;
-- multi-level cascade with set default
create table l0 (id int primary key);
create table l1 (id int primary key, p int default 0 references l0 on delete set default);
create table l2 (id int references l1 on update cascade on delete cascade);
insert into l0 values (0), (1);
insert into l1 values (10, 1), (11, 1);
insert into l2 values (10), (11);
delete from l0 where id = 1;
select * from l1 order by 1;
delete from l0;
update l1 set id = id + 100;
select * from l2 order by 1;
-- type-mismatched keys
create table np (id numeric primary key);
create table nc (id int references np on update cascade);
insert into np values (1);
insert into nc values (1);
update np set id = 1.0;
update np set id = 1.5;
select * from nc;
update np set id = 2;
select * from nc;
create table tp (id text primary key);
create table tc (id varchar(3) references tp on update cascade);
insert into tp values ('ab');
insert into tc values ('ab');
update tp set id = 'abcd';
update tp set id = 'abc';
select * from tc;
-- MATCH FULL with ON UPDATE SET NULL on one column (SET NULL col list)
create table mp (a int, b int, primary key (a, b));
create table mc (a int, b int, foreign key (a, b) references mp match full on delete set null (b));
create table mc2 (a int, b int, foreign key (a, b) references mp on delete set null (b));
insert into mp values (1, 1);
insert into mc2 values (1, 1);
delete from mp;
select * from mc2;

create schema s4;
set search_path = s4;
create table dp (id int primary key);
create table dc (id int references dp on delete cascade deferrable initially deferred, n int);
create table dn (id int references dp deferrable initially deferred, n int);
insert into dp values (1), (2);
-- deferred check of a row changed later in the transaction
begin;
insert into dn values (9, 1);
update dn set id = 1 where n = 1;
commit;
begin;
insert into dn values (9, 2);
delete from dn where n = 2;
commit;
begin;
insert into dn values (1, 3);
update dn set id = 9 where n = 3;
update dn set id = 2 where n = 3;
commit;
begin;
insert into dn values (1, 4);
update dn set id = 9 where n = 4;
commit;
select * from dn order by n;
-- exception blocks drop the deferred events of their subtransaction
do $$
begin
  insert into dn values (1, 10);
  begin
    insert into dn values (9, 11);
    raise exception 'x';
  exception when others then null;
  end;
end $$;
do $$
begin
  begin
    insert into dn values (9, 12);
  exception when others then null;
  end;
end $$;
do $$
begin
  begin
    set constraints all immediate;
    insert into dn values (9, 13);
  exception when foreign_key_violation then raise notice 'caught';
  end;
  insert into dn values (9, 14);
end $$;
select * from dn order by n;
-- SET CONSTRAINTS IMMEDIATE inside a block fires pending checks
begin;
insert into dn values (9, 20);
savepoint s;
set constraints dn_id_fkey immediate;
rollback to s;
delete from dn where n = 20;
set constraints all immediate;
commit;
begin;
insert into dn values (9, 21);
do $$ begin set constraints all immediate; exception when others then raise notice 'caught %', sqlerrm; end $$;
delete from dn where n = 21;
commit;
-- deferred cascade (actions are deferrable too in stock: they're NOT deferred)
begin;
insert into dc values (1, 1);
delete from dp where id = 1;
select * from dc;
commit;
-- deferred NO ACTION on pk side: parent deleted then re-inserted
insert into dp values (1);
insert into dn values (1, 30);
begin;
delete from dp where id = 1;
insert into dp values (1);
commit;
begin;
update dp set id = 3 where id = 1;
update dp set id = 1 where id = 3;
commit;
begin;
delete from dp where id = 1;
savepoint s;
insert into dp values (1);
release s;
commit;
begin;
delete from dp where id = 1;
commit;
select * from dn order by n;
-- SET CONSTRAINTS outside a transaction block
set constraints all deferred;
set constraints all immediate;
-- not deferrable constraint named in SET CONSTRAINTS
create table ndc (id int references dp);
begin;
set constraints ndc_id_fkey deferred;
rollback;
-- event queued then constraint dropped
begin;
insert into dn values (9, 40);
alter table dn drop constraint dn_id_fkey;
commit;
select * from dn order by n;
-- truncate the referencing table with pending events
alter table dn add foreign key (id) references dp deferrable initially deferred;
delete from dn where id = 9;
alter table dn add foreign key (id) references dp deferrable initially deferred;
begin;
insert into dn values (9, 50);
truncate dn;
commit;
begin;
delete from dp where id = 2;
truncate dn;
rollback;
-- self-referential deferred
create table sr (id int primary key, p int references sr deferrable initially deferred);
begin;
insert into sr values (1, 2);
insert into sr values (2, 1);
commit;
begin;
delete from sr where id = 1;
commit;
begin;
update sr set id = 3 where id = 1;
update sr set p = 3 where id = 2;
commit;
select * from sr order by 1;

create schema s6;
set search_path = s6;
-- RLS on the referencing table must not hide rows from RI actions
create role fk_u;
create table pk (id int primary key);
create table cc (id int references pk on delete cascade on update cascade, who text);
create table cn (id int references pk, who text);
create table cs (id int references pk on delete set null, who text);
insert into pk values (1), (2), (3), (4);
insert into cc values (1, 'x'), (2, 'y');
insert into cn values (3, 'x');
insert into cs values (4, 'x');
alter table cc enable row level security;
alter table cc force row level security;
alter table cn enable row level security;
alter table cn force row level security;
alter table cs enable row level security;
alter table cs force row level security;
create policy p on cc using (who = 'nobody');
create policy p on cn using (who = 'nobody');
create policy p on cs using (who = 'nobody');
select count(*) from cc;
delete from pk where id = 1;
update pk set id = 12 where id = 2;
delete from pk where id = 3;
delete from pk where id = 4;
alter table cc no force row level security;
alter table cn no force row level security;
alter table cs no force row level security;
table cc;
table cn;
table cs;
-- RLS on the referenced table must not hide parents from the check
alter table pk enable row level security;
alter table pk force row level security;
create policy p on pk using (false);
insert into cn values (12, 'z');
insert into cn values (99, 'z');
alter table pk no force row level security;
alter table pk disable row level security;
-- non-owner deletes parent: actions run as the child's owner
grant select, delete, update on pk to fk_u;
insert into pk values (5), (6);
insert into cc values (5, 'n');
insert into cn values (6, 'n');
set role fk_u;
delete from pk where id = 5;
delete from pk where id = 6;
reset role;
table cc;
-- non-owner inserts child without rights on parent
grant insert, select on cn to fk_u;
set role fk_u;
insert into cn values (12, 'q');
insert into cn values (98, 'q');
reset role;
-- child owner lacks rights on parent's referenced cols
create role fk_o;
create table co (id int);
alter table co owner to fk_o;
grant references on pk to fk_o;
set role fk_o;
alter table co add foreign key (id) references pk;
insert into co values (12);
reset role;
revoke references on pk from fk_o;
insert into co values (12);
delete from co;
drop table co;
drop owned by fk_o;
drop role fk_o;
drop owned by fk_u;
drop role fk_u;

create schema s7;
set search_path = s7;
create table pk (id int primary key);
create table na (id int references pk);
create table re (id int references pk on update restrict);
insert into pk values (1), (2), (3), (4);
insert into na values (1), (2);
insert into re values (3), (4);
-- swapping keys in one statement
update pk set id = case id when 1 then 2 when 2 then 1 else id end where id in (1, 2);
update pk set id = case id when 3 then 4 when 4 then 3 else id end where id in (3, 4);
update pk set id = id;
-- user triggers on the referencing side
create function skip() returns trigger language plpgsql as $$ begin return null; end $$;
create function bump() returns trigger language plpgsql as $$ begin new.id := new.id + 100; return new; end $$;
create table cc (id int references pk on delete cascade on update cascade);
insert into cc values (1), (2);
create trigger t before delete on cc for each row when (old.id = 1) execute function skip();
delete from pk where id = 1;
table cc;
drop trigger t on cc;
create trigger t before update on cc for each row execute function bump();
update pk set id = 20 where id = 2;
drop trigger t on cc;
create trigger t before insert on cc for each row execute function bump();
insert into cc values (1);
insert into pk values (101);
insert into cc values (1);
table cc;
drop trigger t on cc;
-- deferrable unique as referenced key
create table dpk (id int unique deferrable);
create table dfk (id int references dpk (id));
-- domain-typed keys
create domain posint as int check (value > 0);
create table dom_p (id posint primary key);
create table dom_c (id int references dom_p on update cascade);
insert into dom_p values (1);
insert into dom_c values (1);
update dom_p set id = 2;
table dom_c;
-- stored generated column as fk
create table gp (id int primary key);
insert into gp values (2), (4);
create table gc (a int, b int generated always as (a * 2) stored references gp);
insert into gc (a) values (1);
insert into gc (a) values (3);
create table gc2 (a int, b int generated always as (a * 2) stored references gp on update cascade);
create table gc3 (a int, b int generated always as (a * 2) stored references gp on delete set null);
-- MERGE delete on the parent
create table mp (id int primary key);
create table mc (id int references mp on delete cascade);
insert into mp values (1), (2);
insert into mc values (1), (2);
merge into mp using (values (1)) s(id) on mp.id = s.id when matched then delete;
table mc;
-- array/other operator classes: FK int -> bigint parent
create table bp (id bigint primary key);
create table bc (id int references bp on update cascade);
insert into bp values (5000000000), (1);
insert into bc values (1);
update bp set id = 5000000001 where id = 1;
table bc;
update bp set id = 7 where id = 1;
-- dropping the referencing column or the referenced key column
create table xp (id int primary key, x int);
create table xc (id int references xp, y int);
alter table xc drop column id;
alter table xp drop column id;
alter table xp drop column id cascade;

create schema s8;
set search_path = s8;
create table dp (id int primary key);
create table dn (id int references dp deferrable initially immediate, n int);
create table log (s text);
insert into dp values (1);
create procedure p1() language plpgsql as $$
begin
  set constraints all deferred;
  insert into dn values (9, 1);
  rollback;
  begin
    insert into dn values (9, 2);
  exception when foreign_key_violation then insert into log values ('immediate');
  end;
  commit;
end $$;
call p1();
table log;
create procedure p2() language plpgsql as $$
begin
  set constraints all deferred;
  insert into dn values (9, 1);
  commit;
end $$;
call p2();
table dn;
create procedure p3() language plpgsql as $$
begin
  set constraints all deferred;
  insert into dn values (1, 3);
  delete from dn where n = 3;
  delete from dp;
  rollback;
  insert into dn values (1, 4);
  commit;
  set constraints all deferred;
  delete from dp;
end $$;
call p3();
table dn;
table dp;

create schema s9;
set search_path = s9;
create table dp (id int primary key);
create table dn (id int references dp deferrable initially deferred, n int);
create index dn_n on dn (n);
insert into dp values (1);
insert into dn select 1, g from generate_series(1, 5) g;
delete from dn where n < 5;
-- rewrites with pending deferred events
begin;
insert into dn values (9, 9);
cluster dn using dn_n;
commit;
begin;
insert into dn values (9, 9);
alter table dn alter column n type bigint;
commit;
begin;
insert into dn values (9, 9);
alter table dn set unlogged;
commit;
begin;
insert into dn values (9, 9);
alter table dn set access method heap;
commit;
begin;
insert into dn values (9, 9);
alter table dn add column z int default random();
commit;
begin;
insert into dn values (9, 9);
reindex table dn;
commit;
begin;
insert into dn values (9, 9);
lock table dn;
commit;
begin;
insert into dn values (9, 9);
cluster dn;
commit;
begin;
delete from dp;
cluster dp using dp_pkey;
commit;
table dn;
-- logged/unlogged/temp mixes
create unlogged table up (id int primary key);
create table lc (id int references up);
create unlogged table uc (id int references dp);
alter table dp set unlogged;
alter table uc set logged;
create temp table tc (id int references dp);
create table pc2 (id int references tc);
create temp table tp (id int primary key);
create temp table tc2 (id int references tp);
-- ONLY on partitioned
create table pp (id int primary key) partition by list (id);
create table pf (id int) partition by list (id);
alter table only pf add foreign key (id) references pp;
alter table pf add foreign key (id) references only pp;

create schema s10;
set search_path = s10;
create table dp (id int primary key);
create table dn (id int references dp deferrable initially deferred, n int);
create table im (id int references dp, n int);
insert into dp values (1);
begin;
insert into dn values (9, 1);
update dn set n = 2;
commit;
begin;
insert into dn values (1, 1);
update dn set n = 2;
commit;
begin;
insert into dn values (9, 1);
update dn set n = 2;
update dn set n = 3;
delete from dn where n = 3;
commit;
table dn;
-- a user AFTER trigger that updates the new row first
create function touch() returns trigger language plpgsql as $$
begin update im set n = n + 1 where n = new.n; return null; end $$;
create trigger a after insert on im for each row execute function touch();
insert into im values (9, 1);
insert into im values (1, 1);
table im;
create function rekey() returns trigger language plpgsql as $$
begin update im set id = 9 where n = new.n; return null; end $$;
drop trigger a on im;
create trigger a after insert on im for each row execute function rekey();
insert into im values (1, 5);
table im;
-- a user trigger deleting the parent row in the same statement
drop trigger a on im;
create function zap() returns trigger language plpgsql as $$
begin delete from dp where id = new.id; return null; end $$;
create trigger a after insert on im for each row execute function zap();
insert into dp values (2);
insert into im values (2, 1);
table dp;

create schema s11;
set search_path = s11;
-- FK-side key changes compare with the FK = FK operator
create table np (id numeric primary key);
create table nc (id numeric references np, n int);
insert into np values (1);
set session_replication_role = replica;
insert into nc values (2.0, 1), (1.0, 2), (null, 3);
reset session_replication_role;
update nc set id = 2.00 where n = 1;
update nc set id = 2.0 where n = 1;
update nc set n = 10 where n = 1;
update nc set id = 1.00 where n = 2;
update nc set id = 1 where n = 3;
update nc set id = null where n = 3;
create table tp (id text primary key);
create table tc (id varchar(5) references tp, n int);
insert into tp values ('a');
set session_replication_role = replica;
insert into tc values ('zz', 1);
reset session_replication_role;
update tc set id = 'zz';
update tc set id = 'zz '::varchar;
create table fp (a int, b float8, primary key (a, b));
create table fc (a int, b float8, foreign key (a, b) references fp match full);
set session_replication_role = replica;
insert into fc values (1, 0);
reset session_replication_role;
update fc set b = '-0';
update fc set b = 1;
table nc;
table tc;

reset search_path;
