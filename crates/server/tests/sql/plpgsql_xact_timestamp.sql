SELECT now() = statement_timestamp();

SELECT 1; SELECT now() = statement_timestamp();

DO $$ BEGIN RAISE NOTICE '%', now() = statement_timestamp(); END $$;

CREATE PROCEDURE transaction_test11()
LANGUAGE plpgsql
AS $$
DECLARE
  s1 timestamp with time zone;
  s2 timestamp with time zone;
  s3 timestamp with time zone;
  t1 timestamp with time zone;
  t2 timestamp with time zone;
  t3 timestamp with time zone;
BEGIN
  s1 := statement_timestamp();
  t1 := transaction_timestamp();
  ASSERT s1 = t1;
  PERFORM pg_sleep(0.001);
  COMMIT;
  s2 := statement_timestamp();
  t2 := transaction_timestamp();
  ASSERT s2 = s1;
  ASSERT t2 > t1;
  PERFORM pg_sleep(0.001);
  ROLLBACK;
  s3 := statement_timestamp();
  t3 := transaction_timestamp();
  ASSERT s3 = s1;
  ASSERT t3 > t2;
END;
$$;

CALL transaction_test11();

CREATE TABLE ts (n int, t timestamptz, s timestamptz);

CREATE PROCEDURE transaction_test11b()
LANGUAGE plpgsql
AS $$
BEGIN
  INSERT INTO ts VALUES (1, now(), statement_timestamp());
  PERFORM pg_sleep(0.001);
  COMMIT;
  INSERT INTO ts VALUES (2, now(), statement_timestamp());
  INSERT INTO ts SELECT 3, now(), statement_timestamp();
  PERFORM pg_sleep(0.001);
  COMMIT;
  INSERT INTO ts VALUES (4, current_timestamp, statement_timestamp());
END;
$$;

CALL transaction_test11b();

SELECT a.n, b.n, a.t < b.t AS later, a.s = b.s AS same_stmt
FROM ts a JOIN ts b ON b.n = a.n + 1 ORDER BY a.n;

DO $$
DECLARE t1 timestamptz; t2 timestamptz;
BEGIN
  t1 := now();
  PERFORM pg_sleep(0.001);
  COMMIT;
  t2 := now();
  ASSERT t2 > t1;
  ROLLBACK;
  ASSERT now() > t2;
END $$;
