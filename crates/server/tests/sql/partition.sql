-- P1-90 declarative partitioning, slice 1: PARTITION BY / PARTITION OF,
-- bounds and their errors, catalog rows, tuple routing (INSERT, COPY,
-- UPDATE moving rows, ON CONFLICT), scans of partitioned tables,
-- ATTACH/DETACH, partitioned indexes and psql's \d. No pruning yet:
-- plans are stock's with enable_partition_pruning = off.
set enable_partition_pruning = off;
create schema part1;
set search_path = part1;
create table p (a int, b text) partition by range (a);
create table p1 partition of p for values from (1) to (10);
create table p2 partition of p for values from (10) to (20);
create table p3 partition of p for values from (5) to (15);
create table pd partition of p default;
create table l (a int) partition by list (a);
create table l1 partition of l for values in (1, 2, null);
create table l2 partition of l for values in (3, 2);
create table h (a int, b text) partition by hash (a, b);
create table h0 partition of h for values with (modulus 2, remainder 0);
create table h1 partition of h for values with (modulus 4, remainder 1);
create table h2 partition of h for values with (modulus 3, remainder 1);
create table ld partition of l default;
select relname, relkind, relispartition, relpartbound, relfilenode<>0, relam, reltablespace, relhassubclass, relreplident, relnatts, relpages, reltuples, reltoastrelid<>0 from pg_class where relname in ('p','p1','l1','h0','ld','l','pd') order by 1;
select partrelid::regclass, partstrat, partnatts, partdefid::regclass, partattrs, partclass, partcollation, partexprs from pg_partitioned_table order by 1::text;
select classid::regclass, objid::regclass, objsubid, refclassid::regclass, case when refclassid = 'pg_namespace'::regclass then refobjid::regnamespace::text else refobjid::regclass::text end as ref, refobjsubid, deptype from pg_depend where objid in ('p'::regclass,'p1'::regclass,'h'::regclass, 'l1'::regclass) order by 1,2,3,4,5;
select inhrelid::regclass, inhparent::regclass, inhseqno from pg_inherits order by 1::text;
select pg_get_partkeydef('h'::regclass), pg_get_partition_constraintdef('p1'::regclass), pg_get_partition_constraintdef('l1'::regclass), pg_get_partition_constraintdef('ld'::regclass), pg_get_partition_constraintdef('pd'::regclass);
select pg_get_partition_constraintdef('h0'::regclass) like 'satisfies_hash_partition(%';
select attname, attnum, attislocal, attinhcount, attnotnull from pg_attribute where attrelid = 'p1'::regclass and attnum > 0;
\d+ p
\d+ p1
\d l
\d+ ld
\d+ h
create table e1 (a int) partition by range (a, a+1);
create table e2 (a int) partition by list (a, a);
create table e3 (a int) partition by range (b);
create table e4 (a int) partition by range (xmin);
create table e5 (a int) partition by range ((1));
create table e6 (a int) partition by foo (a);
create table e7 (a int) partition by range ((random()));
create unlogged table e8 (a int) partition by range (a);
create table e9 (a point) partition by range (a);
create table e10 (a text) partition by range (a collate "C");
\d e10
create table e10a partition of e10 for values from ('a') to ('z');
create table x partition of p1 for values from (1) to (2);
create table y (a int);
create table y1 partition of y for values from (1) to (2);
create table p4 partition of p for values in (1);
create table p5 partition of p for values from (1, 2) to (3);
create table p6 partition of p for values from (30) to (20);
create table p7 partition of p for values from (minvalue) to (0);
create table p8 partition of p for values from (maxvalue) to (maxvalue);
create table p9 partition of p for values from (null) to (100);
create table pa partition of p for values from ('x') to (100);
create table pb partition of p for values from (1+1) to (b);
create table h3 partition of h default;
create table h4 partition of h for values with (modulus 0, remainder 1);
create table h5 partition of h for values with (modulus 2, remainder 2);
create table l3 partition of l for values in (4) partition by list (a);
create table l3a partition of l3 for values in (4);
\d+ l3a
select pg_get_partition_constraintdef('l3a'::regclass);
create table m (a int, b int, c text) partition by range (a, b);
create table m1 partition of m for values from (1, minvalue) to (1, maxvalue);
create table m2 partition of m for values from (2, 10) to (3, 0);
create table m3 partition of m for values from (5, 5) to (5, 10);
create table m4 partition of m for values from (minvalue, minvalue) to (1, minvalue);
create table m5 partition of m for values from (1, maxvalue) to (2, 10);
select relname, pg_get_partition_constraintdef(oid) from pg_class where relname like 'm_' order by 1;
create table m6 partition of m for values from (4, 0) to (5, 6);
create table m7 partition of m for values from (minvalue, 1) to (1, 2);
drop table p;
select relname from pg_class where relname like 'p_' order by 1;
drop table l1;
\d l
create schema part2;
set search_path = part2;
create table p (a int, b text) partition by range (a);
create table p1 partition of p for values from (1) to (10);
create table p2 partition of p for values from (10) to (20) partition by list (b);
create table p2a partition of p2 for values in ('a', 'b');
create table p2b partition of p2 for values in ('c');
insert into p values (1, 'x'), (5, 'y'), (10, 'a'), (11, 'c');
insert into p values (25, 'x');
insert into p values (12, 'z');
insert into p values (null, 'z');
insert into p1 values (12, 'z');
insert into p1 values (2, 'q') returning *, tableoid::regclass;
insert into p values (3, 'r') returning *, tableoid::regclass;
select tableoid::regclass, * from p order by a, b;
select * from p2;
select * from only p;
explain (costs off) select * from p;
explain (costs off) select * from p where a > 5;
explain select * from p;
explain (costs off) select * from p2 where b = 'a';
explain (verbose, costs off) select a from p;
update p set b = b || '!' where a < 10;
select tableoid::regclass, * from p order by a, b;
update p set a = a + 10 where a = 1;
select tableoid::regclass, * from p order by a, b;
update p set b = 'b' where b = 'c';
select tableoid::regclass, * from p order by a, b;
update p1 set a = 50;
update p set a = 50;
delete from p where a = 10;
select tableoid::regclass, * from p order by a, b;
explain (costs off) update p set b = 'x';
explain (costs off) delete from p where a = 1;
create table h (a int, b text) partition by hash (a);
create table h0 partition of h for values with (modulus 3, remainder 0);
create table h1 partition of h for values with (modulus 3, remainder 1);
create table h2 partition of h for values with (modulus 3, remainder 2);
insert into h select g, g::text from generate_series(1, 20) g;
select tableoid::regclass, count(*) from h group by 1 order by 1;
select tableoid::regclass, a from h where a < 8 order by a;
create table l (a text) partition by list (a);
create table l1 partition of l for values in ('x', 'y');
create table ld partition of l default;
insert into l values ('x'), ('z'), (null);
select tableoid::regclass, * from l order by 1, 2;
create table l2 partition of l for values in ('z');
create table l3 partition of l for values in ('w');
copy p from stdin;
4	copy
15	b
\.
copy p from stdin;
99	bad
\.
select tableoid::regclass, * from p order by a, b;
create table e (a int) partition by range (a);
insert into e values (1);
select * from e;
explain (costs off) select * from e;
truncate p;
select count(*) from p;
insert into h0 values (1);
insert into h0 values (3);
create schema part3;
set search_path = part3;
create table p (a int not null, b text, check (a > 0)) partition by range (a);
create table p1 partition of p for values from (1) to (10);
create table t (a int not null, b text, check (a > 0));
insert into t values (15, 'x'), (16, 'y');
alter table p attach partition t for values from (10) to (20);
\d+ p
\d+ t
select attname, attislocal, attinhcount from pg_attribute where attrelid = 't'::regclass and attnum > 0;
select conname, conislocal, coninhcount, contype from pg_constraint where conrelid = 't'::regclass order by 1;
select classid::regclass, objid::regclass, refobjid::regclass, deptype from pg_depend where objid = 't'::regclass and refclassid = 'pg_class'::regclass;
insert into p values (12, 'z');
select tableoid::regclass, * from p order by a;
create table bad (a int not null, b text, check (a > 0));
insert into bad values (5, 'q');
alter table p attach partition bad for values from (20) to (30);
alter table p attach partition bad for values from (5) to (6);
create table bad2 (a int, b text, c int);
alter table p attach partition bad2 for values from (40) to (50);
create table bad3 (a int, b int);
alter table p attach partition bad3 for values from (40) to (50);
create table bad4 (a int, b text);
alter table p attach partition bad4 for values from (40) to (50);
alter table p attach partition p1 for values from (40) to (50);
alter table t attach partition bad for values from (40) to (50);
alter table p attach partition nosuch for values from (40) to (50);
alter table p attach partition bad for values in (1);
create table pd partition of p default;
insert into pd values (35, 'd');
create table c (a int not null, b text, check (a > 0));
alter table p attach partition c for values from (30) to (40);
alter table p detach partition t;
\d+ t
select relispartition, relpartbound from pg_class where relname = 't';
select attname, attislocal, attinhcount from pg_attribute where attrelid = 't'::regclass and attnum > 0;
select conname, conislocal, coninhcount from pg_constraint where conrelid = 't'::regclass order by 1;
alter table p detach partition t;
alter table p detach partition pd;
select partdefid::regclass from pg_partitioned_table;
alter table p attach partition pd default;
select partdefid::regclass from pg_partitioned_table;
alter table p add column c int;
alter table p alter column c set default 5;
insert into p (a, b) values (2, 'w');
select * from p order by a;
\d p1
alter table p drop column c;
alter table p add constraint pos check (a < 100);
\d+ p1
insert into p values (200, 'big');
alter table p drop constraint pos;
alter table only p1 add column z int;
alter table p1 drop column a;
alter table p1 alter column a type bigint;
alter table p rename to pp;
alter table pp rename column b to bb;
\d+ pp
drop table pp;
select relname from pg_class where relname in ('p1', 'pd', 't', 'pp');
create schema part4;
set search_path = part4;
create table q (a int, b int, c text) partition by range (a);
create table q1 partition of q for values from (1) to (10);
create index on q1 (c);
create index on q (b);
create unique index on q (a);
create index on q (c);
create index qexpr on q ((b + 1)) where c is not null;
create table q2 partition of q for values from (10) to (20) partition by list (b);
create table q2a partition of q2 for values in (1, 2);
select c.relname, c.relkind, c.relam, c.relpages, c.reltuples, c.relhasindex, c.relispartition, c.relfilenode<>0, c.relhassubclass, i.indisvalid, i.indisready, i.indislive, i.indisunique from pg_class c join pg_index i on i.indexrelid = c.oid where c.relname like 'q%' order by 1;
select inhrelid::regclass, inhparent::regclass, inhseqno from pg_inherits where inhrelid in (select oid from pg_class where relkind in ('i', 'I')) order by inhrelid::regclass::text collate "C";
select objid::regclass, refobjid::regclass, refobjsubid, deptype from pg_depend where classid = 'pg_class'::regclass and objid in (select oid from pg_class where relname like 'q%' and relkind in ('i','I')) order by objid::regclass::text collate "C", refobjid::regclass::text collate "C", refobjsubid, deptype;
select relname, relhasindex from pg_class where relname in ('q','q1','q2', 'q2a') order by 1;
\d q
\d q1
\d q2
\d q2a
\d q_b_idx
\d+ q_b_idx
\d q1_b_idx
insert into q values (1, 1, 'x'), (11, 2, 'y');
insert into q values (1, 5, 'z');
select pg_get_indexdef('q_b_idx'::regclass), pg_get_indexdef('qexpr'::regclass), pg_get_indexdef('q2a_expr_idx'::regclass);
create table qq (a int, b int, c text);
create index qq_b on qq (b);
alter table q attach partition qq for values from (20) to (30);
select relname, relispartition from pg_class where relname like 'qq%' order by 1;
\d qq
alter table q detach partition qq;
\d qq
select inhrelid::regclass from pg_inherits where inhrelid::regclass::text like 'qq%';
create index on only q (c, b);
select c.relname, i.indisvalid from pg_class c join pg_index i on i.indexrelid = c.oid where c.relname = 'q_c_b_idx';
drop index q_b_idx;
select relname from pg_class where relname like '%b_idx' order by 1;
create table r (a int, b int, primary key (a)) partition by range (a);
create table r1 partition of r for values from (1) to (10);
\d r
\d r1
select conname, conrelid::regclass, conindid::regclass, conparentid <> 0, conislocal, coninhcount, connoinherit from pg_constraint where contype in ('p','u') and conrelid::regclass::text like 'r%' order by 1;
insert into r values (1, 1);
insert into r values (1, 2);
create table r2 (a int, b int) partition by range (b);
alter table r2 add primary key (a);
create table r3 (a int, b int, unique (b)) partition by range (a);
create table r4 (a int) partition by range ((a + 1));
alter table r4 add unique (a);
drop table q;
drop table r;
select relname from pg_class where relname like 'q%' or relname like 'r%' order by 1;
create schema part5;
set search_path = part5;
create table pt (a int primary key, b text) partition by range (a);
create table pt1 partition of pt for values from (1) to (10);
create table pt2 partition of pt for values from (10) to (20);
insert into pt values (1, 'a'), (11, 'b');
insert into pt values (1, 'x') on conflict do nothing;
insert into pt values (1, 'x') on conflict (a) do nothing;
insert into pt values (1, 'x'), (12, 'y') on conflict (a) do update set b = excluded.b returning *, tableoid::regclass;
select tableoid::regclass, * from pt order by a;
insert into pt values (1, 'z');
\d+ pt
\d pt1
select pg_partition_root('pt1'), pg_partition_root('pt_pkey'), pg_partition_root('pt1_pkey');
select * from pg_partition_ancestors('pt1_pkey');
select relid::regclass, parentrelid::regclass, isleaf, level from pg_partition_tree('pt');
create table hh (a int, b int) partition by hash (a);
create table hh0 partition of hh for values with (modulus 2, remainder 0);
create table hh1 partition of hh for values with (modulus 2, remainder 1);
insert into hh select g, g from generate_series(1, 10) g;
select satisfies_hash_partition('hh'::regclass, 2, 0, 3), satisfies_hash_partition('hh'::regclass, 2, 1, 3);
select tableoid::regclass, a from hh order by a;
update hh set a = a + 100 where a < 3;
select tableoid::regclass, a from hh order by a;
create table ex (a int, b text) partition by list (lower(b));
create table ex1 partition of ex for values in ('a', 'b');
insert into ex values (1, 'A'), (2, 'B');
insert into ex values (3, 'C');
\d+ ex
\d+ ex1
select pg_get_partkeydef('ex'::regclass);
create table mt (a int, b int) partition by range (a, b);
create table mt1 partition of mt for values from (0, 0) to (10, 10);
create table mt2 partition of mt for values from (10, 10) to (20, maxvalue);
insert into mt values (5, 100), (10, 9), (10, 10), (15, 1000);
insert into mt values (20, 0);
select tableoid::regclass, * from mt order by a, b;
explain (costs off) select * from mt where a = 1;
explain (costs off, verbose) select a + b from mt;
explain (costs off) select count(*) from mt;
select count(*) from mt;
create schema part6;
set search_path = part6;
create table list_parted (a int) partition by list (a);
create table part_default partition of list_parted default;
\d+ part_default
insert into part_default values (null);
insert into part_default values (1);
insert into list_parted values (-1);
select tableoid::regclass, a from list_parted;
explain (costs off) select * from list_parted;
create table mlparted (a int, b int) partition by range (a, b);
create table mlparted1 (b int not null, a int not null) partition by range ((b+0));
create table mlparted11 (a int not null, b int not null);
alter table mlparted1 attach partition mlparted11 for values from (2) to (5);
alter table mlparted attach partition mlparted1 for values from (1, 2) to (1, 10);
alter table mlparted11 add constraint check_b check (b = 3);
insert into mlparted values (1, 2);
insert into mlparted values (1, 3);
select tableoid::regclass, * from mlparted;
\d+ mlparted1
create table sp (a int, b int) partition by list (a);
create table sp1 partition of sp default;
explain (costs off) select * from sp;
explain (costs off, verbose) select a + 1 from sp;
explain (costs off) update sp set b = 1;
explain (costs off) select count(*) from sp where b > 1;
create schema part7;
set search_path = part7;
CREATE TABLE parted (
	a text,
	b int NOT NULL DEFAULT 0,
	CONSTRAINT check_a CHECK (length(a) > 0)
) PARTITION BY LIST (a);

