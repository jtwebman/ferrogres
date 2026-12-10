-- P1-368: DDL then a lookup by name (text -> regclass) inside one function.
CREATE FUNCTION mk(t text) RETURNS bigint AS $$
DECLARE sz bigint;
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  EXECUTE format('CREATE INDEX %s_ii ON %s (a)', t, t);
  sz := pg_relation_size(t || '_ii');
  RETURN sz;
END $$ LANGUAGE plpgsql;
SELECT mk('d1');
SELECT mk('d2');
SELECT mk('d3');
BEGIN;
SELECT mk('d4');
SELECT mk('d5');
COMMIT;
CREATE FUNCTION rn(t text) RETURNS text AS $$
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  EXECUTE format('ALTER TABLE %s RENAME TO %s_r', t, t);
  RETURN ((t || '_r')::regclass)::text;
END $$ LANGUAGE plpgsql;
SELECT rn('r1');
SELECT rn('r2');
CREATE FUNCTION dr(t text) RETURNS int AS $$
DECLARE n int;
BEGIN
  EXECUTE format('DROP TABLE IF EXISTS %s', t);
  EXECUTE format('CREATE TABLE %s AS SELECT generate_series(1, %s) a', t, length(t));
  EXECUTE 'SELECT count(*) FROM ' || (t::regclass)::text INTO n;
  RETURN n + (SELECT count(*) FROM pg_class WHERE oid = t::regclass);
END $$ LANGUAGE plpgsql;
SELECT dr('x1');
SELECT dr('x1');
SELECT dr('xx2');
BEGIN;
SELECT dr('x1');
SELECT dr('x1');
COMMIT;
DO $$
BEGIN
  FOR i IN 1..3 LOOP
    EXECUTE format('CREATE TABLE do%s (a int)', i);
    RAISE NOTICE '%', ('do' || i)::regclass;
    EXECUTE format('ALTER TABLE do%s RENAME TO dr%s', i, i);
    RAISE NOTICE '%', ('dr' || i)::regclass;
    EXECUTE format('DROP TABLE dr%s', i);
    EXECUTE format('CREATE TABLE dr%s (a int)', i);
    RAISE NOTICE '%', pg_relation_size(('dr' || i)::regclass);
  END LOOP;
END $$;

-- P1-369: the outer statement's output sees the function's DDL.
CREATE FUNCTION mkr(t text) RETURNS regclass AS $$
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  RETURN t::regclass;
END $$ LANGUAGE plpgsql;
SELECT mkr('o1');
SELECT mkr('o2'), 'o2'::regclass;
SELECT 'o3'::regclass, mkr('o3');
BEGIN;
SELECT mkr('o4');
SELECT mkr('o5')::text;
COMMIT;
CREATE FUNCTION rnr(t text) RETURNS regclass AS $$
DECLARE r regclass;
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  r := t::regclass;
  EXECUTE format('ALTER TABLE %s RENAME TO %s_r', t, t);
  RETURN r;
END $$ LANGUAGE plpgsql;
SELECT rnr('n1');
SELECT rnr('n2'), 'n2_r'::regclass;
CREATE FUNCTION dpr(t text) RETURNS regclass AS $$
DECLARE r regclass;
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  r := t::regclass;
  EXECUTE format('DROP TABLE %s', t);
  RETURN r;
END $$ LANGUAGE plpgsql;
SELECT dpr('p1') IS NULL;
SELECT dpr('p2')::oid > 0;
SELECT dpr('p3')::text ~ '^[0-9]+$';
CREATE FUNCTION mkt() RETURNS regtype AS $$
BEGIN
  CREATE TYPE ty1 AS (a int);
  RETURN 'ty1'::regtype;
END $$ LANGUAGE plpgsql;
SELECT mkt();
SELECT mkt() IS NULL;
CREATE FUNCTION mkn() RETURNS regnamespace AS $$
BEGIN
  CREATE SCHEMA sch1;
  RETURN 'sch1'::regnamespace;
END $$ LANGUAGE plpgsql;
SELECT mkn();
CREATE FUNCTION mkp() RETURNS regproc AS $$
BEGIN
  CREATE FUNCTION fp1() RETURNS int LANGUAGE sql AS 'select 1';
  RETURN 'fp1'::regproc;
END $$ LANGUAGE plpgsql;
SELECT mkp();
CREATE FUNCTION mkfmt() RETURNS text AS $$
BEGIN
  CREATE TYPE ty2 AS (a int);
  RETURN format_type('ty2'::regtype, NULL) || pg_get_viewdef('pg_tables'::regclass) IS NOT NULL;
END $$ LANGUAGE plpgsql;
SELECT mkfmt();
CREATE FUNCTION sq(t text) RETURNS regclass AS $$
  SELECT t::regclass
$$ LANGUAGE sql;
CREATE FUNCTION mks(t text) RETURNS regclass AS $$
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', t);
  RETURN sq(t);
END $$ LANGUAGE plpgsql;
SELECT mks('s1');
SELECT to_regclass('s1'), mks('s2'), to_regclass('s2');
CREATE FUNCTION mkc() RETURNS regclass AS $$
BEGIN
  CREATE TABLE c1 (a int);
  RETURN 'c1';
END $$ LANGUAGE plpgsql;
SELECT mkc();
DO $$
DECLARE x regclass;
BEGIN
  x := mkr('q1');
  RAISE NOTICE '%', x;
  x := rnr('q2');
  RAISE NOTICE '%', x;
  x := dpr('q3');
  RAISE NOTICE '%', x::oid > 0;
END $$;
-- catalog-reading functions later in the same statement
CREATE FUNCTION mkt2(n text) RETURNS int AS $$
BEGIN
  EXECUTE format('CREATE TYPE %s AS (a int, b text)', n);
  EXECUTE format('CREATE VIEW %s_v AS SELECT 1 AS x', n);
  RETURN 1;
END $$ LANGUAGE plpgsql;
SELECT mkt2('tz1') AS m, format_type(to_regtype('tz1'), NULL) AS ft, pg_get_viewdef(to_regclass('tz1_v')) AS vd,
  to_regclass('tz1_v') AS rc, pg_relation_size('tz1_v'), obj_description('tz1_v'::text::regclass), 'tz1'::text::regtype;
SELECT mkt2('tz2') AS m, pg_get_viewdef(to_regclass('tz2_v')::oid, true) AS vd, to_regtype('tz2')::oid > 0 AS ok;
CREATE FUNCTION sqmk(n text) RETURNS regtype AS $$ SELECT mkt2(n) + 0 * 1; SELECT n::regtype $$ LANGUAGE sql;
SELECT sqmk('tz3');
CREATE FUNCTION mkrow(n text) RETURNS text AS $$
BEGIN
  EXECUTE format('CREATE TABLE %s (a int)', n);
  RETURN n;
END $$ LANGUAGE plpgsql;
SELECT mkrow('w1'), (SELECT 'w1'::regclass), pg_get_userbyid(10), pg_describe_object(1259, 'w1'::regclass::oid, 0);
SELECT mkrow('w2')::regclass;
SELECT ARRAY[mkrow('w3')::regclass], ROW(mkrow('w4')::regclass);
