-- P1-212: REINDEX (TABLESPACE) / SYSTEM / DATABASE, tablespace odds and ends,
-- subscription stats and server dependencies.
SET allow_in_place_tablespaces = true;
CREATE TABLESPACE sr_ts LOCATION '';
CREATE TABLE sr_t (a bigint, t text);
INSERT INTO sr_t SELECT g, repeat('x', 3000) FROM generate_series(1, 20) g;
CREATE INDEX sr_t_idx ON sr_t (a);
CREATE INDEX sr_t_idx2 ON sr_t (t);

REINDEX (TABLESPACE sr_ts) TABLE pg_am;
REINDEX (TABLESPACE sr_ts) TABLE pg_authid;
REINDEX (TABLESPACE sr_ts) INDEX pg_toast.pg_toast_1262_index;
REINDEX (TABLESPACE pg_global) INDEX sr_t_idx;
REINDEX (TABLESPACE pg_global) INDEX CONCURRENTLY sr_t_idx;
REINDEX (TABLESPACE sr_ts) TABLE CONCURRENTLY pg_am;
REINDEX (TABLESPACE nosuch) TABLE sr_t;
BEGIN;
REINDEX (TABLESPACE sr_ts) INDEX sr_t_idx;
ROLLBACK;
SELECT c.relname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND s.spcname = 'sr_ts' ORDER BY 1;
REINDEX (TABLESPACE sr_ts) TABLE sr_t;
SELECT c.relname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND s.spcname = 'sr_ts' ORDER BY 1;
REINDEX (TABLESPACE pg_default) INDEX sr_t_idx;
REINDEX (TABLESPACE sr_ts, CONCURRENTLY) INDEX sr_t_idx;
SELECT c.relname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND s.spcname = 'sr_ts' ORDER BY 1;
SELECT count(*) FROM sr_t WHERE a > 5;

CREATE SCHEMA sr_s;
CREATE TABLE sr_s.x (a int PRIMARY KEY);
REINDEX (TABLESPACE sr_ts) SCHEMA sr_s;
REINDEX (TABLESPACE sr_ts) SCHEMA pg_catalog;
REINDEX (TABLESPACE sr_ts, CONCURRENTLY) SCHEMA pg_catalog;
REINDEX SYSTEM CONCURRENTLY;
REINDEX SYSTEM nosuchdb;
REINDEX SYSTEM;
REINDEX DATABASE;
REINDEX (TABLESPACE sr_ts) DATABASE;
SELECT count(*) FROM pg_class WHERE relname = 'pg_class';

-- partitioned tables follow the parent's tablespace
CREATE TABLE sr_p (a int) PARTITION BY LIST (a);
SET default_tablespace TO pg_global;
CREATE TABLE sr_p0 PARTITION OF sr_p FOR VALUES IN (0);
RESET default_tablespace;
ALTER TABLE sr_p SET TABLESPACE sr_ts;
SET default_tablespace TO pg_global;
CREATE TABLE sr_p1 PARTITION OF sr_p FOR VALUES IN (1);
CREATE TABLE sr_p2 PARTITION OF sr_p FOR VALUES IN (2) PARTITION BY LIST (a);
RESET default_tablespace;
CREATE INDEX sr_p_idx ON sr_p (a);
ALTER INDEX sr_p_idx SET TABLESPACE sr_ts;
DROP TABLESPACE sr_ts;
CREATE TABLE sr_dflt (a int) PARTITION BY LIST (a) TABLESPACE pg_default;
SET default_tablespace TO pg_default;
CREATE TABLE sr_dflt (a int PRIMARY KEY) PARTITION BY LIST (a);
RESET default_tablespace;
SELECT c.relname, s.spcname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND c.relname LIKE 'sr_p%' ORDER BY 1;

-- CREATE TABLE AS in a tablespace
CREATE TABLE sr_ctas TABLESPACE sr_ts AS SELECT 1;
CREATE MATERIALIZED VIEW sr_mv TABLESPACE sr_ts AS SELECT 1 AS a;
SELECT c.relname, s.spcname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND c.relname IN ('sr_ctas', 'sr_mv') ORDER BY 1;

-- ALL IN TABLESPACE
ALTER TABLE ALL IN TABLESPACE sr_ts SET TABLESPACE pg_default;
ALTER MATERIALIZED VIEW ALL IN TABLESPACE sr_ts SET TABLESPACE pg_default;
ALTER INDEX ALL IN TABLESPACE sr_ts SET TABLESPACE pg_default;
ALTER TABLE ALL IN TABLESPACE sr_ts SET TABLESPACE pg_default;
ALTER TABLE ALL IN TABLESPACE sr_ts SET TABLESPACE pg_global;
ALTER SEQUENCE ALL IN TABLESPACE sr_ts SET TABLESPACE pg_default;
SELECT c.relname, s.spcname FROM pg_class c, pg_tablespace s
  WHERE c.reltablespace = s.oid AND c.relname LIKE 'sr_%' ORDER BY 1;
DROP TABLE sr_p, sr_ctas;
DROP MATERIALIZED VIEW sr_mv;
DROP TABLE sr_t, sr_s.x;
DROP SCHEMA sr_s;
DROP TABLESPACE sr_ts;

-- subscriptions
CREATE ROLE sr_sub_user LOGIN SUPERUSER;
SET SESSION AUTHORIZATION sr_sub_user;
SET client_min_messages TO warning;
CREATE SUBSCRIPTION sr_sub CONNECTION 'dbname=sr_nosuchdb' PUBLICATION p WITH (connect = false);
RESET client_min_messages;
SELECT subname, stats_reset IS NULL AS never_reset FROM pg_stat_subscription_stats WHERE subname = 'sr_sub';
SELECT pg_stat_reset_subscription_stats(oid) FROM pg_subscription WHERE subname = 'sr_sub';
SELECT subname, stats_reset IS NULL AS never_reset FROM pg_stat_subscription_stats WHERE subname = 'sr_sub';
ALTER SUBSCRIPTION sr_sub SET (slot_name = NONE);
DROP SUBSCRIPTION sr_sub;

-- GRANT on tablespaces
CREATE ROLE sr_ts_user LOGIN;
CREATE TABLESPACE sr_ts2 LOCATION '';
SET SESSION AUTHORIZATION sr_ts_user;
CREATE TABLE sr_u (i int) TABLESPACE sr_ts2;
RESET SESSION AUTHORIZATION;
GRANT CREATE ON TABLESPACE sr_ts2 TO sr_ts_user;
SELECT spcacl FROM pg_tablespace WHERE spcname = 'sr_ts2';
SET SESSION AUTHORIZATION sr_ts_user;
CREATE TABLE sr_u (i int) TABLESPACE sr_ts2;
DROP TABLE sr_u;
RESET SESSION AUTHORIZATION;
DROP ROLE sr_ts_user;
REVOKE ALL ON TABLESPACE sr_ts2 FROM sr_ts_user;
DROP TABLESPACE sr_ts2;
DROP ROLE sr_ts_user;

RESET SESSION AUTHORIZATION;
DROP ROLE sr_sub_user;
