-- Foreign keys on partitioned tables (P1-143b): both sides, nested
-- partitions, ATTACH / CREATE ... PARTITION OF / DETACH, ENFORCED,
-- VALIDATE, actions, cross-partition updates, TRUNCATE, SET CONSTRAINTS.
create table fp (a int primary key, b text) partition by range (a);
create table fp1 partition of fp for values from (0) to (10) partition by range (a);
create table fp11 partition of fp1 for values from (0) to (5);
create table fp12 partition of fp1 for values from (5) to (10);
create table fp2 partition of fp for values from (10) to (20);
create table ff (x int, a int references fp on delete cascade on update cascade, c int)
  partition by list (x);
create table ff1 partition of ff for values in (1);
create table ff2 (c int, a int, x int);
alter table ff2 add constraint ff_a_fkey foreign key (a) references fp on delete cascade on update cascade;
alter table ff attach partition ff2 for values in (2);
create table ff3 (x int, a int, c int);
insert into ff3 values (3, 99, 0);
alter table ff attach partition ff3 for values in (3);
delete from ff3;
alter table ff attach partition ff3 for values in (3);
insert into fp values (1, 'one'), (6, 'six'), (11, 'eleven');
insert into ff values (1, 1, 0), (2, 6, 0), (3, 11, 0), (1, null, 0);
insert into ff values (1, 2, 0);
insert into ff2 values (0, 3, 2);
select c.conname, c.conrelid::regclass::text as rel, c.confrelid::regclass::text as frel,
       p.conname as parent, c.conislocal, c.coninhcount, c.connoinherit, c.convalidated,
       c.conindid::regclass::text as idx
  from pg_constraint c left join pg_constraint p on p.oid = c.conparentid
  where c.contype = 'f' order by 2, 1, 3;
select t.tgrelid::regclass::text as rel, regexp_replace(t.tgname, '\d+$', 'N') as tgname,
       t.tgfoid::regproc, t.tgtype, t.tgconstrrelid::regclass::text as other,
       c.conname, pt.tgrelid::regclass::text as parent_rel, t.tgdeferrable, t.tginitdeferred
  from pg_trigger t join pg_constraint c on c.oid = t.tgconstraint
  left join pg_trigger pt on pt.oid = t.tgparentid
  where t.tgisinternal order by 1, 6, 4, 3;
select pg_describe_object(classid, objid, objsubid) as obj,
       pg_describe_object(refclassid, refobjid, refobjsubid) as ref, deptype
  from pg_depend where classid = 'pg_constraint'::regclass and objid in
    (select oid from pg_constraint where contype = 'f') and deptype in ('i', 'P', 'S')
  order by 1, 2;
-- actions through the partitions
update fp set a = 2 where a = 1;
delete from fp where a = 6;
select tableoid::regclass, * from ff order by a nulls first, x;
-- moving the referenced row to another partition
update fp set a = 12 where a = 2;
select tableoid::regclass, * from ff order by a nulls first, x;
-- restrict / no action
create table fr (a int references fp on update restrict on delete restrict) partition by range (a);
create table fr1 partition of fr for values from (0) to (100);
insert into fr values (11);
delete from fp where a = 11;
update fp set a = 13 where a = 11;
update fp set b = 'x' where a = 11;
-- NOT ENFORCED, then ENFORCED again
alter table ff alter constraint ff_a_fkey not enforced;
select count(*) from pg_trigger t join pg_constraint c on c.oid = t.tgconstraint
  where c.conname like 'ff_a_fkey%';
insert into ff values (1, 77, 0);
alter table ff alter constraint ff_a_fkey enforced;
delete from ff where a = 77;
alter table ff alter constraint ff_a_fkey enforced;
select count(*) from pg_trigger t join pg_constraint c on c.oid = t.tgconstraint
  where c.conname like 'ff_a_fkey%';
-- NOT VALID, VALIDATE
create table fv (a int) partition by list (a);
create table fv1 partition of fv for values in (1, 2, 11);
insert into fv values (2);
alter table fv add foreign key (a) references fp not valid;
select conname, conrelid::regclass, convalidated from pg_constraint
  where conname like 'fv%fkey%' order by 2, 1;
alter table fv validate constraint fv_a_fkey;
delete from fv;
alter table fv validate constraint fv_a_fkey;
select conname, conrelid::regclass, convalidated from pg_constraint
  where conname like 'fv%fkey%' order by 2, 1;
-- ONLY, deferrable, SET CONSTRAINTS on the copies
alter table only fv add foreign key (a) references fp;
create table fd (a int references fp deferrable initially immediate);
begin;
set constraints fd_a_fkey deferred;
insert into fd values (15);
insert into fp values (15, 'fifteen');
commit;
begin;
set constraints fd_a_fkey deferred;
delete from fp where a = 15;
commit;
alter table fd alter constraint fd_a_fkey deferrable initially deferred;
select conname, condeferrable, condeferred from pg_constraint where conname like 'fd_a_fkey%' order by 1;
-- TRUNCATE through a partition's copy
truncate fp11;
truncate fp2;
truncate fp2 cascade;
-- DETACH: the referencing copy becomes standalone, the referenced one goes
insert into fp values (3, 'three'), (16, 'sixteen');
insert into ff values (2, 3, 1);
alter table ff detach partition ff2;
alter table fp detach partition fp2;
delete from fr;
delete from fd;
alter table fp detach partition fp2;
alter table fp1 detach partition fp12;
select c.conname, c.conrelid::regclass::text as rel, c.confrelid::regclass::text as frel,
       p.conname as parent, c.conislocal, c.coninhcount
  from pg_constraint c left join pg_constraint p on p.oid = c.conparentid
  where c.contype = 'f' order by 2, 1, 3;
insert into ff2 values (0, 4, 2);
delete from fp where a = 3;
select * from ff2 order by a;
-- dropping the constraint takes the copies along
alter table ff1 drop constraint ff_a_fkey;
alter table ff drop constraint ff_a_fkey;
select count(*) from pg_constraint where conname like 'ff_a_fkey%';
-- a partition referenced by its parent's foreign key can't be attached
create table fs (a int primary key, b int references fs) partition by range (a);
create table fs1 (a int primary key, b int);
alter table fs attach partition fs1 for values from (0) to (10);
insert into fs values (1, null), (2, 1);
delete from fs where a = 1;
-- rows the check sees, for stock on our folder
create table fz (a int primary key) partition by range (a);
create table fz1 partition of fz for values from (0) to (10);
create table fy (a int references fz) partition by range (a);
create table fy1 partition of fy for values from (0) to (10);
insert into fz values (1);
insert into fy values (1);
