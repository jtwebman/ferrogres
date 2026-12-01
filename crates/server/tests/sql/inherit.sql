-- Table inheritance (P1-61): CREATE TABLE ... INHERITS (column merging,
-- pg_inherits, attinhcount/attislocal, inherited NOT NULL and defaults),
-- scans of parents including children (ONLY, tableoid), UPDATE/DELETE
-- through parents, ALTER TABLE INHERIT / NO INHERIT, DROP with children.
-- Partitioning is not here.
create table person (name text, age int4, location point);
create table emp (salary int4, manager name) inherits (person);
create table student (gpa float8) inherits (person);
create table stud_emp (percent int4) inherits (emp, student);
create table road (name text, thepath path);
create table ihighway () inherits (road);
create table shighway (surface text) inherits (road);
insert into person values ('mike', 40, '(3.1,6.2)'), ('joe', 20, '(5.5,2.5)');
insert into emp values ('sharon', 25, '(15,12)', 1000, 'sam'), ('sam', 30, '(10,5)', 2000, 'bill');
insert into student values ('fred', 28, '(3.1,-1.5)', 3.7);
insert into stud_emp values ('jeff', 23, '(8,7.7)', 600, 'sharon', 3.5, null), ('cim', 30, '(10.5,4.7)', 400, null, 3.4, null);
insert into road values ('I- 580', '[(1,2),(3,4)]'), ('Main St', '[(0,0),(1,1)]');
insert into ihighway select * from only road where name ~ 'I- .*';
insert into shighway select *, 'asphalt' from only road where name !~ 'I- .*';
select inhrelid::regclass, inhparent::regclass, inhseqno, inhdetachpending from pg_inherits order by 1, 2;
select attrelid::regclass, attname, attnum, attislocal, attinhcount, attnotnull from pg_attribute
  where attrelid in ('emp'::regclass, 'stud_emp'::regclass, 'shighway'::regclass) and attnum > 0 order by 1, 3;
select relname, relhassubclass from pg_class where relname in ('person', 'emp', 'student', 'stud_emp', 'road') order by 1;
select classid::regclass, objid::regclass, refobjid::regclass, deptype from pg_depend
  where classid = 'pg_class'::regclass and refclassid = 'pg_class'::regclass and deptype = 'n' order by 2, 3;
-- scans
select * from person order by name;
select * from only person order by name;
select * from person* order by name;
select name, tableoid::regclass from person order by 1;
select tableoid::regclass, count(*) from person group by 1 order by 1;
select name, age from person where age > 25 order by name;
select p.name from person p, emp e where p.name = e.manager order by 1;
select name from emp order by 1;
select name, salary from only emp order by 1;
select count(*) from road;
select name, surface from shighway;
select * from student where gpa > 3.5;
-- updates and deletes through the parent
update person set age = age + 1 where name in ('mike', 'sam', 'jeff') returning name, age, tableoid::regclass;
select name, age, tableoid::regclass from person order by 1;
update only person set age = 0 where name = 'sam';
update emp set salary = salary * 2 returning *;
select * from stud_emp order by name;
delete from person where name = 'fred' returning name, tableoid::regclass;
delete from only person where name = 'sam';
select name, tableoid::regclass from person order by 1;
-- merging
create table m1 (a int, b text default 'x');
create table m2 (b text default 'x', c int not null);
create table m3 (a int, c int) inherits (m1, m2);
select attname, attnum, attislocal, attinhcount, attnotnull, atthasdef from pg_attribute
  where attrelid = 'm3'::regclass and attnum > 0 order by attnum;
select conname, contype, conislocal, coninhcount, connoinherit from pg_constraint
  where conrelid in ('m2'::regclass, 'm3'::regclass) order by conrelid, conname;
