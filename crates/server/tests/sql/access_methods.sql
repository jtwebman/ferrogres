-- P1-174: access methods made on built-in handlers; table access methods.
CREATE TABLE boxes (id int, b box);
INSERT INTO boxes SELECT i, box(point(i, i), point(i + 3, i + 2)) FROM generate_series(1, 500) i;
INSERT INTO boxes VALUES (0, NULL);
ANALYZE boxes;
CREATE ACCESS METHOD gist2 TYPE INDEX HANDLER gisthandler;
CREATE ACCESS METHOD bogus TYPE INDEX HANDLER int4in;
CREATE INDEX ON boxes USING gist2 (b);
CREATE OPERATOR CLASS box_ops DEFAULT FOR TYPE box USING gist2 AS
  OPERATOR 1 <<, OPERATOR 2 &<, OPERATOR 3 &&, OPERATOR 4 &>, OPERATOR 5 >>,
  OPERATOR 6 ~=, OPERATOR 7 @>, OPERATOR 8 <@, OPERATOR 9 &<|, OPERATOR 10 <<|,
  OPERATOR 11 |>>, OPERATOR 12 |&>,
  FUNCTION 1 gist_box_consistent(internal, box, smallint, oid, internal),
  FUNCTION 2 gist_box_union(internal, internal),
  FUNCTION 5 gist_box_penalty(internal, internal, internal),
  FUNCTION 6 gist_box_picksplit(internal, internal),
  FUNCTION 7 gist_box_same(box, box, internal);
CREATE INDEX boxes_g2 ON boxes USING gist2 (b);
SELECT pg_get_indexdef('boxes_g2'::regclass);
SELECT amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE c.relname = 'boxes_g2';
SELECT pg_indexam_has_property(a.oid, 'can_order'), pg_index_column_has_property('boxes_g2'::regclass, 1, 'distance_orderable')
  FROM pg_am a WHERE amname = 'gist2';
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT id FROM boxes WHERE b && '(10,10),(12,12)'::box ORDER BY id;
SELECT id FROM boxes WHERE b && '(10,10),(12,12)'::box ORDER BY id;
EXPLAIN (COSTS OFF) SELECT count(*) FROM boxes WHERE b IS NULL;
SELECT count(*) FROM boxes WHERE b IS NULL;
INSERT INTO boxes VALUES (1000, '(1000,1000),(1001,1001)');
SELECT id FROM boxes WHERE b @> '(1000.5,1000.5),(1000.5,1000.5)'::box;
RESET enable_seqscan;
CREATE OPERATOR FAMILY fam2 USING gist2;
DROP OPERATOR FAMILY fam2 USING gist2;
-- a hash index AM alias
CREATE ACCESS METHOD hash2 TYPE INDEX HANDLER hashhandler;
CREATE OPERATOR CLASS int4_ops2 DEFAULT FOR TYPE int4 USING hash2 AS
  OPERATOR 1 =, FUNCTION 1 hashint4(int4);
CREATE INDEX boxes_h2 ON boxes USING hash2 (id);
SET enable_seqscan = off;
EXPLAIN (COSTS OFF) SELECT b FROM boxes WHERE id = 7;
SELECT b FROM boxes WHERE id = 7;
RESET enable_seqscan;
DROP ACCESS METHOD gist2;
DROP ACCESS METHOD hash2 RESTRICT;
BEGIN;
DROP ACCESS METHOD gist2 CASCADE;
DROP ACCESS METHOD hash2 CASCADE;
COMMIT;
SELECT count(*) FROM pg_indexes WHERE tablename = 'boxes';