CREATE TABLE part_a PARTITION OF parted FOR VALUES IN ('a');

-- only inherited attributes (never local ones)
SELECT attname, attislocal, attinhcount FROM pg_attribute
  WHERE attrelid = 'part_a'::regclass and attnum > 0
  ORDER BY attnum;

-- able to specify column default, column constraint, and table constraint

-- first check the "column specified more than once" error
CREATE TABLE part_b PARTITION OF parted (
	b NOT NULL,
	b DEFAULT 1,
	b CHECK (b >= 0),
	CONSTRAINT check_a CHECK (length(a) > 0)
) FOR VALUES IN ('b');

CREATE TABLE part_b PARTITION OF parted (
	b NOT NULL DEFAULT 1,
	CONSTRAINT check_a CHECK (length(a) > 0),
	CONSTRAINT check_b CHECK (b >= 0)
) FOR VALUES IN ('b');
-- conislocal should be false for any merged constraints, true otherwise
SELECT conname, conislocal, coninhcount FROM pg_constraint WHERE conrelid = 'part_b'::regclass ORDER BY coninhcount DESC, conname;

-- Once check_b is added to the parent, it should be made non-local for part_b
ALTER TABLE parted ADD CONSTRAINT check_b CHECK (b >= 0);
SELECT conname, conislocal, coninhcount FROM pg_constraint WHERE conrelid = 'part_b'::regclass ORDER BY coninhcount DESC, conname;

