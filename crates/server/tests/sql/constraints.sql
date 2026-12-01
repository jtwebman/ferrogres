-- P1-30: CHECK, PRIMARY KEY and UNIQUE constraints (CREATE TABLE, ALTER TABLE
-- ADD/DROP/VALIDATE CONSTRAINT, inheritance), the catalog rows they write
-- (through regclass casts, so OIDs don't show), and INSERT ... ON CONFLICT.

create table c1 (a int check (a > 0), b int, c text constraint c1_c_len check (length(c) < 5), d int,
  check (b < d), constraint named check (a + b < 100) no inherit);
select conname, contype, condeferrable, condeferred, conenforced, convalidated, conindid, conparentid,
  conislocal, coninhcount, connoinherit, conkey, conbin from pg_constraint where conrelid = 'c1'::regclass order by conname;
select relname, relchecks, relhasindex from pg_class where oid = 'c1'::regclass;
select d.classid::regclass, d.objsubid, d.refclassid::regclass, d.refobjsubid, d.deptype, c.conname
  from pg_depend d join pg_constraint c on d.objid = c.oid and d.classid = 'pg_constraint'::regclass
  where c.conrelid = 'c1'::regclass order by c.conname, d.refobjsubid, d.deptype;
insert into c1 values (1, 1, 'abc', 2);
insert into c1 values (0, 1, 'abc', 2);
insert into c1 values (1, 3, 'abc', 2);
insert into c1 values (1, 1, 'abcdef', 2);
insert into c1 values (99, 1, 'abc', 2);
insert into c1 values (null, null, null, null);
select * from c1;
-- errors in definitions
create table c2 (a int, check (a > 0), check (a > 0), constraint c2_a_check check (a < 10));
create table c2 (a int, constraint x check (a > 0), constraint x check (a < 10));
create table c2 (a int check (count(*) > 1));
create table c2 (a int check (a in (select 1)));
create table c2 (a int check (b > 0));
create table c2 (a int check (ctid is not null));
create table c2 (a int check (a));
create table c2 (a int check (a + 1));
create table c2 (a int, check (a > 0) not valid);
-- naming
create table c3 (a int check (a > 0), b int check (b > 0), check (a > 0), check (a < b), check (a > b), check (true));
select conname from pg_constraint where conrelid = 'c3'::regclass order by 1;
-- NOT VALID, VALIDATE
alter table c1 add constraint c1_nv check (d > 0) not valid;
select conname, convalidated from pg_constraint where conrelid = 'c1'::regclass and conname = 'c1_nv';
insert into c1 values (1, 1, 'abc', -1);
alter table c1 validate constraint c1_nv;
delete from c1 where d < 0;
alter table c1 validate constraint c1_nv;
select conname, convalidated from pg_constraint where conrelid = 'c1'::regclass and conname = 'c1_nv';
alter table c1 validate constraint nosuch;
alter table c1 validate constraint c1_nv;
-- ALTER TABLE ADD/DROP CHECK
alter table c1 add check (a < 1000);
alter table c1 add constraint c1_a_check check (a < 1000);
alter table c1 add constraint c1_bad check (a < 0);
alter table c1 add constraint c1_bad check (a < 0) not valid;
select conname, convalidated from pg_constraint where conrelid = 'c1'::regclass and contype = 'c' order by 1;
alter table c1 drop constraint c1_bad;
alter table c1 drop constraint c1_bad;
alter table c1 drop constraint if exists c1_bad;
alter table c1 drop constraint c1_nv;
select relchecks from pg_class where oid = 'c1'::regclass;
-- inheritance
create table p1 (a int check (a > 0), b int, constraint p1_b check (b > 0), constraint p1_noinh check (a < 100) no inherit);
create table ch1 (c int, check (c > 0)) inherits (p1);
select conname, conislocal, coninhcount, connoinherit from pg_constraint where conrelid in ('p1'::regclass, 'ch1'::regclass) order by conrelid::regclass::text, conname;
create table ch2 (b int, constraint p1_b check (b > 0)) inherits (p1);
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ch2'::regclass order by conname;
create table ch3 (b int, constraint p1_b check (b > 5)) inherits (p1);
insert into ch1 values (0, 1, 1);
insert into ch1 values (1, 1, 1);
alter table p1 add constraint p1_new check (b < 1000);
select conrelid::regclass, conname, conislocal, coninhcount from pg_constraint where conname = 'p1_new' order by 1;
alter table only p1 add constraint p1_only check (b < 500);
alter table p1 drop constraint p1_new;
alter table ch1 drop constraint p1_b;
alter table ch1 add constraint p1_b check (b > 0);
select conrelid::regclass, conname, conislocal, coninhcount from pg_constraint where conname = 'p1_b' order by 1;
alter table ch1 drop constraint p1_b;
alter table p1 drop constraint p1_b;
select conrelid::regclass, conname from pg_constraint where conname = 'p1_b' order by 1;
create table ch4 (z int);
alter table ch4 inherit p1;
alter table ch4 add column a int, add column b int;
alter table ch4 inherit p1;
alter table ch4 add constraint a_check check (a > 0);
alter table ch4 inherit p1;
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ch4'::regclass order by conname;
alter table ch4 no inherit p1;
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ch4'::regclass order by conname;
create table ch5 () inherits (p1, ch1);
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ch5'::regclass order by conname;
-- PRIMARY KEY and UNIQUE
create table u1 (a int primary key, b int unique, c int, d int, unique (c, d) include (a), constraint u1_x unique nulls not distinct (d));
select conname, contype, conindid::regclass, conkey, condeferrable, condeferred, connoinherit
  from pg_constraint where conrelid = 'u1'::regclass order by conname;
select indexrelid::regclass, indisunique, indnullsnotdistinct, indisprimary, indimmediate, indkey, indnkeyatts, indnatts
  from pg_index where indrelid = 'u1'::regclass order by indexrelid::regclass::text;
select a.attname, a.attnotnull from pg_attribute a where attrelid = 'u1'::regclass and attnum > 0 order by attnum;
select d.classid::regclass, d.refclassid::regclass, d.refobjsubid, d.deptype, d.objid::regclass::text as idx
  from pg_depend d where d.classid = 'pg_class'::regclass and d.objid in (select indexrelid from pg_index where indrelid = 'u1'::regclass)
  order by 5, 4, 3;
insert into u1 values (1, 1, 1, 1);
insert into u1 values (2, 2, 1, 1);
insert into u1 values (2, 2, 2, 2);
insert into u1 values (3, 1, 3, 3);
insert into u1 values (null, 5, 5, 5);
insert into u1 values (4, null, 6, null), (5, null, 7, 2);
insert into u1 values (6, null, 8, null);
select * from u1 order by a;
update u1 set a = 1 where a = 4;
update u1 set b = 2 where b is null;
-- errors
create table u2 (a int primary key, b int primary key);
create table u2 (a int, primary key (a), primary key (a));
create table u2 (a int, primary key (a, a));
create table u2 (a int, unique (a, a));
create table u2 (a int, unique (b));
create table u2 (a int primary key primary key);
create table u2 (a int unique unique, constraint u2_a_key unique (a));
select conname from pg_constraint where conrelid = 'u2'::regclass order by 1;
drop table u2;
create table u2 (a int, b int, unique (a), unique (a), unique (a) , unique (b), primary key (a));
select conname, contype from pg_constraint where conrelid = 'u2'::regclass order by 1;
create table u3 (a int primary key deferrable initially deferred, b int unique deferrable, c int unique not deferrable initially immediate);
select conname, contype, condeferrable, condeferred from pg_constraint where conrelid = 'u3'::regclass order by conname;
select indexrelid::regclass, indimmediate from pg_index where indrelid = 'u3'::regclass order by 1;
create table u4 (a int deferrable);
create table u4 (a int check (a > 0) deferrable);
create table u4 (a int unique deferrable deferrable);
create table u4 (a int unique initially deferred not deferrable);
create table u5 (a int unique with (fillfactor = 70), b int, primary key (b) with (fillfactor = 60));
select c.relname, c.reloptions from pg_class c where relname in ('u5_a_key', 'u5_pkey') order by 1;
create table u6 (a int, constraint "u6 pkey" primary key (a));
select conname, conindid::regclass from pg_constraint where conrelid = 'u6'::regclass order by 1;
-- ALTER TABLE ADD/DROP
create table a1 (a int, b int, c int);
insert into a1 values (1, 1, 1), (2, 2, 2);
alter table a1 add primary key (a);
select conname, contype from pg_constraint where conrelid = 'a1'::regclass order by 1;
select attname, attnotnull from pg_attribute where attrelid = 'a1'::regclass and attnum > 0 order by attnum;
alter table a1 add primary key (b);
alter table a1 add constraint a1_b unique (b);
alter table a1 add unique (c);
alter table a1 add constraint a1_b unique (b);
alter table a1 add unique (a, b) include (c);
select conname, contype, conkey from pg_constraint where conrelid = 'a1'::regclass order by 1;
insert into a1 values (1, 3, 3);
insert into a1 values (3, 1, 3);
insert into a1 values (3, 3, 1);
alter table a1 add unique (nosuch);
alter table a1 drop constraint a1_b;
select indexrelid::regclass from pg_index where indrelid = 'a1'::regclass order by 1;
alter table a1 drop constraint a1_pkey;
select conname, contype from pg_constraint where conrelid = 'a1'::regclass order by 1;
select attname, attnotnull from pg_attribute where attrelid = 'a1'::regclass and attnum > 0 order by attnum;
insert into a1 values (null, 4, 4);
insert into a1 values (1, 5, 5);
delete from a1 where a is null;
alter table a1 add primary key (a);
insert into a1 values (1, 5, 5);
create table a2 (a int, b int);
insert into a2 values (1, 1), (1, 2);
alter table a2 add primary key (a);
alter table a2 add unique (a);
insert into a2 values (null, 3);
delete from a2 where a = 1;
alter table a2 add primary key (a);
update a2 set a = 1;
alter table a2 add primary key (a);
delete from a2;
alter table a2 add primary key (a);
-- USING INDEX
create table a3 (a int not null, b int, c int);
create unique index a3_ix on a3 (a);
create unique index a3_ix2 on a3 (b) where b > 0;
create unique index a3_ix3 on a3 ((c + 1));
create index a3_ix4 on a3 (c);
create unique index a3_ix5 on a3 (c desc);
create unique index a3_ix6 on a3 (c) include (a);
alter table a3 add unique using index a3_ix2;
alter table a3 add unique using index a3_ix3;
alter table a3 add unique using index a3_ix4;
alter table a3 add unique using index a3_ix5;
alter table a3 add unique using index nosuch;
alter table a3 add primary key using index a3_ix6;
alter table a3 add constraint a3_pk primary key using index a3_ix;
select conname, contype, conindid::regclass, conkey from pg_constraint where conrelid = 'a3'::regclass order by 1;
select indexrelid::regclass, indisprimary from pg_index where indrelid = 'a3'::regclass order by 1;
alter table a3 add unique using index a3_ix;
alter table a3 add constraint a3_u unique using index a3_ix6;
select conname, contype, conindid::regclass, conkey from pg_constraint where conrelid = 'a3'::regclass order by 1;
drop index a3_pk;
alter table a3 drop constraint a3_pk;
select indexrelid::regclass from pg_index where indrelid = 'a3'::regclass order by 1;
-- DROP COLUMN takes its constraints along
create table d1 (a int check (a > 0), b int unique, c int, unique (b, c), check (a < c), primary key (c));
alter table d1 drop column c;
select conname, contype from pg_constraint where conrelid = 'd1'::regclass order by 1;
select indexrelid::regclass from pg_index where indrelid = 'd1'::regclass order by 1;
alter table d1 drop column b;
alter table d1 drop column a;
select conname, contype from pg_constraint where conrelid = 'd1'::regclass order by 1;
-- ADD COLUMN with constraints
create table e1 (a int);
insert into e1 values (1), (2);
alter table e1 add column b int check (b > 0);
alter table e1 add column c int default 5 check (c > 10);
alter table e1 add column c int default 50 check (c > 10);
alter table e1 add column d int unique;
alter table e1 add column e int primary key;
alter table e1 add column f serial_not_here;
select conname, contype from pg_constraint where conrelid = 'e1'::regclass order by 1;
-- DROP TABLE and friends
create table d2 (a int primary key, b int unique, c int check (c > 0));
drop table d2;
select count(*) from pg_constraint where conname like 'd2%';
select count(*) from pg_class where relname like 'd2%';
-- CREATE TABLE INHERITS with a primary key on an inherited column
create table pk1 (a int, b int);
create table pk2 (primary key (a)) inherits (pk1);
select conname, contype from pg_constraint where conrelid = 'pk2'::regclass order by 1;
select attname, attnotnull from pg_attribute where attrelid = 'pk2'::regclass and attnum > 0 order by attnum;
-- temp tables and schemas
create temp table t1 (a int primary key, b int check (b > 0), unique (b));
select relname, relnamespace::regnamespace::text ~ '^pg_temp' as temp from pg_class where relname like 't1%' order by 1;
create schema cs;
create table cs.s1 (a int primary key, b int check (b > 0));
select conname, connamespace::regnamespace from pg_constraint where conrelid = 'cs.s1'::regclass order by 1;
alter table cs.s1 add unique (b);
select relname, relnamespace::regnamespace from pg_class where relname like 's1%' order by 1;
drop schema cs cascade;
-- INSERT ... ON CONFLICT
create table oc (key int4, fruit text);
insert into oc values (1) on conflict (key int4_ops (fillfactor=10)) do nothing;
insert into oc values (1) on conflict (key asc) do nothing;
insert into oc values (1) on conflict (key nulls last) do nothing;
insert into oc values (1, 'a') on conflict (key) do nothing;
insert into oc values (1, 'a') on conflict do nothing;
insert into oc values (1, 'a') on conflict do update set fruit = 'x';
create unique index key_index on oc (key);
insert into oc values (1, 'Apple') on conflict do update set fruit = excluded.fruit;
insert into oc values (1, 'Apple') on conflict (key) do update set fruit = excluded.fruit;
insert into oc values (1, 'Pear') on conflict (key) do update set fruit = excluded.fruit;
insert into oc values (2, 'Orange') on conflict (key, key, key) do update set fruit = excluded.fruit;
select * from oc order by key;
insert into oc values (1, 'Apple'), (2, 'Orange') on conflict (key) do update set fruit = excluded.fruit, key = excluded.key;
insert into oc values (1, 'Apple') on conflict (key) do update set fruit = excluded.fruit returning excluded.fruit;
insert into oc values (1, 'Apple') on conflict (keyy) do update set fruit = excluded.fruit;
insert into oc values (1, 'Apple') on conflict (key) do update set fruit = excluded.fruitt;
insert into oc values (3, 'Kiwi') on conflict (key, fruit) do update set fruit = excluded.fruit;
insert into oc values (5, 'Lemon') on conflict (fruit) do update set fruit = excluded.fruit;
insert into oc values (6, 'Passionfruit') on conflict (lower(fruit)) do update set fruit = excluded.fruit;
insert into oc values (1, 'Plum') on conflict (key) do nothing returning *;
insert into oc values (7, 'Fig') on conflict (key) do nothing returning *;
insert into oc values (1, 'Apple'), (8, 'Lime'), (2, 'Orange'), (9, 'Mango') on conflict (key) do nothing returning key, fruit;
insert into oc values (1, 'Grape') on conflict (key) do update set fruit = excluded.fruit where oc.fruit != 'Pear' returning *;
insert into oc values (1, 'Grape') on conflict (key) do update set fruit = excluded.fruit where oc.fruit = 'Pear' returning *;
insert into oc values (1, 'Grape') on conflict (key) do update set fruit = oc.fruit || '+' || excluded.fruit where excluded.fruit != 'Elderberry' returning *;
insert into oc values (1, 'Elderberry') on conflict (key) do update set fruit = excluded.fruit where excluded.fruit != 'Elderberry' returning *;
insert into oc values (1, 'x'), (1, 'y') on conflict (key) do update set fruit = excluded.fruit;
insert into oc values (20, 'x'), (20, 'y') on conflict (key) do update set fruit = excluded.fruit;
insert into oc values (21, 'x'), (21, 'y') on conflict (key) do nothing;
select * from oc order by key;
insert into oc select i, 'v' || i from generate_series(1, 5) i on conflict (key) do update set fruit = oc.fruit || excluded.fruit returning key, fruit;
insert into oc values (1, 'a') on conflict (key) do update set key = 100 returning *;
insert into oc values (1, 'a') on conflict (key) do update set nosuch = 1;
-- ON CONSTRAINT
create table oc2 (a int primary key, b int unique, c int check (c > 0));
insert into oc2 values (1, 1, 1);
insert into oc2 values (1, 2, 1) on conflict on constraint oc2_pkey do update set c = excluded.c + 10 returning *;
insert into oc2 values (5, 1, 1) on conflict on constraint oc2_b_key do update set a = excluded.a returning *;
insert into oc2 values (5, 1, 1) on conflict on constraint oc2_b_key do nothing;
insert into oc2 values (6, 6, 0) on conflict on constraint oc2_b_key do nothing;
insert into oc2 values (6, 6, 1) on conflict on constraint nosuch do nothing;
insert into oc2 values (6, 6, 1) on conflict on constraint oc2_c_check do nothing;
insert into oc2 values (5, 7, 1) on conflict on constraint oc2_b_key do nothing;
insert into oc2 values (5, 7, 1) on conflict do nothing;
insert into oc2 values (5, 1, 1) on conflict (a) do nothing;
insert into oc2 values (6, 1, 1) on conflict (a) do nothing;
insert into oc2 values (6, 1, 1) on conflict (a, b) do nothing;
insert into oc2 values (5, 1, -1) on conflict (b) do update set c = excluded.c;
select * from oc2 order by a;
-- partial index inference
create table oc3 (a int, b int);
create unique index oc3_ix on oc3 (a) where b > 0;
insert into oc3 values (1, 1) on conflict (a) do nothing;
insert into oc3 values (1, 1) on conflict (a) where b > 0 do nothing;
insert into oc3 values (1, 1) on conflict (a) where b > 0 do nothing;
insert into oc3 values (1, -1) on conflict (a) where b > 0 do nothing;
insert into oc3 values (1, -1) on conflict (a) where b > 0 do nothing;
select * from oc3 order by 1, 2;
-- expression index inference
create table oc4 (a text, b int);
create unique index oc4_ix on oc4 (lower(a));
insert into oc4 values ('X', 1) on conflict (lower(a)) do update set b = excluded.b + 1 returning *;
insert into oc4 values ('x', 1) on conflict (lower(a)) do update set b = excluded.b + 1 returning *;
insert into oc4 values ('x', 1) on conflict (a) do nothing;
insert into oc4 values ('x', 1) on conflict (upper(a)) do nothing;
-- NOT NULL and CHECK still apply first
insert into oc2 values (null, 1, 1) on conflict do nothing;
insert into oc2 values (9, 9, -1) on conflict do nothing;
-- NULLS NOT DISTINCT
create table oc5 (a int unique nulls not distinct, b int);
insert into oc5 values (null, 1) on conflict (a) do update set b = excluded.b + 1 returning *;
insert into oc5 values (null, 1) on conflict (a) do update set b = excluded.b + 1 returning *;
create table oc6 (a int unique, b int);
insert into oc6 values (null, 1) on conflict (a) do nothing;
insert into oc6 values (null, 1) on conflict (a) do nothing;
select * from oc6;
-- system catalogs
insert into pg_class values (1) on conflict do nothing;
-- inherited table
create table oci (a int primary key, b int);
create table oci2 (c int) inherits (oci);
insert into oci values (1, 1);
insert into oci values (1, 2) on conflict (a) do update set b = excluded.b returning *;
insert into oci2 values (1, 3, 3);
select * from oci order by 1;
-- DO SELECT
create table ocs (f1 int primary key, f2 int);
insert into ocs values (1, 1) on conflict (f1) do select;
insert into ocs values (1, 1) on conflict do select returning *;
insert into ocs values (1, 1) on conflict (f1) do select returning *;
insert into ocs values (1, 2) on conflict (f1) do select returning *;
insert into ocs values (1, 2) on conflict (f1) do select where f2 = 2 returning *;
insert into ocs values (1, 2) on conflict (f1) do select where excluded.f2 = 2 returning *;
insert into ocs values (1, 2) on conflict (f1) do select for update where excluded.f2 = 3 returning *;
insert into ocs values (7, 1), (7, 2) on conflict (f1) do select returning *;
insert into ocs values (8, 1), (8, 2) on conflict (f1) do select for update returning *;
insert into ocs values (9, 1), (9, 2) on conflict (f1) do update set f2 = 0;
select * from ocs order by 1, 2;
begin transaction isolation level repeatable read;
insert into ocs values (10, 1), (10, 2) on conflict do nothing;
commit;
-- unique checks as rows are written
create table up (a int primary key, b text);
insert into up select i, 'r' || i from generate_series(1, 5) i;
update up set a = a + 1;
update up set a = a - 1 where a > 3;
select * from up order by a;
update up set a = 1 where a = 2;
delete from up where a = 5;
insert into up values (5, 'again');
select * from up order by a;
-- ON CONFLICT with added and dropped columns
create table oc7 (a int primary key, b int, c int);
insert into oc7 values (1, 1, 1);
alter table oc7 add column d int default 7;
alter table oc7 drop column b;
insert into oc7 values (1, 2, 3) on conflict (a) do update set d = oc7.d + excluded.d returning *;
insert into oc7 (a, c) values (1, 4) on conflict (a) do update set c = excluded.c returning *;
alter table oc7 add column e int check (e > 0) default 1;
insert into oc7 (a, c) values (1, 4) on conflict (a) do update set e = -1 returning *;
-- ALTER COLUMN TYPE with constraints
create table at1 (a int primary key, b int check (b > 0));
alter table at1 alter column b type bigint;
alter table at1 alter column a type bigint;
-- ALTER COLUMN TYPE of a constrained column isn't supported yet (stock rebuilds
-- the constraint); other columns still work
create table at2 (a int, b int check (b > 0), c varchar(5));
alter table at2 alter column c type varchar(10);
alter table at2 alter column c type text;
