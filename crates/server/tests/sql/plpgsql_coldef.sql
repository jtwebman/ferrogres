CREATE FUNCTION rec1() RETURNS record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  SELECT 1 AS a, 'x'::text AS b INTO r;
  RETURN r;
END $$;

SELECT * FROM rec1() AS t(a int, b text);

SELECT * FROM rec1() AS t(a int);

SELECT * FROM rec1() AS t(a int, b text, c int);

SELECT * FROM rec1() AS t(a int, b int);

CREATE FUNCTION srf1() RETURNS SETOF record LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  SELECT 1 AS a, 'x'::text AS b INTO r;
  RETURN NEXT r;
END $$;

SELECT * FROM srf1() AS t(a int, b text);

SELECT * FROM srf1() AS t(a int);

SELECT * FROM srf1() AS t(a int, b text, c int);

SELECT * FROM srf1() AS t(a int, b int);

CREATE FUNCTION srf2() RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT 1, 'x'::text;
END $$;

SELECT * FROM srf2() AS t(a int, b text);

SELECT * FROM srf2() AS t(a int);

SELECT * FROM srf2() AS t(a int, b text, c int);

SELECT * FROM srf2() AS t(a int, b int);

CREATE FUNCTION srf3() RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT (1, 'x'::text);
END $$;

SELECT * FROM srf3() AS t(a int, b text);

SELECT * FROM srf3() AS t(a int);

SELECT * FROM srf3() AS t(a int, b text, c int);

CREATE FUNCTION srf4(out a int, out b text) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT 1;
END $$;

SELECT * FROM srf4();

CREATE FUNCTION sqlrec() RETURNS record LANGUAGE sql AS $$ SELECT 1, 'x'::text $$;

SELECT * FROM sqlrec() AS t(a int);

SELECT * FROM sqlrec() AS t(a int, b text, c int);

CREATE FUNCTION sqlsrf() RETURNS SETOF record LANGUAGE sql AS $$ SELECT 1, 'x'::text $$;

SELECT * FROM sqlsrf() AS t(a int);

SELECT * FROM sqlsrf() AS t(a int, b text, c int);

SELECT * FROM ROWS FROM (srf1() AS (a int), srf2() AS (a int, b text));

SELECT * FROM json_to_record('{"a":1}') AS t(a int, b text);

CREATE FUNCTION srf5(q text) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY EXECUTE q;
END $$;

SELECT * FROM srf5('SELECT 1, 2') AS t(a int, b int);

SELECT * FROM srf5('SELECT 1, 2') AS t(a int);

SELECT * FROM srf5('SELECT 1, 2::bigint') AS t(a int, b int);

SELECT * FROM srf5('SELECT 1, 2') AS t(a int, b int, c int);

CREATE TYPE two_int8s AS (q1 int8, q2 int8);

CREATE FUNCTION retc(int) RETURNS two_int8s LANGUAGE plpgsql AS
$$ BEGIN RETURN row($1, 1); END $$;

SELECT retc(42);

CREATE OR REPLACE FUNCTION retc(int) RETURNS two_int8s LANGUAGE plpgsql AS
$$ BEGIN RETURN row($1::int8, 1::int8, 42); END $$;

SELECT retc(42);

CREATE OR REPLACE FUNCTION retc(int) RETURNS two_int8s LANGUAGE plpgsql AS
$$ BEGIN RETURN row($1::int8, 1::int8); END $$;

SELECT retc(42);

CREATE OR REPLACE FUNCTION retc(int) RETURNS two_int8s LANGUAGE plpgsql AS
$$ DECLARE r record; BEGIN r := row($1, 1); RETURN r; END $$;

SELECT retc(42);

CREATE OR REPLACE FUNCTION retc(int) RETURNS two_int8s LANGUAGE plpgsql AS
$$ DECLARE r record; BEGIN r := row($1::int8, 1::int8, 42); RETURN r; END $$;

SELECT retc(42);

CREATE FUNCTION returnsrecord(int) RETURNS record LANGUAGE plpgsql AS
$$ BEGIN RETURN row($1, $1+1); END $$;

SELECT * FROM returnsrecord(42) AS r(x int, y int);

SELECT * FROM returnsrecord(42) AS r(x int, y int, z int);

SELECT * FROM returnsrecord(42) AS r(x int, y bigint);

SELECT returnsrecord(42);

SELECT * FROM returnsrecord(42);

CREATE FUNCTION srfout(OUT a int, OUT b text) RETURNS SETOF record LANGUAGE plpgsql AS $$
BEGIN
  a := 1; b := 'x';
  RETURN NEXT;
  RETURN QUERY SELECT 2, 'y'::text;
END $$;

SELECT * FROM srfout();

CREATE FUNCTION srftc() RETURNS SETOF two_int8s LANGUAGE plpgsql AS $$
BEGIN
  RETURN NEXT row(1::int8, 2::int8);
  RETURN NEXT row(1, 2);
END $$;

SELECT * FROM srftc();

CREATE OR REPLACE FUNCTION srftc() RETURNS SETOF two_int8s LANGUAGE plpgsql AS $$
DECLARE r record;
BEGIN
  r := row(1::int8, 2::int8, 3);
  RETURN NEXT r;
END $$;

SELECT * FROM srftc();

CREATE OR REPLACE FUNCTION srftc() RETURNS SETOF two_int8s LANGUAGE plpgsql AS $$
BEGIN
  RETURN QUERY SELECT 1::int8, 2;
END $$;

SELECT * FROM srftc();

CREATE TABLE trig_t (a int, b text);

CREATE FUNCTION trig_f() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  RETURN row(1);
END $$;

CREATE TRIGGER trig_t_b BEFORE INSERT ON trig_t FOR EACH ROW EXECUTE FUNCTION trig_f();

INSERT INTO trig_t VALUES (1, 'x');
