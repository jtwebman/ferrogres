-- P1-217: plpgsql cursors as session portals; type USAGE checks.

CREATE TABLE p217_t (i int, j int);
INSERT INTO p217_t SELECT g, g FROM generate_series(1, 5) g;

-- a refcursor returned to the caller: SQL FETCH / MOVE / CLOSE
CREATE FUNCTION p217_open(r refcursor) RETURNS refcursor AS $$
BEGIN
	OPEN r FOR SELECT i, j FROM p217_t ORDER BY i;
	RETURN r;
END $$ LANGUAGE plpgsql;
BEGIN;
SELECT p217_open('p217_c');
SELECT name, statement, is_holdable, is_binary, is_scrollable FROM pg_cursors WHERE name <> '';
FETCH NEXT FROM p217_c;
MOVE FORWARD 2 IN p217_c;
FETCH ALL FROM p217_c;
FETCH BACKWARD 1 FROM p217_c;
CLOSE p217_c;
FETCH NEXT FROM p217_c;
ROLLBACK;

-- the cursor dies with the transaction
BEGIN;
SELECT p217_open('p217_c');
COMMIT;
FETCH NEXT FROM p217_c;

-- a SQL cursor fetched in plpgsql; NO SCROLL refuses to go back
CREATE FUNCTION p217_fetch(r refcursor) RETURNS int AS $$
DECLARE x int;
BEGIN
	FETCH r INTO x;
	RETURN x;
END $$ LANGUAGE plpgsql;
CREATE FUNCTION p217_back(r refcursor) RETURNS int AS $$
DECLARE x int;
BEGIN
	FETCH PRIOR FROM r INTO x;
	RETURN x;
END $$ LANGUAGE plpgsql;
BEGIN;
DECLARE p217_s NO SCROLL CURSOR FOR SELECT i FROM p217_t ORDER BY i;
SELECT p217_fetch('p217_s');
FETCH NEXT FROM p217_s;
SELECT p217_back('p217_s');
ROLLBACK;
BEGIN;
DO $$
DECLARE c NO SCROLL CURSOR FOR SELECT i FROM p217_t;
BEGIN
	c := 'p217_ns';
	OPEN c;
END $$;
SELECT is_scrollable FROM pg_cursors WHERE name = 'p217_ns';
FETCH NEXT FROM p217_ns;
FETCH PRIOR FROM p217_ns;
ROLLBACK;

-- name already in use; CLOSE of a missing cursor
BEGIN;
DECLARE p217_dup CURSOR FOR SELECT 1;
SELECT p217_open('p217_dup');
ROLLBACK;
DO $$
DECLARE c refcursor := 'p217_nope';
BEGIN
	CLOSE c;
END $$;

-- WHERE CURRENT OF a bound cursor in a FOR loop
CREATE FUNCTION p217_forc() RETURNS void AS $$
DECLARE c CURSOR FOR SELECT * FROM p217_t;
BEGIN
	FOR r IN c LOOP
		UPDATE p217_t SET i = i * 10 WHERE CURRENT OF c;
	END LOOP;
END $$ LANGUAGE plpgsql;
SELECT p217_forc();
SELECT * FROM p217_t ORDER BY j;

-- ... and of a refcursor with another portal name, FETCH in a loop
CREATE FUNCTION p217_curof() RETURNS void AS $$
DECLARE c refcursor := 'p217_other';
	r record;
BEGIN
	OPEN c FOR SELECT * FROM p217_t;
	LOOP
		FETCH c INTO r;
		EXIT WHEN NOT found;
		UPDATE p217_t SET j = j + 100 WHERE CURRENT OF c;
	END LOOP;
	CLOSE c;
END $$ LANGUAGE plpgsql;
SELECT p217_curof();
SELECT * FROM p217_t ORDER BY i;

-- bound cursor arguments, OPEN FOR EXECUTE ... USING, FOUND after MOVE
DO $$
DECLARE c CURSOR (lo int, hi int) FOR SELECT i FROM p217_t WHERE j BETWEEN lo AND hi ORDER BY i;
	d refcursor;
	x int;
BEGIN
	OPEN c(102, 104);
	LOOP
		FETCH c INTO x;
		EXIT WHEN NOT found;
		RAISE NOTICE 'c: %', x;
	END LOOP;
	CLOSE c;
	OPEN d SCROLL FOR EXECUTE 'SELECT g FROM generate_series(1, $1) g' USING 4;
	FETCH LAST FROM d INTO x;
	RAISE NOTICE 'last %', x;
	MOVE ABSOLUTE 2 FROM d;
	RAISE NOTICE 'found %', found;
	FETCH RELATIVE -1 FROM d INTO x;
	RAISE NOTICE 'relative %', x;
	MOVE ABSOLUTE 10 FROM d;
	RAISE NOTICE 'found %', found;
	CLOSE d;
END $$;

-- a cursor opened in a rolled-back exception block is gone
DO $$
DECLARE c refcursor := 'p217_sub';
BEGIN
	BEGIN
		OPEN c FOR SELECT 1;
		RAISE EXCEPTION 'boom';
	EXCEPTION WHEN raise_exception THEN
		RAISE NOTICE 'caught';
	END;
	RAISE NOTICE 'open: %', (SELECT count(*) FROM pg_cursors WHERE name = 'p217_sub');
END $$;

-- OPEN of a query that returns no rows; DML RETURNING as a cursor
DO $$
DECLARE c refcursor;
BEGIN
	OPEN c FOR EXECUTE 'INSERT INTO p217_t VALUES (0, 0)';
