-- Temporal foreign keys (P1-160): FOREIGN KEY (.., PERIOD x) REFERENCES
-- t (.., PERIOD y): validation errors, the catalog row, the RI checks
-- (coverage by range_agg, NO ACTION with replacement rows), multiranges,
-- partitioned tables; WITHOUT OVERLAPS on partitioned tables, domains in
-- range literals, USING INDEX with a range column.
create table tr (id int4range, valid_at daterange, name text,
  constraint tr_pk primary key (id, valid_at without overlaps));
insert into tr values
  ('[1,2)', '[2018-01-02,2018-02-03)', 'one'),
  ('[1,2)', '[2018-02-03,2018-03-03)', 'one'),
  ('[2,3)', '[2018-01-01,2018-05-01)', 'two'),
  ('[3,4)', '[2018-01-01,)', 'three');
-- errors
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, valid_at) references tr (id, period valid_at));
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr (id, valid_at));
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, valid_at) references tr (id, valid_at));
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, valid_at) references tr);
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr (id));
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period parent_id) references tr (id, period id));
create table tf (id int4range, valid_at int4range, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr (id, period valid_at));
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr on delete cascade);
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr on update set null);
create table tf (id int4range, valid_at daterange, parent_id int4range,
  foreign key (parent_id, period valid_at) references tr on update restrict);
-- works
create table tf (id int4range, valid_at daterange, parent_id int4range,
  constraint tf_pk primary key (id, valid_at without overlaps),
  constraint tf_fk foreign key (parent_id, period valid_at)
    references tr (id, period valid_at));
select conname, contype, conkey, confkey, conperiod, conpfeqop::regoperator[],
       conppeqop::regoperator[], conffeqop::regoperator[], confupdtype, confdeltype
  from pg_constraint where conrelid = 'tf'::regclass order by conname;
select pg_get_constraintdef(oid) from pg_constraint where conname = 'tf_fk';
\d tf
-- RI checks on insert / update of the referencing table
insert into tf values ('[1,2)', '[2018-01-02,2018-02-01)', '[1,2)');
insert into tf values ('[2,3)', '[2018-01-02,2018-03-01)', '[1,2)');
insert into tf values ('[3,4)', '[2018-01-01,2018-04-01)', '[1,2)');
insert into tf values ('[4,5)', '[2017-12-01,2018-01-05)', '[1,2)');
insert into tf values ('[5,6)', '[2018-01-01,2018-02-01)', '[9,10)');
insert into tf values ('[6,7)', '[2020-01-01,)', '[3,4)');
insert into tf values ('[7,8)', '[2018-01-01,)', '[2,3)');
insert into tf values ('[8,9)', null, '[2,3)'), ('[9,10)', '[2018-01-01,2018-02-01)', null);
update tf set valid_at = '[2018-01-02,2018-04-01)' where id = '[1,2)';
update tf set valid_at = '[2018-01-02,2018-02-02)' where id = '[1,2)';
update tf set parent_id = '[2,3)' where id = '[1,2)';
select * from tf order by id;
-- NO ACTION on the referenced table
delete from tr where id = '[1,2)' and valid_at = '[2018-02-03,2018-03-03)';
delete from tr where id = '[2,3)';
update tr set valid_at = '[2018-01-01,2018-04-01)' where id = '[2,3)';
update tr set valid_at = '[2018-01-01,2018-01-15)' where id = '[2,3)';
update tr set id = '[7,8)' where id = '[3,4)';
-- a replacement row covers the referencing range
begin;
insert into tr values ('[2,3)', '[2018-05-01,2018-06-01)', 'two b');
update tr set valid_at = '[2018-01-01,2018-05-02)' where id = '[2,3)' and name = 'two';
rollback;
-- deferred: replaced before the check
alter table tf drop constraint tf_fk;
alter table tf add constraint tf_fk foreign key (parent_id, period valid_at)
  references tr (id, period valid_at) deferrable initially deferred;
begin;
delete from tr where id = '[2,3)';
insert into tr values ('[2,3)', '[2017-01-01,2019-01-01)', 'two again');
commit;
begin;
delete from tr where id = '[2,3)';
commit;
select * from tr order by id, valid_at;
-- ADD CONSTRAINT checks the existing rows
alter table tf drop constraint tf_fk;
insert into tf values ('[10,11)', '[2018-01-01,2018-02-01)', '[9,10)');
alter table tf add constraint tf_fk foreign key (parent_id, period valid_at)
  references tr (id, period valid_at);