-- Neither check_a nor check_b are droppable from part_b
ALTER TABLE part_b DROP CONSTRAINT check_a;
ALTER TABLE part_b DROP CONSTRAINT check_b;

-- And dropping it from parted should leave no trace of them on part_b, unlike
-- traditional inheritance where they will be left behind, because they would
-- be local constraints.
ALTER TABLE parted DROP CONSTRAINT check_a, DROP CONSTRAINT check_b;
SELECT conname, conislocal, coninhcount FROM pg_constraint WHERE conrelid = 'part_b'::regclass ORDER BY coninhcount DESC, conname;

-- specify PARTITION BY for a partition
CREATE TABLE fail_part_col_not_found PARTITION OF parted FOR VALUES IN ('c') PARTITION BY RANGE (c);
CREATE TABLE part_c PARTITION OF parted (b WITH OPTIONS NOT NULL DEFAULT 0) FOR VALUES IN ('c') PARTITION BY RANGE ((b));

-- create a level-2 partition
CREATE TABLE part_c_1_10 PARTITION OF part_c FOR VALUES FROM (1) TO (10);

-- check that NOT NULL and default value are inherited correctly
create table parted_notnull_inh_test (a int default 1, b int not null default 0) partition by list (a);
create table parted_notnull_inh_test1 partition of parted_notnull_inh_test (a not null, b default 1) for values in (1);
insert into parted_notnull_inh_test (b) values (null);
-- note that while b's default is overridden, a's default is preserved
\d parted_notnull_inh_test1
drop table parted_notnull_inh_test;

