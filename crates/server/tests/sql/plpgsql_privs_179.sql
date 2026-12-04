-- P1-216: plpgsql + privileges sweep from the 179 run.

-- maintenance operations run index expressions as the table owner
CREATE ROLE p216_owner;
CREATE ROLE p216_maint;
GRANT pg_maintain TO p216_maint;
CREATE FUNCTION p216_ifun(int) RETURNS int AS $$
BEGIN
	ASSERT current_user = 'p216_owner',
		format('p216_ifun(%s) called by %s', $1, current_user);
	RETURN $1;
END;
$$ LANGUAGE plpgsql IMMUTABLE;
CREATE TABLE p216_tab (a int);
ALTER TABLE p216_tab OWNER TO p216_owner;
INSERT INTO p216_tab VALUES (1), (2), (3);
CREATE INDEX p216_idx ON p216_tab ((p216_ifun(a) + p216_ifun(0)))
	WHERE p216_ifun(a + 10) > p216_ifun(10);
REINDEX TABLE p216_tab;
REINDEX INDEX p216_idx;
DROP INDEX p216_idx;
CREATE INDEX p216_cidx ON p216_tab ((p216_ifun(a) + p216_ifun(0)));
CLUSTER p216_tab USING p216_cidx;
ANALYZE p216_tab;
VACUUM FULL p216_tab;
DROP INDEX p216_cidx;
CREATE INDEX p216_brin ON p216_tab USING brin ((p216_ifun(a) + p216_ifun(0)));
SELECT brin_summarize_range('p216_brin', 0);
DROP TABLE p216_tab;

-- a refresh is security-restricted: no WITH HOLD cursors, temp tables,
-- deferred triggers or temp types, and the search path is pg_catalog only
SET SESSION AUTHORIZATION p216_owner;
CREATE FUNCTION p216_mv_action() RETURNS bool LANGUAGE sql AS
	'DECLARE c CURSOR WITH HOLD FOR SELECT 1; SELECT true';
CREATE MATERIALIZED VIEW p216_mv AS SELECT p216_mv_action() WITH NO DATA;
REFRESH MATERIALIZED VIEW p216_mv;
CREATE OR REPLACE FUNCTION p216_mv_action() RETURNS bool LANGUAGE sql AS
	'CREATE TEMP TABLE p216_t (a int); SELECT true';
REFRESH MATERIALIZED VIEW p216_mv;
CREATE OR REPLACE FUNCTION p216_mv_action() RETURNS bool LANGUAGE sql AS
	'CREATE DOMAIN pg_temp.p216_dom AS pg_catalog.int4; SELECT true';
REFRESH MATERIALIZED VIEW p216_mv;
CREATE OR REPLACE FUNCTION p216_mv_action() RETURNS bool LANGUAGE sql AS
	'CREATE TYPE pg_temp.p216_enum AS ENUM (''x''); SELECT true';
REFRESH MATERIALIZED VIEW p216_mv;
CREATE TABLE p216_trojan ();
CREATE FUNCTION p216_trojan_fn() RETURNS trigger LANGUAGE plpgsql AS
	'BEGIN RETURN NULL; END';
CREATE CONSTRAINT TRIGGER t AFTER INSERT ON p216_trojan
	INITIALLY DEFERRED FOR EACH ROW EXECUTE PROCEDURE p216_trojan_fn();
CREATE OR REPLACE FUNCTION p216_mv_action() RETURNS bool LANGUAGE sql AS
	'INSERT INTO public.p216_trojan DEFAULT VALUES; SELECT true';
REFRESH MATERIALIZED VIEW p216_mv;
-- a partial unique index whose predicate folds to true is usable
CREATE FUNCTION p216_pred(int) RETURNS int IMMUTABLE LANGUAGE sql AS 'SELECT 1';
CREATE MATERIALIZED VIEW p216_mv2 AS SELECT 1 AS c;
CREATE UNIQUE INDEX ON p216_mv2 (c) WHERE p216_pred(1) > 0;
RESET SESSION AUTHORIZATION;
REFRESH MATERIALIZED VIEW CONCURRENTLY p216_mv2;
DROP OWNED BY p216_owner;

-- MAINTAIN is enough for REINDEX and REFRESH; REINDEX SCHEMA needs
-- ownership or pg_maintain
CREATE SCHEMA p216_sch;
CREATE TABLE p216_sch.t (a int);
CREATE INDEX ON p216_sch.t (a);
CREATE MATERIALIZED VIEW p216_sch.mv AS SELECT 1 AS a;
CREATE ROLE p216_m1;
GRANT MAINTAIN ON p216_sch.t, p216_sch.mv TO p216_m1;
GRANT USAGE ON SCHEMA p216_sch TO p216_m1;
SET ROLE p216_m1;
REINDEX TABLE p216_sch.t;
REFRESH MATERIALIZED VIEW p216_sch.mv;
REINDEX SCHEMA p216_sch;
RESET ROLE;
SET ROLE p216_maint;
REINDEX SCHEMA p216_sch;
RESET ROLE;
DROP SCHEMA p216_sch CASCADE;
DROP ROLE p216_m1;
DROP ROLE p216_maint;
DROP ROLE p216_owner;

