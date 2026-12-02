-- P4-2: exclusion constraints over GiST indexes (EXCLUDE USING gist) and
-- temporal PRIMARY KEY / UNIQUE ... WITHOUT OVERLAPS: catalog rows,
-- deparsing, checks on INSERT/UPDATE and when added to existing rows,
-- and their errors, against a stock server.

create table ex (id int4, r int4range, exclude using gist (r with &&));
\d ex
select conname, contype, conkey, conexclop, conperiod, condeferrable, convalidated
  from pg_constraint where conrelid = 'ex'::regclass;
select indisunique, indisexclusion, indisprimary, indimmediate, indnatts
  from pg_index where indrelid = 'ex'::regclass;
select pg_get_constraintdef(oid), pg_get_constraintdef(oid, true)
  from pg_constraint where conrelid = 'ex'::regclass;
select pg_get_indexdef(conindid) from pg_constraint where conrelid = 'ex'::regclass;
insert into ex values (1, '[1,5)');
insert into ex values (2, '[5,10)');
insert into ex values (3, '[4,6)');
insert into ex values (4, 'empty');
insert into ex values (5, null);
insert into ex values (6, '[100,200)'), (7, '[150,160)');
update ex set r = '[3,7)' where id = 2;
update ex set r = '[6,9)' where id = 2;
select * from ex order by id;
delete from ex where id = 1;
insert into ex values (3, '[4,6)');
select * from ex order by id;

-- named, with INCLUDE, WHERE and a second column
create table ex2 (id int4, c circle, r int4range,
  constraint ex2_c exclude using gist (c with &&, r with &&) include (id) where (id > 0));
\d ex2
select pg_get_constraintdef(oid) from pg_constraint where conname = 'ex2_c';
insert into ex2 values (1, '<(0,0),5>', '[1,10)'), (2, '<(20,0),5>', '[1,10)');
insert into ex2 values (3, '<(8,0),3>', '[5,6)');
insert into ex2 values (4, '<(8,0),3>', '[20,30)');
insert into ex2 values (-1, '<(8,0),3>', '[5,6)');
select id from ex2 order by id;

-- added to existing rows
create table ex3 (id int4, r int4range);
insert into ex3 values (1, '[1,3)'), (2, '[5,7)'), (3, '[2,4)');
alter table ex3 add constraint ex3_excl exclude using gist (r with &&);
delete from ex3 where id = 3;
alter table ex3 add constraint ex3_excl exclude using gist (r with &&);
\d ex3
insert into ex3 values (4, '[6,8)');
alter table ex3 drop constraint ex3_excl;
insert into ex3 values (4, '[6,8)');

-- errors
create table ex4 (r int4range, exclude using gist (r with <<));
create table ex4 (b box, exclude using gist (b with =));
create table ex4 (r int4range, exclude using gin (r with &&));
create table ex4 (r int4range, exclude using gist (r with &&), exclude using gist (r with &&));
\d ex4
drop table ex4;

-- WITHOUT OVERLAPS
create table temporal_rng (
  id int4range,
  valid_at daterange,
  constraint temporal_rng_pk primary key (id, valid_at without overlaps)
);
\d temporal_rng
select conname, contype, conkey, conexclop, conperiod
  from pg_constraint where conrelid = 'temporal_rng'::regclass order by conname;
