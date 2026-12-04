-- P2-4g: vacuum and portals near-pass cases (167 run).
-- VACUUM FULL of an index with 2704-byte keys that are all equal: the
-- sorted build's pivots keep a heap TID (2712 bytes on internal pages).
CREATE TABLE no_index_cleanup (i INT PRIMARY KEY, t TEXT);
CREATE INDEX no_index_cleanup_idx ON no_index_cleanup(t);
ALTER TABLE no_index_cleanup ALTER COLUMN t SET STORAGE EXTERNAL;
INSERT INTO no_index_cleanup(i, t) VALUES (generate_series(1,30), repeat('1234567890',269));
VACUUM (INDEX_CLEANUP TRUE, FULL TRUE) no_index_cleanup;
VACUUM (FULL TRUE) no_index_cleanup;
SET enable_seqscan = off;
SELECT count(*) FROM no_index_cleanup WHERE t = repeat('1234567890',269);
RESET enable_seqscan;
DROP TABLE no_index_cleanup;
-- The vacuum_truncate GUC applies when the reloption is unset.
CREATE TEMP TABLE vac_truncate_test(i INT NOT NULL, j text) WITH (autovacuum_enabled=false);
INSERT INTO vac_truncate_test VALUES (1, NULL), (NULL, NULL);
SET vacuum_truncate = false;
VACUUM (DISABLE_PAGE_SKIPPING) vac_truncate_test;
SELECT pg_relation_size('vac_truncate_test') > 0;
ALTER TABLE vac_truncate_test SET (vacuum_truncate = true);
VACUUM (DISABLE_PAGE_SKIPPING) vac_truncate_test;
SELECT pg_relation_size('vac_truncate_test') = 0;
RESET vacuum_truncate;
DROP TABLE vac_truncate_test;
-- VACUUM (PROCESS_MAIN FALSE, FULL) rewrites only the TOAST table.
CREATE TABLE vac_option_tab (a INT, t TEXT);
INSERT INTO vac_option_tab SELECT a, 't' || a FROM generate_series(1, 10) AS a;
CREATE TEMP TABLE fns AS SELECT c.relfilenode AS main, t.relfilenode AS toast
  FROM pg_class c, pg_class t WHERE c.reltoastrelid = t.oid AND c.relname = 'vac_option_tab';
VACUUM (PROCESS_MAIN FALSE, FULL) vac_option_tab;
SELECT c.relfilenode = f.main AS same_main, t.relfilenode = f.toast AS same_toast
  FROM pg_class c, pg_class t, fns f WHERE c.reltoastrelid = t.oid AND c.relname = 'vac_option_tab';
VACUUM (PROCESS_MAIN FALSE, PROCESS_TOAST FALSE, FULL) vac_option_tab;
DROP TABLE vac_option_tab, fns;
-- VACUUM FULL keeps the TOAST value IDs of values that were out of line.
CREATE TABLE vac_rewrite_toast (id int, f1 TEXT STORAGE plain);
INSERT INTO vac_rewrite_toast values (1, repeat('a', 7000));
ALTER TABLE vac_rewrite_toast ALTER COLUMN f1 SET STORAGE EXTERNAL;
INSERT INTO vac_rewrite_toast values (2, repeat('a', 7000));
CREATE TEMP TABLE chunk AS SELECT pg_column_toast_chunk_id(f1) AS id FROM vac_rewrite_toast WHERE id = 2;
VACUUM FULL vac_rewrite_toast;
SELECT id, pg_column_toast_chunk_id(f1) IS NULL AS f1_chunk_null, substr(f1, 5, 10) AS f1_data,
  pg_column_compression(f1) AS f1_comp FROM vac_rewrite_toast ORDER BY id;
SELECT pg_column_toast_chunk_id(f1) = (SELECT id FROM chunk) AS same_chunk
  FROM vac_rewrite_toast WHERE id = 2;
DROP TABLE vac_rewrite_toast, chunk;
-- FOR UPDATE/SHARE of an inheritance parent or partitioned table locks
-- the member row, and WHERE CURRENT OF finds it.
CREATE TEMP TABLE uctest(f1 int, f2 text);
INSERT INTO uctest VALUES (13, 'three'), (18, 'one');
CREATE TEMP TABLE ucchild () INHERITS (uctest);
INSERT INTO ucchild VALUES (110, 'hundred');
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest a, uctest b WHERE a.f1 = b.f1 + 5 FOR SHARE OF a;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 10 WHERE CURRENT OF c1;
SELECT f1, f2 FROM uctest ORDER BY f1;
ROLLBACK;
BEGIN;
DECLARE c1 CURSOR FOR SELECT * FROM uctest WHERE f1 = 110 FOR UPDATE;
FETCH 1 FROM c1;
UPDATE uctest SET f1 = f1 + 1 WHERE CURRENT OF c1;
SELECT tableoid::regclass, f1 FROM uctest ORDER BY f1;
ROLLBACK;
CREATE TABLE ucpart (a int, b text) PARTITION BY LIST (a);
CREATE TABLE ucpart1 PARTITION OF ucpart FOR VALUES IN (1);
CREATE TABLE ucpart2 PARTITION OF ucpart FOR VALUES IN (2);
INSERT INTO ucpart VALUES (1, 'x'), (2, 'y');
EXPLAIN (COSTS OFF, VERBOSE) SELECT * FROM ucpart FOR UPDATE;
EXPLAIN (COSTS OFF, VERBOSE) SELECT * FROM ucpart p, uctest u WHERE p.a = u.f1 FOR UPDATE OF p, u;
BEGIN;
DECLARE c2 CURSOR FOR SELECT * FROM ucpart ORDER BY a FOR UPDATE;
FETCH c2;
FETCH c2;
UPDATE ucpart SET b = 'z' WHERE CURRENT OF c2;
SELECT * FROM ucpart ORDER BY a;
ROLLBACK;
SELECT * FROM ucpart ORDER BY a FOR SHARE;
DROP TABLE ucpart, uctest CASCADE;