-- table access methods
SET default_table_access_method = '';
SET default_table_access_method = 'no such am';
SET default_table_access_method = 'btree';
SHOW default_table_access_method;
CREATE ACCESS METHOD heap2 TYPE TABLE HANDLER heap_tableam_handler;
CREATE ACCESS METHOD bogus TYPE TABLE HANDLER bthandler;
CREATE TABLE t_heap2 (a int, b text) USING heap2;
INSERT INTO t_heap2 SELECT i, repeat('x', 3000) FROM generate_series(1, 3) i;
SELECT a, length(b) FROM t_heap2 ORDER BY a;
CREATE TABLE t_as USING heap2 AS SELECT a FROM t_heap2;
CREATE MATERIALIZED VIEW mv_heap2 USING heap2 AS SELECT a FROM t_heap2;
CREATE TABLE t_fail () USING nope;
CREATE TABLE t_fail () USING btree;
CREATE TABLE parted (a int) PARTITION BY list (a) USING heap2;
CREATE TABLE parted_1 PARTITION OF parted FOR VALUES IN (1);
CREATE TABLE parted_2 PARTITION OF parted FOR VALUES IN (2) USING heap;
CREATE TABLE parted_0 (a int) PARTITION BY list (a);
CREATE TABLE parted_0_1 PARTITION OF parted_0 FOR VALUES IN (1);
BEGIN;
SET LOCAL default_table_access_method = heap2;
CREATE TABLE t_default (a int);
SELECT INTO t_selinto FROM t_heap2;
CREATE TABLE parted_0_2 PARTITION OF parted_0 FOR VALUES IN (2);
SELECT relname, amname FROM pg_class c LEFT JOIN pg_am a ON a.oid = c.relam
  WHERE relname IN ('t_default', 't_selinto', 'parted_0', 'parted_0_2') ORDER BY 1;
ROLLBACK;
SELECT c.relkind, a.amname,
       CASE WHEN c.relkind = 't' THEN 'toast for ' || (SELECT p.relname FROM pg_class p WHERE p.reltoastrelid = c.oid)
            ELSE c.relname END COLLATE "C" AS rel
  FROM pg_class c LEFT JOIN pg_am a ON a.oid = c.relam
  WHERE a.amname = 'heap2' OR c.relname LIKE 'parted%' ORDER BY 3;
SELECT pg_describe_object(classid, objid, objsubid) AS obj, deptype
  FROM pg_depend WHERE refclassid = 'pg_am'::regclass
  AND refobjid = (SELECT oid FROM pg_am WHERE amname = 'heap2') ORDER BY 1;
-- SET ACCESS METHOD
CREATE TABLE heaptable USING heap AS SELECT a, repeat(a::text, 100) r FROM generate_series(1, 9) a;
CREATE INDEX ON heaptable (a);
CREATE FUNCTION rewrite_note() RETURNS event_trigger LANGUAGE plpgsql AS $$
BEGIN
  RAISE NOTICE 'rewrite % reason %', pg_event_trigger_table_rewrite_oid()::regclass,
    pg_event_trigger_table_rewrite_reason();
END $$;
CREATE EVENT TRIGGER rw ON table_rewrite EXECUTE FUNCTION rewrite_note();
ALTER TABLE heaptable SET ACCESS METHOD heap2;
SELECT amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE c.oid = 'heaptable'::regclass;
SELECT count(a), sum(length(r)) FROM heaptable;
SET enable_seqscan = off;
SELECT a FROM heaptable WHERE a = 5;
RESET enable_seqscan;
SELECT pg_describe_object(refclassid, refobjid, refobjsubid) FROM pg_depend
  WHERE classid = 'pg_class'::regclass AND objid = 'heaptable'::regclass ORDER BY 1;
ALTER TABLE heaptable SET ACCESS METHOD heap2;
ALTER TABLE heaptable SET ACCESS METHOD DEFAULT;
SELECT pg_describe_object(refclassid, refobjid, refobjsubid) FROM pg_depend
  WHERE classid = 'pg_class'::regclass AND objid = 'heaptable'::regclass ORDER BY 1;
ALTER TABLE heaptable SET ACCESS METHOD heap2, SET ACCESS METHOD heap;
ALTER TABLE heaptable SET ACCESS METHOD nope;
ALTER TABLE heaptable SET ACCESS METHOD btree;
ALTER MATERIALIZED VIEW mv_heap2 SET ACCESS METHOD heap;
SELECT * FROM mv_heap2 ORDER BY a;
ALTER TABLE parted SET ACCESS METHOD DEFAULT;
SELECT relam FROM pg_class WHERE relname = 'parted';
ALTER TABLE parted SET ACCESS METHOD heap2;
CREATE TABLE parted_3 PARTITION OF parted FOR VALUES IN (3);
SELECT amname FROM pg_class c JOIN pg_am a ON a.oid = c.relam WHERE c.relname = 'parted_3';
DROP EVENT TRIGGER rw;
DROP ACCESS METHOD heap2;
DROP ACCESS METHOD heap2 CASCADE;
SELECT relname FROM pg_class WHERE relname IN ('t_heap2', 't_as', 'mv_heap2', 'parted', 'parted_1', 'heaptable') ORDER BY 1;
