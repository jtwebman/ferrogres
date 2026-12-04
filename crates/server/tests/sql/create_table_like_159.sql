create table ctlt1 (a text check (length(a) > 2) not null, b text constraint cc check (length(b) > 100));
comment on constraint ctlt1_a_check on ctlt1 is 't1_a_check';
create table ctlt1_inh (like ctlt1 including constraints including comments) inherits (ctlt1);
\d+ ctlt1_inh
select description from pg_description, pg_constraint c where classoid = 'pg_constraint'::regclass and objoid = c.oid and c.conrelid = 'ctlt1_inh'::regclass;
create table noinh_src (a int constraint noinh_a_check check (a > 0) no inherit, b int not null, c int not null no inherit);
create table noinh_copy (like noinh_src including all);
\d+ noinh_copy
create table noinh_p (like noinh_src including all) partition by list (a);
alter table noinh_src alter column c drop not null;
create table noinh_p (like noinh_src including all) partition by list (a);
alter table noinh_src drop constraint noinh_a_check;
create table noinh_p (like noinh_src including all) partition by list (a);
create foreign data wrapper ctl_dummy;
create server ctl_s0 foreign data wrapper ctl_dummy;
create table ctl_table (a int primary key, b varchar compression pglz, c int generated always as (a * 2) stored);
create foreign table ctl_ft (like ctl_table including all) server ctl_s0;
\d+ ctl_ft
select attname, attcompression from pg_attribute where attrelid = 'ctl_ft'::regclass and attnum > 0 order by attnum;
create table utrtest (a int, b text) partition by list (a);
create table utr1 (a int check (a in (1)), q text, b text);
create table utr2 (a int check (a in (2)), b text);
alter table utr1 drop column q;
alter table utrtest attach partition utr1 for values in (1);
alter table utrtest attach partition utr2 for values in (2);
insert into utrtest values (1, 'foo') returning *, tableoid::regclass, xmin = pg_current_xact_id()::xid as xmin_ok;
insert into utrtest values (2, 'bar') returning *, tableoid::regclass, xmin = pg_current_xact_id()::xid as xmin_ok;
update utrtest set a = 3 - a where a = 1 returning *, tableoid::regclass, xmin = pg_current_xact_id()::xid as xmin_ok;
create table upsert_t (a int primary key, b text);
insert into upsert_t values (1, 'x');
insert into upsert_t values (1, 'y') on conflict (a) do update set b = excluded.b returning xmin = pg_current_xact_id()::xid as xmin_ok, xmax = pg_current_xact_id()::xid as xmax_ok;