END $$;
DO $$
DECLARE c refcursor;
	x int;
BEGIN
	OPEN c FOR INSERT INTO p217_t VALUES (7, 7), (8, 8) RETURNING i;
	FETCH c INTO x;
	RAISE NOTICE 'returned %', x;
	FETCH c INTO x;
	RAISE NOTICE 'returned %', x;
	CLOSE c;
END $$;

-- COMMIT inside a cursor loop keeps the cursor (HoldPinnedPortals);
-- a plain open cursor dies at COMMIT
CREATE TABLE p217_log (i int);
CREATE PROCEDURE p217_proc() AS $$
DECLARE c CURSOR FOR SELECT i FROM p217_t ORDER BY i;
	d refcursor := 'p217_d';
	x int;
BEGIN
	FOR r IN c LOOP
		INSERT INTO p217_log VALUES (r.i);
		COMMIT;
	END LOOP;
	OPEN d FOR SELECT 1;
	COMMIT;
	FETCH d INTO x;
END $$ LANGUAGE plpgsql;
CALL p217_proc();
SELECT * FROM p217_log ORDER BY i;
DROP PROCEDURE p217_proc();
DROP TABLE p217_log;

DROP FUNCTION p217_open(refcursor);
DROP FUNCTION p217_fetch(refcursor);
DROP FUNCTION p217_back(refcursor);
DROP FUNCTION p217_forc();
DROP FUNCTION p217_curof();
DROP TABLE p217_t;

-- type USAGE checks
CREATE ROLE p217_u;
CREATE SCHEMA p217_s;
GRANT ALL ON SCHEMA p217_s TO p217_u;
CREATE DOMAIN p217_s.p217_d AS int;
CREATE TYPE p217_s.p217_ty AS (a int, b text);
REVOKE USAGE ON DOMAIN p217_s.p217_d FROM PUBLIC;
REVOKE USAGE ON TYPE p217_s.p217_ty FROM PUBLIC;
CREATE TABLE p217_s.p217_tab (a int, b int);
ALTER TABLE p217_s.p217_tab OWNER TO p217_u;
SET search_path = p217_s, public;
SET ROLE p217_u;
CREATE AGGREGATE p217_agg(p217_d) (sfunc = int4_sum, stype = bigint);
CREATE DOMAIN p217_d2 AS p217_d;
CREATE DOMAIN p217_d3 AS int CHECK (VALUE > ('(0,x)'::p217_ty).a);
CREATE DOMAIN p217_d4 AS int DEFAULT ('(0,x)'::p217_ty).a;
CREATE FUNCTION p217_f1(a p217_d) RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE FUNCTION p217_f2(b int) RETURNS p217_d LANGUAGE sql AS 'SELECT 1';
CREATE FUNCTION p217_f3(a int DEFAULT ('(0,x)'::p217_ty).a) RETURNS int LANGUAGE sql AS 'SELECT 1';
CREATE FUNCTION p217_f4() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT ('(0,x)'::p217_ty).a; END;
CREATE TABLE p217_t1 OF p217_ty;
CREATE TABLE p217_t2 (a p217_d);
CREATE TABLE p217_t3 (c int DEFAULT ('(0,x)'::p217_ty).a);
CREATE TABLE p217_t4 (c int CHECK ('(0,x)'::p217_ty IS NOT NULL));
CREATE TABLE p217_t5 AS SELECT 1::p217_d AS a;
CREATE TABLE p217_t6 (a int) PARTITION BY RANGE ((a + ('(0,x)'::p217_ty).a));
CREATE VIEW p217_v1 AS SELECT ('(0,x)'::p217_ty).a;
CREATE MATERIALIZED VIEW p217_mv AS SELECT ('(0,x)'::p217_ty).a;
ALTER TABLE p217_tab ADD COLUMN c p217_d;
ALTER TABLE p217_tab ADD COLUMN d int DEFAULT ('(0,x)'::p217_ty).a;
ALTER TABLE p217_tab ALTER COLUMN b TYPE p217_d;
ALTER TABLE p217_tab ALTER COLUMN b SET DEFAULT ('(0,x)'::p217_ty).a;
ALTER TABLE p217_tab ADD CHECK ('(0,x)'::p217_ty IS NOT NULL);
CREATE INDEX ON p217_tab ((a::p217_d));
CREATE INDEX ON p217_tab (a) WHERE ('(0,x)'::p217_ty).a > 0;
CREATE POLICY p217_pol ON p217_tab USING (('(0,x)'::p217_ty).a > 0);
CREATE RULE p217_r AS ON INSERT TO p217_tab DO ALSO SELECT ('(0,x)'::p217_ty).a;
CREATE TYPE p217_c AS (a int);
ALTER TYPE p217_c ADD ATTRIBUTE b p217_d;
RESET ROLE;
-- the owner can, and ALTER COLUMN TYPE re-adds a constraint without checks
CREATE TABLE p217_t7 (c int CHECK ('(0,x)'::p217_ty IS NOT NULL));
ALTER TABLE p217_t7 OWNER TO p217_u;
SET ROLE p217_u;
ALTER TABLE p217_t7 ALTER COLUMN c TYPE bigint;
CREATE TABLE p217_t8 (LIKE p217_t7 INCLUDING CONSTRAINTS);
RESET ROLE;
RESET search_path;
DROP SCHEMA p217_s CASCADE;
DROP ROLE p217_u;