-- check that collations are assigned in partition bound expressions
create table parted_boolean_col (a bool, b text) partition by list(a);
create table parted_boolean_less partition of parted_boolean_col
  for values in ('foo' < 'bar');
create table parted_boolean_greater partition of parted_boolean_col
  for values in ('foo' > 'bar');
drop table parted_boolean_col;

-- check for a conflicting COLLATE clause
  partition by range (a);
-- on the partition key
-- on another column

-- check that non-matching collations for partition bound
create schema part8;
set search_path = part8;
--
-- Tests for functions providing information about partitions
--
SELECT * FROM pg_partition_tree(NULL);
SELECT * FROM pg_partition_tree(0);
SELECT * FROM pg_partition_ancestors(NULL);
SELECT * FROM pg_partition_ancestors(0);
SELECT pg_partition_root(NULL);
SELECT pg_partition_root(0);

-- Test table partition trees
CREATE TABLE ptif_test (a int, b int) PARTITION BY range (a);
CREATE TABLE ptif_test0 PARTITION OF ptif_test
  FOR VALUES FROM (minvalue) TO (0) PARTITION BY list (b);
CREATE TABLE ptif_test01 PARTITION OF ptif_test0 FOR VALUES IN (1);
CREATE TABLE ptif_test1 PARTITION OF ptif_test
  FOR VALUES FROM (0) TO (100) PARTITION BY list (b);
