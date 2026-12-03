-- Run after constraint_gaps.sql, by stock on stock's folder and on ours.
select conrelid::regclass::text as rel, conname, contype, conkey, coninhcount, conislocal,
       connoinherit, convalidated, conexclop::regoper[], conindid::regclass
  from pg_constraint
  where conrelid::regclass::text ~ '^(nn|pk|ih|ex)' order by 1, 2;
select attrelid::regclass::text as rel, attname, attnotnull from pg_attribute
  where attrelid::regclass::text ~ '^(nn|pk|ih|ex)' and attnum > 0 order by 1, 2;
insert into ex1 values (2, 99, 'q');
insert into ex1 values (98, 10, 'x');
insert into pk1c values (null);
insert into nn5c values (null);
create extension if not exists amcheck;
select count(*) as checked from pg_index
  where indrelid::regclass::text ~ '^(pk[0-9]|ex[0-9])' and bt_index_check(indexrelid, true)::text = '';
\d+ ex1
\d+ pk1c
\d+ nn5c
insert into nnv5 values (null);
\d+ nnv5
begin;
insert into exd2 values (1, 'q');
update exd2 set t = 'qq' where t = 'q';
commit;
insert into exd3 values (1, 5);
select count(*) as recheck_triggers from pg_trigger where tgfoid = 'unique_key_recheck'::regproc and tgrelid::regclass::text like 'exd%';
