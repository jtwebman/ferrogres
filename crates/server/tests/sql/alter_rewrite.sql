-- P1-127: ALTER TABLE rewrites of indexed tables (every index rebuilt,
-- btree/hash/gin/gist), ALTER COLUMN TYPE re-making the indexes and
-- PRIMARY KEY/UNIQUE/CHECK/FOREIGN KEY constraints on the column from
-- their definitions (comments, CLUSTER ON and REPLICA IDENTITY kept, old
-- index files reused when the change is binary-coercible), partitioned
-- tables, and stock's refusals.

create table rw (a int, b text, c int[], d point);
insert into rw select g, 'x' || g, array[g, g + 1], point(g, g) from generate_series(1, 500) g;
create index rw_b on rw (b);
create index rw_bh on rw using hash (b);
create index rw_c on rw using gin (c);
create index rw_d on rw using gist (d);
-- rewrites keeping the indexed columns' types
alter table rw add column e float8 default random();
alter table rw alter column a type bigint;
alter table rw set unlogged;
alter table rw set logged;
alter table rw alter column a type int, add column f int default 1, add primary key (a);
set enable_seqscan = off;
select count(*) from rw where b = 'x7';
select count(*) from rw where c @> array[42];
select count(*) from rw where d <@ box '((0,0),(10,10))';
select count(*) from rw where a = 77;
reset enable_seqscan;
\d rw
-- the indexed columns change type
alter table rw alter column b type varchar(20), alter column c type bigint[];
alter table rw alter column d type point using d + point(1, 0);
\d rw
set enable_seqscan = off;
select count(*) from rw where b = 'x7';
select count(*) from rw where c @> array[42::bigint];
select count(*) from rw where d <@ box '((0,0),(10,10))';
reset enable_seqscan;
drop table rw;

-- constraints on the altered column
create table pk (a int primary key, b text unique, c int check (c > 0), d int[]);
insert into pk select g, 'x' || g, g, array[g] from generate_series(1, 300) g;
create index pk_bh on pk using hash (b);
create index pk_d on pk using gin (d);
create index pk_c on pk (c) where c > 5;
create index pk_expr on pk ((c * 2), lower(b));
comment on index pk_bh is 'hash index';
comment on constraint pk_c_check on pk is 'check c';
comment on index pk_pkey is 'pk index';
comment on constraint pk_pkey on pk is 'pk constraint';
create table fk (x int references pk, y int);
insert into fk select g, g from generate_series(1, 100) g;
alter table pk alter column a type bigint;
alter table pk alter column b type varchar(20);
alter table pk alter column c type numeric;
alter table pk alter column d type bigint[];
alter table fk alter column x type bigint;
select obj_description('pk_bh'::regclass, 'pg_class'), obj_description('pk_pkey'::regclass, 'pg_class');
select conname, obj_description(oid, 'pg_constraint') from pg_constraint
  where conrelid in ('pk'::regclass, 'fk'::regclass) order by 1;
\d pk
\d fk
insert into fk values (1000, 1);
insert into pk values (1, 'y', 1, null);
insert into pk values (1001, 'x5', 1, null);
insert into pk values (1002, 'z', -1, null);
alter table pk alter column c type int using c - 10;
alter table pk alter column a type int using 0;
alter table pk alter column b type int using 1;
\d pk
drop table fk, pk;

-- binary-coercible changes keep the index files
create table v (a varchar(10) primary key, b varchar(10), c text);
create index v_b on v (b);
create index v_c on v (c text_pattern_ops);
insert into v values ('a', 'b', 'c');
create temp table oldnodes as
  select relname, relfilenode from pg_class where relname in ('v_pkey', 'v_b', 'v_c');
alter table v alter column a type varchar(20), alter column b type varchar(30);
alter table v alter column c type varchar;
select c.relname, c.relfilenode = o.relfilenode as kept
  from pg_class c join oldnodes o using (relname) order by 1;
alter table v alter column a type text;
select c.relname, c.relfilenode = o.relfilenode as kept
  from pg_class c join oldnodes o using (relname) order by 1;
\d v
select * from v where a = 'a';
drop table v;
begin;
create table skip_wal (c varchar(10) primary key);
alter table skip_wal alter c type varchar(20);
commit;
insert into skip_wal values ('a');
insert into skip_wal values ('a');
drop table skip_wal;

-- a rewrite that breaks a unique index
create table dup (test int);
create unique index dup_test on dup (test);
insert into dup values (2), (4);
alter table dup alter column test type integer using 0;
drop table dup;

-- several columns of one index, ADD ... USING INDEX in the same command
create table another (f1 int primary key, f2 int unique, f3 int, f4 int, f5 int);
alter table another add unique (f1, f4);
create index on another (f2, f3);
create unique index on another (f4);
insert into another select g, g, g, g, g from generate_series(1, 20) g;
alter table another alter column f1 type bigint;
alter table another alter column f2 type bigint, alter column f3 type bigint,
  alter column f4 type bigint;
alter table another alter column f5 type bigint;
\d another
drop table another;
create table ataddindex (f1 int);
insert into ataddindex values (42), (43);
create unique index ataddindexi0 on ataddindex (f1);
alter table ataddindex add primary key using index ataddindexi0, alter f1 type bigint;
\d ataddindex
drop table ataddindex;
create table addidx (a int, b int);
insert into addidx values (1, 2), (3, 4);
alter table addidx alter column a type bigint, add unique (a), add column c int default 7;
\d addidx
drop table addidx;