CREATE TABLE ptif_test11 PARTITION OF ptif_test1 FOR VALUES IN (1);
CREATE TABLE ptif_test2 PARTITION OF ptif_test
  FOR VALUES FROM (100) TO (200);
-- This partitioned table should remain with no partitions.
CREATE TABLE ptif_test3 PARTITION OF ptif_test
  FOR VALUES FROM (200) TO (maxvalue) PARTITION BY list (b);

-- Test pg_partition_root for tables
SELECT pg_partition_root('ptif_test');
SELECT pg_partition_root('ptif_test0');
SELECT pg_partition_root('ptif_test01');
SELECT pg_partition_root('ptif_test3');

-- Test index partition tree
CREATE INDEX ptif_test_index ON ONLY ptif_test (a);
CREATE INDEX ptif_test0_index ON ONLY ptif_test0 (a);
ALTER INDEX ptif_test_index ATTACH PARTITION ptif_test0_index;
CREATE INDEX ptif_test01_index ON ptif_test01 (a);
ALTER INDEX ptif_test0_index ATTACH PARTITION ptif_test01_index;
CREATE INDEX ptif_test1_index ON ONLY ptif_test1 (a);
ALTER INDEX ptif_test_index ATTACH PARTITION ptif_test1_index;
CREATE INDEX ptif_test11_index ON ptif_test11 (a);
ALTER INDEX ptif_test1_index ATTACH PARTITION ptif_test11_index;
CREATE INDEX ptif_test2_index ON ptif_test2 (a);
ALTER INDEX ptif_test_index ATTACH PARTITION ptif_test2_index;
CREATE INDEX ptif_test3_index ON ptif_test3 (a);
ALTER INDEX ptif_test_index ATTACH PARTITION ptif_test3_index;

