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
