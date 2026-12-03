-- P1-173: toast. reloptions, namespace/duplicate errors, VACUUM leftovers
CREATE TABLE rt1 (s varchar) WITH (toast.autovacuum_vacuum_cost_delay = 23, fillfactor = 40);
SELECT reloptions FROM pg_class WHERE oid = 'rt1'::regclass;
SELECT reloptions FROM pg_class WHERE oid = (SELECT reltoastrelid FROM pg_class WHERE oid = 'rt1'::regclass);
ALTER TABLE rt1 SET (toast.autovacuum_vacuum_cost_delay = 24, toast.vacuum_index_cleanup = yes);
SELECT reloptions FROM pg_class WHERE oid = (SELECT reltoastrelid FROM pg_class WHERE oid = 'rt1'::regclass);
ALTER TABLE rt1 RESET (toast.autovacuum_vacuum_cost_delay);
SELECT reloptions FROM pg_class WHERE oid = (SELECT reltoastrelid FROM pg_class WHERE oid = 'rt1'::regclass);
ALTER TABLE rt1 SET (toast.fillfactor = 40);
CREATE TABLE rt2 (i int) WITH (toast.not_existing = 1);
CREATE TABLE rt2 (i int) WITH (nope.fillfactor = 1);
CREATE TABLE rt2 (i int) WITH (fillfactor = 30, fillfactor = 40);
CREATE TABLE rt2 (s text) WITH (toast.vacuum_truncate = false, toast.vacuum_truncate = true);
CREATE INDEX rt1_idx ON rt1 (s) WITH (toast.fillfactor = 30);
CREATE VIEW rtv WITH (toast.security_barrier = true) AS SELECT 1;
ALTER TABLE rt1 SET (vacuum_index_cleanup = false);
ALTER TABLE rt1 SET (vacuum_index_cleanup = 0);
ALTER TABLE rt1 SET (vacuum_index_cleanup = auto);
ALTER TABLE rt1 SET (vacuum_index_cleanup = maybe);
ALTER TABLE rt1 SET (autovacuum_enabled = maybe);
SELECT reloptions FROM pg_class WHERE oid = 'rt1'::regclass;
CREATE TABLE rt3 AS SELECT 'x'::text AS s;
-- recursive ANALYZE
CREATE FUNCTION rt_do_analyze() RETURNS INT VOLATILE LANGUAGE SQL
	AS 'ANALYZE rt4; SELECT 1;';
CREATE FUNCTION rt_wrap(int) RETURNS INT IMMUTABLE LANGUAGE SQL
	AS 'SELECT $1 FROM public.rt_do_analyze()';
CREATE TABLE rt4 (i int);
CREATE INDEX ON rt4 (rt_wrap(i));
INSERT INTO rt4 VALUES (1), (2);
ANALYZE rt4;
-- temp table, parallel vacuum
CREATE TEMPORARY TABLE rt_tmp (a int PRIMARY KEY);
CREATE INDEX rt_tmp_idx1 ON rt_tmp (a);
VACUUM (PARALLEL 1, FULL FALSE) rt_tmp;
VACUUM (PARALLEL 0) rt_tmp;
-- partitions and children follow the parent
CREATE TABLE rp (a int) PARTITION BY LIST (a);
CREATE TABLE rp1 PARTITION OF rp FOR VALUES IN (1);
CREATE TABLE rp2 PARTITION OF rp FOR VALUES IN (2);
INSERT INTO rp VALUES (1), (1), (2);
ANALYZE rp;
SELECT reltuples, relpages FROM pg_class WHERE oid = 'rp'::regclass;
SELECT reltuples FROM pg_class WHERE oid = 'rp1'::regclass;
CREATE ROLE rt_role;
SET ROLE rt_role;
VACUUM rp;
ANALYZE rp;
VACUUM ONLY rp;
RESET ROLE;
DROP ROLE rt_role;