-- Test pg_partition_root for indexes
SELECT pg_partition_root('ptif_test_index');
SELECT pg_partition_root('ptif_test0_index');
SELECT pg_partition_root('ptif_test01_index');
SELECT pg_partition_root('ptif_test3_index');

-- List all tables members of the tree
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test');
-- List tables from an intermediate level
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test0') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List from leaf table
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test01') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List from partitioned table with no partitions
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test3') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List all ancestors of root and leaf tables
SELECT * FROM pg_partition_ancestors('ptif_test01');
SELECT * FROM pg_partition_ancestors('ptif_test');
-- List all members using pg_partition_root with leaf table reference
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree(pg_partition_root('ptif_test01')) p
  JOIN pg_class c ON (p.relid = c.oid);

-- List all indexes members of the tree
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test_index');
-- List indexes from an intermediate level
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test0_index') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List from leaf index
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test01_index') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List from partitioned index with no partitions
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_test3_index') p
  JOIN pg_class c ON (p.relid = c.oid);
-- List all members using pg_partition_root with leaf index reference
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree(pg_partition_root('ptif_test01_index')) p
  JOIN pg_class c ON (p.relid = c.oid);
-- List all ancestors of root and leaf indexes
SELECT * FROM pg_partition_ancestors('ptif_test01_index');
SELECT * FROM pg_partition_ancestors('ptif_test_index');

DROP TABLE ptif_test;

-- Table that is not part of any partition tree is not listed.
CREATE TABLE ptif_normal_table(a int);
SELECT relid, parentrelid, level, isleaf
  FROM pg_partition_tree('ptif_normal_table');
SELECT * FROM pg_partition_ancestors('ptif_normal_table');
SELECT pg_partition_root('ptif_normal_table');
DROP TABLE ptif_normal_table;

-- Various partitioning-related functions return empty/NULL if passed relations
-- of types that cannot be part of a partition tree; for example, views,
CREATE VIEW ptif_test_view AS SELECT 1;
CREATE TABLE ptif_li_parent ();
CREATE TABLE ptif_li_child () INHERITS (ptif_li_parent);
SELECT * FROM pg_partition_tree('ptif_test_view');
SELECT * FROM pg_partition_tree('ptif_li_parent');
SELECT * FROM pg_partition_tree('ptif_li_child');
SELECT * FROM pg_partition_ancestors('ptif_test_view');
SELECT * FROM pg_partition_ancestors('ptif_li_parent');
SELECT * FROM pg_partition_ancestors('ptif_li_child');
SELECT pg_partition_root('ptif_test_view');
SELECT pg_partition_root('ptif_li_parent');
SELECT pg_partition_root('ptif_li_child');
DROP VIEW ptif_test_view;
DROP TABLE ptif_li_parent, ptif_li_child;

-- Test about selection of arbiter indexes for partitioned tables with
-- non-valid index on the parent table
CREATE TABLE pt (a int PRIMARY KEY) PARTITION BY RANGE (a);
CREATE TABLE p1 PARTITION OF pt FOR VALUES FROM (1) to (2) PARTITION BY RANGE (a);
CREATE TABLE p1_1 PARTITION OF p1 FOR VALUES FROM (1) TO (2);
CREATE UNIQUE INDEX ON ONLY p1 (a);
INSERT INTO p1 VALUES (1) ON CONFLICT (a) DO NOTHING;