delete from tf where id = '[10,11)';
alter table tf add constraint tf_fk foreign key (parent_id, period valid_at)
  references tr (id, period valid_at);
alter table tf add constraint tf_fk2 foreign key (parent_id, period valid_at)
  references tr (id, period valid_at) not valid;
alter table tf validate constraint tf_fk2;
alter table tr drop column valid_at;
drop table tf;
drop table tr;
-- multiranges
create table mr (id int4range, valid_at datemultirange,
  constraint mr_pk primary key (id, valid_at without overlaps));
insert into mr values ('[1,2)', '{[2018-01-01,2018-02-01),[2018-03-01,2018-04-01)}'),
  ('[1,2)', '{[2018-02-01,2018-03-01)}');
create table mf (id int4range, valid_at datemultirange, parent_id int4range,
  constraint mf_fk foreign key (parent_id, period valid_at) references mr);
insert into mf values ('[1,2)', '{[2018-01-15,2018-03-15)}', '[1,2)');
insert into mf values ('[2,3)', '{[2018-01-15,2018-05-15)}', '[1,2)');
delete from mr where valid_at = '{[2018-02-01,2018-03-01)}';
select pg_get_constraintdef(oid) from pg_constraint where conname = 'mf_fk';
drop table mf;
drop table mr;
-- partitioned tables on both sides
create table pr (id int4range, valid_at daterange, name text,
  constraint pr_pk primary key (id, valid_at without overlaps)) partition by list (id);
create table pr1 partition of pr for values in ('[1,2)', '[3,4)');
create table pr2 partition of pr for values in ('[2,3)', '[4,5)');
insert into pr values ('[1,2)', '[2000-01-01,2000-02-01)', 'one'),
  ('[1,2)', '[2000-02-01,2000-03-01)', 'one'), ('[2,3)', '[2000-01-01,2010-01-01)', 'two');
create table pf (id int4range, valid_at daterange, parent_id int4range,
  constraint pf_pk primary key (id, valid_at without overlaps),
  constraint pf_fk foreign key (parent_id, period valid_at) references pr)
  partition by list (id);
create table pf1 partition of pf for values in ('[1,2)', '[3,4)');
create table pf2 partition of pf for values in ('[2,3)', '[4,5)');
insert into pf values ('[1,2)', '[2000-01-01,2000-02-15)', '[1,2)'),
  ('[2,3)', '[2000-01-01,2000-02-15)', '[2,3)');
insert into pf values ('[3,4)', '[2000-01-01,2000-04-01)', '[1,2)');
delete from pr where id = '[1,2)' and valid_at = '[2000-02-01,2000-03-01)';
select conname, conrelid::regclass, confrelid::regclass, conperiod from pg_constraint
  where contype = 'f' order by conrelid::regclass::text, conname;
drop table pf;
drop table pr;
-- WITHOUT OVERLAPS key must match the partition key by equality
create table pq (id int4range, valid_at daterange,
  constraint pq_pk primary key (id, valid_at without overlaps)) partition by range (valid_at);
create table pq (id int4range, valid_at daterange,
  constraint pq_uq unique (id, valid_at without overlaps)) partition by list (id);
drop table pq;
-- a domain inside a range literal
create domain int4_d as integer check (value <> 10);
create type int4_d_range as range (subtype = int4_d);
create table dr (id int4range, valid_at int4_d_range,
  constraint dr_pk primary key (id, valid_at without overlaps));
insert into dr values ('[1,11)', '[9,10)');
insert into dr values ('[1,2)', '[10,11)');
insert into dr values ('[1,2)', '[1,13)'), ('[1,2)', '[2,5)');
insert into dr values ('[1,2)', '[1,13)'), ('[1,2)', '[20,23)');
select '[3,10]'::int4_d_range;
select array['1','10']::int4_d[];
drop table dr;
drop type int4_d_range;
drop domain int4_d;
-- USING INDEX on range columns
create table ui (id int4range, valid_at daterange);
create index ui_gist on ui using gist (id, valid_at);
alter table ui add constraint ui_uq unique using index ui_gist;
create unique index ui_btree on ui (id, valid_at);
alter table ui add constraint ui_uq unique using index ui_btree;
\d ui
drop table ui;