select indisunique, indisexclusion, indisprimary from pg_index where indrelid = 'temporal_rng'::regclass;
select pg_get_constraintdef(oid) from pg_constraint where conname = 'temporal_rng_pk';
select pg_get_indexdef(conindid, 0, true) from pg_constraint where conname = 'temporal_rng_pk';
insert into temporal_rng values ('[1,2)', daterange('2018-01-02', '2018-02-03'));
insert into temporal_rng values ('[1,2)', daterange('2018-03-03', '2018-04-04'));
insert into temporal_rng values ('[2,3)', daterange('2018-01-01', '2018-01-05'));
insert into temporal_rng values ('[3,4)', daterange('2018-01-01', null));
insert into temporal_rng values ('[1,2)', daterange('2018-01-01', '2018-01-05'));
insert into temporal_rng values ('[1,2)', 'empty');
insert into temporal_rng values (null, daterange('2018-01-01', '2018-01-05'));
insert into temporal_rng values ('[3,4)', null);
select * from temporal_rng order by id, valid_at;
create table temporal_rng2 (
  id int4range,
  valid_at daterange,
  constraint temporal_rng2_uq unique (id, valid_at without overlaps)
);
\d temporal_rng2
insert into temporal_rng2 values ('[1,2)', daterange('2018-01-02', '2018-02-03'));
insert into temporal_rng2 values ('[1,2)', daterange('2018-01-03', '2018-02-04'));
insert into temporal_rng2 values (null, daterange('2018-01-03', '2018-02-04'));
insert into temporal_rng2 values ('[1,2)', null);
select pg_get_constraintdef(oid) from pg_constraint where conname = 'temporal_rng2_uq';
create table temporal_rng3 (id int4range, valid_at daterange);
insert into temporal_rng3 values ('[1,2)', '[2000-01-01,2001-01-01)'), ('[1,2)', '[2000-06-01,2002-01-01)');
alter table temporal_rng3 add constraint temporal_rng3_pk primary key (id, valid_at without overlaps);
truncate temporal_rng3;
insert into temporal_rng3 values ('[1,2)', 'empty');
alter table temporal_rng3 add constraint temporal_rng3_pk primary key (id, valid_at without overlaps);
delete from temporal_rng3;
alter table temporal_rng3 add constraint temporal_rng3_pk primary key (id, valid_at without overlaps);
\d temporal_rng3
create table temporal_bad (valid_at daterange, constraint temporal_bad_pk primary key (valid_at without overlaps));
create table temporal_bad (id int4range, valid_at text, constraint temporal_bad_pk primary key (id, valid_at without overlaps));
create table temporal_bad (id int4, valid_at daterange, constraint temporal_bad_pk primary key (id, valid_at without overlaps));
create table temporal_bad (id int4range, constraint temporal_bad_pk primary key (id, valid_at without overlaps));
-- ON CONFLICT DO NOTHING with exclusion arbiters, LIKE INCLUDING ALL
insert into temporal_rng values ('[1,2)', daterange('2018-01-10', '2018-01-20')) on conflict do nothing;
insert into temporal_rng values ('[1,2)', daterange('2018-01-10', '2018-01-20')) on conflict on constraint temporal_rng_pk do nothing;
insert into temporal_rng values ('[1,2)', daterange('2019-01-10', '2019-01-20')) on conflict do nothing;
insert into temporal_rng values ('[1,2)', daterange('2019-01-10', '2019-01-20')) on conflict on constraint temporal_rng_pk do update set id = '[9,10)';
insert into ex values (10, '[5,6)') on conflict do nothing;
select count(*) from temporal_rng;
create table temporal_rng4 (like temporal_rng including all);
\d temporal_rng4
create table ex5 (like ex including all);
\d ex5
insert into ex5 values (1, '[1,5)'), (2, '[3,4)');
create table temporal_mr (id int4range, valid_at datemultirange,
  constraint temporal_mr_pk primary key (id, valid_at without overlaps));
insert into temporal_mr values ('[1,2)', '{[2018-01-01,2018-02-01)}');
insert into temporal_mr values ('[1,2)', '{[2017-01-01,2017-02-01), [2018-01-15,2018-01-16)}');
insert into temporal_mr values ('[1,2)', '{[2017-01-01,2017-02-01), [2018-03-15,2018-04-16)}');
insert into temporal_mr values ('[1,2)', '{}');
select * from temporal_mr order by valid_at;
drop table ex, ex2, ex3, ex5, temporal_rng, temporal_rng2, temporal_rng3, temporal_rng4, temporal_mr;
