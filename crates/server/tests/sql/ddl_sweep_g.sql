-- P1-241: system-class checks, array type rename, ONLY drop column on partitioned, concurrent detach, view updatability/defaults

CREATE TABLE pg_catalog.new_system_table();
CREATE TABLE new_system_table(id serial primary key, othercol text);
ALTER TABLE new_system_table SET SCHEMA pg_catalog;
ALTER TABLE new_system_table SET SCHEMA public;
ALTER TABLE new_system_table SET SCHEMA pg_catalog;
ALTER TABLE new_system_table SET SCHEMA pg_catalog;
ALTER TABLE new_system_table RENAME TO old_system_table;
CREATE INDEX old_system_table__othercol ON old_system_table (othercol);
INSERT INTO old_system_table(othercol) VALUES ('somedata'), ('otherdata');
UPDATE old_system_table SET id = -id;
DELETE FROM old_system_table WHERE othercol = 'somedata';
TRUNCATE old_system_table;
ALTER TABLE old_system_table DROP CONSTRAINT new_system_table_pkey;
ALTER TABLE old_system_table DROP COLUMN othercol;
DROP TABLE old_system_table;


CREATE TABLE attmp_array (id int);
CREATE TABLE attmp_array2 (id int);
ALTER TABLE attmp_array2 RENAME TO _attmp_array;
SELECT typname FROM pg_type WHERE oid = 'attmp_array[]'::regtype;
SELECT typname FROM pg_type WHERE oid = '_attmp_array[]'::regtype;
DROP TABLE _attmp_array;
DROP TABLE attmp_array;
CREATE TABLE attmp_array (id int);
ALTER TABLE attmp_array RENAME TO _attmp_array;
SELECT typname FROM pg_type WHERE oid = '_attmp_array[]'::regtype;


CREATE TABLE list_parted2_a4 (a int, b char) PARTITION BY LIST (a);
CREATE TABLE part_2_a4 (LIKE list_parted2_a4);
ALTER TABLE list_parted2_a4 ATTACH PARTITION part_2_a4 FOR VALUES IN (2);
ALTER TABLE ONLY list_parted2_a4 DROP COLUMN b;
ALTER TABLE part_2_a4 DROP COLUMN b;
ALTER TABLE part_2_a4 RENAME COLUMN b to c;
ALTER TABLE part_2_a4 ALTER COLUMN b TYPE text;
ALTER TABLE ONLY list_parted2_a4 ALTER b SET NOT NULL;
ALTER TABLE ONLY list_parted2_a4 ADD CONSTRAINT check_b CHECK (b <> 'zz');
ALTER TABLE list_parted2_a4 ALTER b SET NOT NULL;
ALTER TABLE ONLY list_parted2_a4 ALTER b DROP NOT NULL;
ALTER TABLE list_parted2_a4 ADD CONSTRAINT check_b CHECK (b <> 'zz');
ALTER TABLE ONLY list_parted2_a4 DROP CONSTRAINT check_b;
ALTER TABLE list_parted2_a4 ALTER b SET NOT NULL, ADD CONSTRAINT check_a2 CHECK (a > 0);
ALTER TABLE part_2_a4 ALTER b DROP NOT NULL;
ALTER TABLE part_2_a4 DROP CONSTRAINT check_a2;
ALTER TABLE list_parted2_a4 add constraint check_b2 check (b <> 'zz') NO INHERIT;


CREATE TABLE regular_table_a5 (a int);
ALTER TABLE regular_table_a5 DETACH PARTITION any_name CONCURRENTLY;
ALTER TABLE regular_table_a5 DETACH PARTITION any_name FINALIZE;
	a int
) PARTITION BY RANGE(a);
CREATE TABLE part_rp_a5 PARTITION OF range_parted2_a5 FOR VALUES FROM (0) to (100);
BEGIN;
-- doesn't work in a partition block
ALTER TABLE range_parted2_a5 DETACH PARTITION part_rp_a5 CONCURRENTLY;
COMMIT;
CREATE TABLE part_rpd_a5 PARTITION OF range_parted2_a5 DEFAULT;
-- doesn't work if there's a default partition
ALTER TABLE range_parted2_a5 DETACH PARTITION part_rp_a5 CONCURRENTLY;
-- doesn't work for the default partition
ALTER TABLE range_parted2_a5 DETACH PARTITION part_rpd_a5 CONCURRENTLY;
DROP TABLE part_rpd_a5;
-- works fine
ALTER TABLE range_parted2_a5 DETACH PARTITION part_rp_a5 CONCURRENTLY;
DROP TABLE range_parted2_a5;

-- Test that hash partitions continue to work after they're concurrently
-- detached (bugs #18371, #19070)
CREATE TABLE hash_parted2_a5 (a int) PARTITION BY HASH(a);
CREATE TABLE part_hp_a5 PARTITION OF hash_parted2_a5 FOR VALUES WITH (MODULUS 2, REMAINDER 0);
ALTER TABLE hash_parted2_a5 DETACH PARTITION part_hp_a5 CONCURRENTLY;
DROP TABLE hash_parted2_a5;
INSERT INTO part_hp_a5 VALUES (1);
DROP TABLE part_hp_a5;



CREATE TABLE base_tbl_b1(a float);
CREATE VIEW rw_view1_b1 AS SELECT *, sin(a) s, a+1 p FROM base_tbl_b1;
INSERT INTO rw_view1_b1 (a) VALUES (1.1);
UPDATE rw_view1_b1 SET s = s WHERE a = 1.1;
UPDATE rw_view1_b1 SET a = a WHERE a = 1.1;
UPDATE rw_view1_b1 SET a = 2 WHERE a = 1.1;
CREATE VIEW rw_view2_b1 AS SELECT a base_a, s, s+1 t FROM rw_view1_b1;
UPDATE rw_view2_b1 SET s = s WHERE base_a = 1.1;
UPDATE rw_view2_b1 SET t = t WHERE base_a = 1.1;


CREATE TABLE base_tbl_b2 (a int PRIMARY KEY, b text DEFAULT 'Unspecified', c serial);
CREATE VIEW rw_view1_b2 AS SELECT a AS aa, b AS bb FROM base_tbl_b2;
ALTER VIEW rw_view1_b2 ALTER COLUMN bb SET DEFAULT 'View default';
MERGE INTO rw_view1_b2 t USING (VALUES (6)) AS v(a) ON t.aa = v.a
  WHEN NOT MATCHED THEN INSERT (aa) VALUES (v.a);
MERGE INTO rw_view1_b2 t USING (VALUES (7)) AS v(a) ON t.aa = v.a
  WHEN NOT MATCHED THEN INSERT (aa, bb) VALUES (v.a, DEFAULT);
SELECT * FROM base_tbl_b2;


create table base_tab_def_b3 (a int, b text default 'Table default', c text default 'Table default', d text default 'Table default', e text);
create view base_tab_def_view_b3 as select * from base_tab_def_b3;
alter view base_tab_def_view_b3 alter column b set default 'View default';
alter view base_tab_def_view_b3 alter column d set default 'View default';
create rule r as on insert to base_tab_def_view_b3 do instead insert into base_tab_def_b3 values (new.a, new.b, new.c, new.d, new.e);
insert into base_tab_def_view_b3 values (15, default, default, default, default), (16, default, default, default, default);
insert into base_tab_def_view_b3 values (17), (default);
select * from base_tab_def_b3 order by a;

