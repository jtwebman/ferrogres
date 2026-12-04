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