-- CLUSTER ON and REPLICA IDENTITY survive
create table attbl (p1 int constraint pk_attbl primary key);
alter table attbl replica identity using index pk_attbl;
create table atref (c1 int references attbl(p1));
cluster attbl using pk_attbl;
alter table attbl alter column p1 set data type bigint;
alter table atref alter column c1 set data type bigint;
select indexrelid::regclass, indisclustered, indisreplident from pg_index
  where indrelid = 'attbl'::regclass;
drop table attbl, atref;
create table alttype_cluster (a int);
alter table alttype_cluster add primary key (a);
create index alttype_cluster_ind on alttype_cluster (a);
alter table alttype_cluster cluster on alttype_cluster_ind;
alter table alttype_cluster alter a type bigint;
select indexrelid::regclass, indisclustered from pg_index
  where indrelid = 'alttype_cluster'::regclass order by indexrelid::regclass::text;
alter table alttype_cluster cluster on alttype_cluster_pkey;
alter table alttype_cluster alter a type int;
select indexrelid::regclass, indisclustered from pg_index
  where indrelid = 'alttype_cluster'::regclass order by indexrelid::regclass::text;
drop table alttype_cluster;

-- inherited CHECK constraints
create table test_inh_check (a float check (a > 10.2), b float);
create table test_inh_check_child() inherits (test_inh_check);
alter table test_inh_check alter column a type numeric;
\d test_inh_check_child
alter table test_inh_check add constraint bnoinherit check (b > 100) no inherit;
alter table test_inh_check_child add constraint blocal check (b < 1000);
alter table test_inh_check_child add constraint bmerged check (b > 1);
alter table test_inh_check add constraint bmerged check (b > 1);
alter table test_inh_check alter column b type numeric;
\d test_inh_check
\d test_inh_check_child
select relname, conname, coninhcount, conislocal, connoinherit
  from pg_constraint c, pg_class r
  where relname like 'test_inh_check%' and c.conrelid = r.oid order by 1, 2;
drop table test_inh_check cascade;

-- partitioned tables
create table at_partitioned (a int, b text) partition by range (a);
create table at_part_1 partition of at_partitioned for values from (0) to (1000);
insert into at_partitioned values (512, '0.123');
create table at_part_2 (b text, a int);
insert into at_part_2 values ('1.234', 1024);
create index on at_partitioned (b);
create index on at_partitioned (a);
alter table at_partitioned attach partition at_part_2 for values from (1000) to (2000);
alter table at_partitioned alter column b type numeric using b::numeric;
\d at_part_1
\d at_part_2
select * from at_partitioned order by a;
drop table at_partitioned;
create table at_partitioned (id int, name varchar(64), unique (id, name)) partition by hash (id);
comment on constraint at_partitioned_id_name_key on at_partitioned is 'parent constraint';
comment on index at_partitioned_id_name_key is 'parent index';
create table at_partitioned_0 partition of at_partitioned for values with (modulus 2, remainder 0);
comment on index at_partitioned_0_id_name_key is 'child 0 index';
create table at_partitioned_1 partition of at_partitioned for values with (modulus 2, remainder 1);
insert into at_partitioned values (1, 'foo'), (3, 'bar');
create temp table old_oids as
  select relname, oid as oldoid, relfilenode as oldfilenode
  from pg_class where relname like 'at_partitioned%';
alter table at_partitioned alter column name type varchar(127);
select relname, c.oid = oldoid as orig_oid,
  case relfilenode when 0 then 'none' when c.oid then 'own' when oldfilenode then 'orig'
    else 'OTHER' end as storage,
  obj_description(c.oid, 'pg_class') as desc
  from pg_class c left join old_oids using (relname)
  where relname like 'at_partitioned%' order by relname;
select conname, obj_description(oid, 'pg_constraint') as desc
  from pg_constraint where conname like 'at_partitioned%' order by conname;
alter table at_partitioned alter column id type bigint;
\d at_partitioned_1
insert into at_partitioned values (1, 'foo');
drop table at_partitioned;
create table partitioned (a int, b int) partition by range (a, (a + b + 1));
alter table partitioned alter column a type char(5);
alter table partitioned alter column b type char(5);
drop table partitioned;
create table idxpart (a int, b int, c text) partition by range (a);
create table idxpart1 partition of idxpart for values from (0) to (10);
create table idxpart2 partition of idxpart for values from (10) to (100) partition by range (b);
create table idxpart21 partition of idxpart2 for values from (0) to (100);
create index partidx_abc_idx on idxpart (a, b, c);
insert into idxpart (a, b, c) select i, i, i from generate_series(1, 50) i;
alter table idxpart alter column c type numeric;
alter table idxpart alter column c type numeric using c::numeric;
\d idxpart21
select count(*) from idxpart where c = 7;
alter table only idxpart alter column c type text;
drop table idxpart;

-- stock's refusals
create table vt (a int, b int, c int);
create view vtv as select a from vt;
alter table vt alter column a type bigint;
create function vtf() returns trigger language plpgsql as $$begin return new; end$$;
create trigger vtt before update of b on vt for each row execute function vtf();
alter table vt alter column b type bigint;
create policy vtp on vt using (c > 0);
alter table vt alter column c type bigint;
drop table vt cascade;
drop function vtf();
