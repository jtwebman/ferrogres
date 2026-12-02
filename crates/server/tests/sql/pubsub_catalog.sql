-- P1-112: catalog rows and dependencies of publications and subscriptions,
-- ownership (DROP OWNED, REASSIGN OWNED, DROP ROLE), cascades, partitions.
CREATE ROLE ps_owner SUPERUSER;
CREATE ROLE ps_plain;
CREATE TABLE ps_t1 (a int PRIMARY KEY, b int, c int);
CREATE TABLE ps_t2 (x int, y text);
CREATE SCHEMA ps_s1;
CREATE TABLE ps_s1.t3 (x int);
CREATE TABLE ps_parted (k int, v text) PARTITION BY RANGE (k);
CREATE TABLE ps_parted1 PARTITION OF ps_parted FOR VALUES FROM (0) TO (10);
CREATE TABLE ps_parted2 PARTITION OF ps_parted FOR VALUES FROM (10) TO (20);

CREATE PUBLICATION ps_p1 FOR TABLE ps_t1 (a, b) WHERE (a > 0), ps_t2;
CREATE PUBLICATION ps_p2 FOR TABLES IN SCHEMA ps_s1;
CREATE PUBLICATION ps_p3 FOR ALL TABLES EXCEPT (TABLE ps_t2) WITH (publish = 'insert, update');
CREATE PUBLICATION ps_p4 FOR TABLE ps_parted WITH (publish_via_partition_root = true);
CREATE PUBLICATION ps_p5 FOR TABLE ONLY ps_parted1 WITH (publish_generated_columns = stored);

SELECT pubname, puballtables, puballsequences, pubinsert, pubupdate, pubdelete, pubtruncate, pubviaroot, pubgencols
  FROM pg_publication ORDER BY pubname;
SELECT p.pubname, c.relname, pr.prexcept, pr.prqual IS NOT NULL AS has_qual, pr.prattrs
  FROM pg_publication_rel pr JOIN pg_publication p ON p.oid = pr.prpubid JOIN pg_class c ON c.oid = pr.prrelid
  ORDER BY 1, 2;
SELECT p.pubname, n.nspname FROM pg_publication_namespace pn JOIN pg_publication p ON p.oid = pn.pnpubid
  JOIN pg_namespace n ON n.oid = pn.pnnspid ORDER BY 1, 2;
SELECT pubname, schemaname, tablename, attnames, rowfilter FROM pg_publication_tables ORDER BY 1, 2, 3;
SELECT classid::regclass, refclassid::regclass, refobjsubid, deptype, count(*)
  FROM pg_depend WHERE classid IN ('pg_publication_rel'::regclass, 'pg_publication_namespace'::regclass)
  GROUP BY 1, 2, 3, 4 ORDER BY 1, 2, 3, 4;
SELECT deptype, count(*) FROM pg_shdepend WHERE classid = 'pg_publication'::regclass GROUP BY 1;
SELECT pg_relation_is_publishable('ps_t1'), pg_relation_is_publishable('ps_parted'),
       pg_relation_is_publishable('pg_class'), pg_relation_is_publishable('ps_t1_pkey');
SELECT * FROM pg_get_publication_tables('ps_p4') ORDER BY relid;
SELECT * FROM pg_get_publication_tables(ARRAY['ps_p1', 'ps_p3'], 'ps_t1'::regclass) ORDER BY pubid;
SELECT * FROM pg_get_publication_tables('nonexistent');

-- replica identity checks
UPDATE ps_t1 SET b = 1 WHERE a = 1;
UPDATE ps_t2 SET y = 'x' WHERE x = 1;
DELETE FROM ps_t2 WHERE x = 1;
INSERT INTO ps_t2 VALUES (1, 'a');
ALTER TABLE ps_t2 REPLICA IDENTITY FULL;
UPDATE ps_t2 SET y = 'x' WHERE x = 1;
ALTER PUBLICATION ps_p1 SET TABLE ps_t1 (b);
UPDATE ps_t1 SET b = 1 WHERE a = 1;
ALTER PUBLICATION ps_p1 SET TABLE ps_t1 WHERE (b > 1);
DELETE FROM ps_t1 WHERE a = 1;
ALTER PUBLICATION ps_p1 SET (publish = 'insert');
DELETE FROM ps_t1 WHERE a = 1;
UPDATE ps_parted SET v = 'q';
ALTER PUBLICATION ps_p1 SET TABLE ps_t1 (a, b);
ALTER PUBLICATION ps_p1 ADD TABLE ps_t2;
ALTER PUBLICATION ps_p1 DROP TABLE ps_t2;
ALTER PUBLICATION ps_p1 DROP TABLE ps_t2;
ALTER PUBLICATION ps_p2 ADD TABLES IN SCHEMA public;
ALTER PUBLICATION ps_p2 DROP TABLES IN SCHEMA public;
ALTER PUBLICATION ps_p2 SET TABLES IN SCHEMA public;
ALTER PUBLICATION ps_p3 SET ALL TABLES EXCEPT (TABLE ps_t1, ps_t2);
SELECT p.pubname, c.relname, pr.prexcept FROM pg_publication_rel pr JOIN pg_publication p ON p.oid = pr.prpubid
  JOIN pg_class c ON c.oid = pr.prrelid ORDER BY 1, 2;