-- error details show only the columns the user may see
CREATE ROLE p216_u;
CREATE TABLE p216_t1 (c1 int, c2 int, c3 int check (c3 < 5), primary key (c1, c2));
GRANT SELECT (c1) ON p216_t1 TO p216_u;
GRANT INSERT (c1, c2, c3) ON p216_t1 TO p216_u;
GRANT UPDATE (c1, c2, c3) ON p216_t1 TO p216_u;
INSERT INTO p216_t1 VALUES (1, 1, 1);
SET SESSION AUTHORIZATION p216_u;
INSERT INTO p216_t1 (c1, c2) VALUES (1, 1);
INSERT INTO p216_t1 (c1, c2) VALUES (null, null);
INSERT INTO p216_t1 (c3) VALUES (null);
INSERT INTO p216_t1 (c1) VALUES (5);
RESET SESSION AUTHORIZATION;
DROP TABLE p216_t1;
DROP ROLE p216_u;

-- USAGE on a trusted language
CREATE ROLE p216_lang;
REVOKE USAGE ON LANGUAGE sql FROM PUBLIC;
SET SESSION AUTHORIZATION p216_lang;
CREATE FUNCTION p216_f(int) RETURNS int AS 'select 2 * $1;' LANGUAGE sql;
RESET SESSION AUTHORIZATION;
GRANT USAGE ON LANGUAGE sql TO PUBLIC;
DROP ROLE p216_lang;

-- ALTER DATABASE OWNER from procedural code is seen by pg_database_owner
CREATE ROLE p216_grp;
CREATE ROLE p216_member;
GRANT p216_grp TO p216_member;
BEGIN;
DO $$BEGIN EXECUTE format('ALTER DATABASE %I OWNER TO p216_grp', current_catalog); END$$;
SELECT pg_has_role('p216_member', 'pg_database_owner', 'MEMBER') AS mem;
ROLLBACK;
DROP ROLE p216_member;
DROP ROLE p216_grp;

-- DROP OWNED drops large objects
CREATE ROLE p216_lo;
SELECT lo_create(216216);
ALTER LARGE OBJECT 216216 OWNER TO p216_lo;
DROP OWNED BY p216_lo;
SELECT count(*) FROM pg_largeobject_metadata WHERE oid = 216216;
DROP ROLE p216_lo;

-- polymorphic outputs resolved from a range
CREATE FUNCTION p216_duplic(in i anycompatiblerange, out j anycompatible, out k anycompatiblearray) AS $$
BEGIN
  j := lower(i);
  k := array[lower(i), upper(i)];
  RETURN;
END$$ LANGUAGE plpgsql;
SELECT * FROM p216_duplic(int4range(42, 49));
DROP FUNCTION p216_duplic(anycompatiblerange);

-- FETCH LAST on a NO SCROLL cursor
CREATE FUNCTION p216_sc() RETURNS setof integer AS $$
DECLARE
  c no scroll cursor for select f1 from int4_tbl;
  x integer;
BEGIN
  OPEN c;
  FETCH LAST FROM c INTO x;
  WHILE found LOOP
    RETURN NEXT x;
    FETCH PRIOR FROM c INTO x;
  END LOOP;
  CLOSE c;
END;
$$ LANGUAGE plpgsql;
SELECT * FROM p216_sc();
DROP FUNCTION p216_sc();

-- a composite variable returned from a scalar function is cast through text
CREATE TYPE p216_ct AS (x int, y varchar);
CREATE FUNCTION p216_compos() RETURNS int AS $$
DECLARE
  v p216_ct;
BEGIN
  v := (1, 'hello');
  RETURN v;
END;
$$ LANGUAGE plpgsql;
SELECT p216_compos();
DROP FUNCTION p216_compos();
DROP TYPE p216_ct;

-- transition tables: visible to EXPLAIN in a trigger, not a DML target,
-- and not storable in a view
CREATE TABLE p216_base (id int, val text);
CREATE FUNCTION p216_trig() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
  t text := '';
  l text;
BEGIN
  FOR l IN EXECUTE $q$ EXPLAIN (COSTS off, VERBOSE on) SELECT * FROM newtable $q$ LOOP
    t := t || l || E'\n';
  END LOOP;
  RAISE INFO '%', t;
  RETURN NULL;
END;
$$;
CREATE TRIGGER p216_trg AFTER INSERT ON p216_base
  REFERENCING NEW TABLE AS newtable FOR EACH STATEMENT EXECUTE PROCEDURE p216_trig();
INSERT INTO p216_base VALUES (1, 'One');
DROP TRIGGER p216_trg ON p216_base;
CREATE OR REPLACE FUNCTION p216_trig() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  INSERT INTO newtable VALUES (1, 'x');
  RETURN NULL;
END;
$$;
CREATE TRIGGER p216_trg AFTER INSERT ON p216_base
  REFERENCING NEW TABLE AS newtable FOR EACH STATEMENT EXECUTE PROCEDURE p216_trig();
INSERT INTO p216_base VALUES (2, 'Two');
DROP TRIGGER p216_trg ON p216_base;
CREATE OR REPLACE FUNCTION p216_trig() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  EXECUTE 'CREATE VIEW p216_v AS SELECT * FROM newtable';
  RETURN NULL;
END;
$$;
CREATE TRIGGER p216_trg AFTER INSERT ON p216_base
  REFERENCING NEW TABLE AS newtable FOR EACH STATEMENT EXECUTE PROCEDURE p216_trig();
INSERT INTO p216_base VALUES (3, 'Three');
DROP TABLE p216_base;
DROP FUNCTION p216_trig();
