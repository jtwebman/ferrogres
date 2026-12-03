create extension if not exists amcheck;
select c.relname, bt_index_check(c.oid, true)
  from pg_class c where c.relkind = 'i' and c.relname like 'oc\_%' order by 1;
select c.relname, bt_index_parent_check(c.oid, true, true)
  from pg_class c where c.relkind = 'i' and c.relname like 'oc\_%' order by 1;
