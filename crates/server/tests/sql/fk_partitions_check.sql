-- Run after fk_partitions.sql, by stock on stock's folder and on ours.
select c.conname, c.conrelid::regclass::text as rel, c.confrelid::regclass::text as frel,
       p.conname as parent, c.conislocal, c.coninhcount, c.connoinherit, c.convalidated,
       c.conenforced, c.condeferrable, c.condeferred, c.conkey, c.confkey,
       c.conindid::regclass::text as idx
  from pg_constraint c left join pg_constraint p on p.oid = c.conparentid
  where c.contype = 'f' order by 2, 1, 3;
select t.tgrelid::regclass::text as rel, regexp_replace(t.tgname, '\d+$', 'N') as tgname,
       t.tgfoid::regproc, t.tgtype, t.tgconstrrelid::regclass::text as other,
       c.conname, pt.tgrelid::regclass::text as parent_rel, t.tgdeferrable, t.tginitdeferred,
       t.tgconstrindid::regclass::text as idx
  from pg_trigger t join pg_constraint c on c.oid = t.tgconstraint
  left join pg_trigger pt on pt.oid = t.tgparentid
  where t.tgisinternal order by 1, 6, 4, 3;
select count(*) as fk_deps from pg_depend
  where classid = 'pg_constraint'::regclass and deptype in ('i', 'P', 'S')
    and objid in (select oid from pg_constraint where contype = 'f');
-- enforced the same way
insert into fy values (2);
insert into fy1 values (3);
delete from fz where a = 1;
update fz set a = 5 where a = 1;
insert into fz values (2);
insert into fy values (2);
delete from fy where a = 2;
delete from fz where a = 2;
select tableoid::regclass, * from fy order by 2;
\d+ fy
\d+ fz1