-- DDL guards
ALTER TABLE ps_t1 DROP COLUMN b;
ALTER TABLE ps_t1 DROP COLUMN c;
ALTER TABLE ps_t1 DROP COLUMN b CASCADE;
ALTER TABLE ps_t2 SET UNLOGGED;
DROP TABLE ps_t2;
DROP SCHEMA ps_s1 CASCADE;
SELECT p.pubname, n.nspname FROM pg_publication_namespace pn JOIN pg_publication p ON p.oid = pn.pnpubid
  JOIN pg_namespace n ON n.oid = pn.pnnspid ORDER BY 1, 2;

-- ownership
ALTER PUBLICATION ps_p1 OWNER TO ps_plain;
ALTER PUBLICATION ps_p3 OWNER TO ps_plain;
ALTER PUBLICATION ps_p1 OWNER TO ps_owner;
ALTER PUBLICATION ps_p1 RENAME TO ps_p1x;
ALTER PUBLICATION ps_p1x RENAME TO ps_p4;
SELECT pubname, pg_get_userbyid(pubowner) FROM pg_publication ORDER BY 1;
DROP ROLE ps_owner;
REASSIGN OWNED BY ps_owner TO ps_plain;
DROP OWNED BY ps_plain;
SELECT count(*) FROM pg_publication;
COMMENT ON PUBLICATION ps_p4 IS 'hello';
CREATE PUBLICATION ps_p6 FOR TABLE ps_t1;
SELECT pg_describe_object(classid, objid, objsubid) FROM pg_depend
  WHERE refclassid = 'pg_publication'::regclass AND deptype = 'a' ORDER BY 1;
DROP PUBLICATION ps_p6 CASCADE;
DROP PUBLICATION IF EXISTS ps_nonexistent;
DROP PUBLICATION ps_nonexistent;
DROP PUBLICATION ps_p4, ps_p5;
DROP TABLE ps_parted;

-- subscriptions
CREATE SUBSCRIPTION ps_s CONNECTION 'host=localhost dbname=nope' PUBLICATION ps_x WITH (connect = false);
CREATE SUBSCRIPTION ps_s2 CONNECTION 'host=localhost password=pw' PUBLICATION a, b WITH (connect = false, slot_name = NONE, streaming = true, binary = true, two_phase = true, origin = none, failover = true, disable_on_error = true, run_as_owner = true, synchronous_commit = local, wal_receiver_timeout = '10s');
SELECT subname, subenabled, subbinary, substream, subtwophasestate, subdisableonerr, subpasswordrequired, subrunasowner,
       subfailover, subslotname, subsynccommit, subwalrcvtimeout, subpublications, suborigin, subskiplsn, subconninfo
  FROM pg_subscription ORDER BY 1;
SELECT deptype, count(*) FROM pg_shdepend WHERE classid = 'pg_subscription'::regclass GROUP BY 1;
ALTER SUBSCRIPTION ps_s SET (slot_name = NONE);
ALTER SUBSCRIPTION ps_s ADD PUBLICATION ps_y WITH (refresh = false);
ALTER SUBSCRIPTION ps_s DROP PUBLICATION ps_x WITH (refresh = false);
ALTER SUBSCRIPTION ps_s SET PUBLICATION ps_z WITH (refresh = false);
ALTER SUBSCRIPTION ps_s SET PUBLICATION ps_z;
ALTER SUBSCRIPTION ps_s CONNECTION 'host=otherhost';
ALTER SUBSCRIPTION ps_s SKIP (lsn = '0/1F');
ALTER SUBSCRIPTION ps_s ENABLE;
ALTER SUBSCRIPTION ps_s DISABLE;
ALTER SUBSCRIPTION ps_s RENAME TO ps_s1;
ALTER SUBSCRIPTION ps_s1 OWNER TO ps_plain;
COMMENT ON SUBSCRIPTION ps_s1 IS 'sub';
SELECT subname, pg_get_userbyid(subowner), subpublications, subconninfo, subskiplsn, obj_description(oid, 'pg_subscription') FROM pg_subscription ORDER BY 1;
SET ROLE ps_plain;
SELECT subname FROM pg_subscription ORDER BY 1;
SELECT subconninfo FROM pg_subscription;
CREATE SUBSCRIPTION ps_s3 CONNECTION 'host=x' PUBLICATION a WITH (connect = false);
RESET ROLE;
DROP ROLE ps_plain;
DROP OWNED BY ps_plain;
DROP SUBSCRIPTION ps_s1;
DROP SUBSCRIPTION ps_s2;
DROP SUBSCRIPTION IF EXISTS ps_s2;
SELECT count(*) FROM pg_subscription;
SELECT count(*) FROM pg_depend WHERE classid = 'pg_subscription'::regclass;
SELECT count(*) FROM pg_description WHERE classoid = 'pg_subscription'::regclass;
DROP ROLE ps_plain;
DROP ROLE ps_owner;