insert into m3 (a) values (1);
insert into m3 (a, c) values (1, 2) returning *;
create table m4 (c bigint) inherits (m2);
create table m5 (b int) inherits (m1);
create table m6 () inherits (m1, m1);
create table m7 () inherits (nosuch);
create table m8 (b text default 'y') inherits (m1, m2);
create table m9 (b text default 'z') inherits (m1);
select count(*) from pg_attrdef where adrelid = 'm9'::regclass;
create table d1 (x int default 1);
create table d2 (x int default 2);
create table d3 () inherits (d1, d2);
create table d4 (x int default 3) inherits (d1, d2);
create table n1 (a int not null, b int);
create table n2 (a int not null, b int not null) inherits (n1);
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'n2'::regclass order by 1;
create table n3 () inherits (n1, n2);
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'n3'::regclass order by 1;
insert into n3 values (1, null);
create temp table tt (a int);
create table tc () inherits (tt);
create temp table tc () inherits (tt);
drop table tc;
-- ALTER TABLE INHERIT / NO INHERIT
create table ip (a int not null, b text);
create table ic (a int not null, b text, c int);
insert into ip values (1, 'p');
insert into ic values (2, 'c', 3);
alter table ic inherit ip;
select inhrelid::regclass, inhparent::regclass, inhseqno from pg_inherits where inhparent = 'ip'::regclass;
select attname, attislocal, attinhcount from pg_attribute where attrelid = 'ic'::regclass and attnum > 0 order by attnum;
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ic'::regclass;
select relhassubclass from pg_class where oid = 'ip'::regclass;
select * from ip order by a;
alter table ic inherit ip;
alter table ip inherit ic;
alter table ip inherit ip;
alter table ic no inherit ip;
alter table ic no inherit ip;
select attname, attislocal, attinhcount from pg_attribute where attrelid = 'ic'::regclass and attnum > 0 order by attnum;
select conname, conislocal, coninhcount from pg_constraint where conrelid = 'ic'::regclass;
select count(*) from pg_depend where objid = 'ic'::regclass and refobjid = 'ip'::regclass;
select * from ip order by a;
create table ic2 (a int, b text);
alter table ic2 inherit ip;
create table ic3 (a int not null);
alter table ic3 inherit ip;
create table ic4 (a int not null, b varchar);
alter table ic4 inherit ip;
alter table ic4 inherit nosuch;
alter table ic4 no inherit nosuch;
drop table ic2, ic3, ic4;
create table ic5 (b text, a int not null) inherits (ip);
select attname, attnum, attislocal, attinhcount from pg_attribute where attrelid = 'ic5'::regclass and attnum > 0 order by attnum;
drop table ip;
drop table ip, ic5, ic;
-- ALTER TABLE on inheritance trees: ADD/DROP COLUMN, RENAME, DEFAULT recurse
CREATE TABLE inht1 (a int, b int);
CREATE TABLE inhs1 (b int, c int);
CREATE TABLE inhts (d int) INHERITS (inht1, inhs1);
ALTER TABLE inht1 RENAME a TO aa;
ALTER TABLE inht1 RENAME b TO bb;
ALTER TABLE inhts RENAME aa TO aaa;
ALTER TABLE inhts RENAME d TO dd;
ALTER TABLE ONLY inht1 RENAME aa TO x;
select attrelid::regclass, attname, attnum from pg_attribute where attrelid in ('inht1'::regclass, 'inhts'::regclass) and attnum > 0 order by 1, 3;
DROP TABLE inhts;
CREATE TABLE inhta ();
CREATE TABLE inhtb () INHERITS (inhta);
CREATE TABLE inhtc () INHERITS (inhtb);
CREATE TABLE inhtd () INHERITS (inhta, inhtb, inhtc);
ALTER TABLE inhta ADD COLUMN i int, ADD COLUMN j bigint DEFAULT 1;
select attrelid::regclass, attname, attnum, attislocal, attinhcount from pg_attribute
  where attrelid in ('inhta'::regclass, 'inhtb'::regclass, 'inhtc'::regclass, 'inhtd'::regclass) and attnum > 0 order by 1, 3;
insert into inhtd (i) values (5);
select * from inhta;
ALTER TABLE ONLY inhta ADD COLUMN k int;
ALTER TABLE inhtd DROP COLUMN j;
ALTER TABLE inhta ALTER COLUMN i SET DEFAULT 7;
insert into inhtc default values;
select tableoid::regclass, * from inhta order by 1;
ALTER TABLE inhta DROP COLUMN j;
select attrelid::regclass, attname, attnum, attisdropped, attinhcount from pg_attribute
  where attrelid in ('inhta'::regclass, 'inhtd'::regclass) and attnum > 0 order by 1, 3;
create table inhtl (q int);
alter table inhtl inherit inhtb;
alter table inhtl add column i int, add column x int;
alter table inhtl inherit inhtb;
alter table inhtl drop column x;
alter table only inhta drop column i;
select attrelid::regclass, attname, attislocal, attinhcount from pg_attribute
  where attrelid in ('inhtb'::regclass, 'inhtl'::regclass) and attname = 'i' order by 1;
alter table inhtl drop column i;
alter table inhtl no inherit inhtb;
alter table inhtl drop column i;
DROP TABLE inhta, inhtb, inhtc, inhtd, inhtl;
-- TRUNCATE takes the children along unless ONLY
create table tp (a int);
create table tq () inherits (tp);
insert into tp values (1);
insert into tq values (2);
truncate only tp;
select * from tp;
insert into tp values (1);
truncate tp;
select * from tp;
drop table tp cascade;
-- EXPLAIN: an Append over the member tables, named after the parent
explain select * from person;
explain (costs off) select * from only person;
explain (verbose, costs off) select name, tableoid::regclass from person where age > 30;
explain (costs off) select * from person p where p.age > 10 and name = 'x';
explain (verbose, costs off) select name from person order by age;
explain (verbose, costs off) select count(*) from person;
explain (verbose, costs off) delete from person where name = 'x';
explain (costs off) update person set age = age + 1 where name = 'x';
explain (costs off) delete from emp;
explain (costs off) select * from person where name = (select max(name) from emp);
explain (format json, costs off) delete from emp;
create table lonely (a int);
create table lonely_c () inherits (lonely);
drop table lonely_c;
explain (verbose, costs off) select * from lonely;
-- DROP
drop table person;
drop table emp;
drop table stud_emp;
drop table m1;
drop table m1 cascade;
drop table person cascade;
select inhrelid::regclass, inhparent::regclass from pg_inherits order by 1, 2;
