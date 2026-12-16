CREATE TABLE test1 (a int);

CREATE PROCEDURE transaction_test5()
LANGUAGE plpgsql
SET work_mem = 555
AS $$
BEGIN
    COMMIT;
END;
$$;

CALL transaction_test5();

DO $$ BEGIN CALL transaction_test5(); END $$;

CREATE PROCEDURE transaction_test5c()
LANGUAGE plpgsql
AS $$
BEGIN
    INSERT INTO test1 VALUES (1);
    COMMIT;
    INSERT INTO test1 VALUES (2);
    ROLLBACK;
END;
$$;

CALL transaction_test5c();

SELECT * FROM test1;

ALTER PROCEDURE transaction_test5c() SET work_mem = '2MB';

CALL transaction_test5c();

ALTER PROCEDURE transaction_test5c() SET search_path = public, pg_catalog;

SELECT proconfig FROM pg_proc WHERE proname = 'transaction_test5c';

SELECT pg_get_functiondef('transaction_test5c'::regproc);

ALTER PROCEDURE transaction_test5c() RESET work_mem;

SELECT proconfig FROM pg_proc WHERE proname = 'transaction_test5c';

ALTER PROCEDURE transaction_test5c() RESET ALL;

SELECT proconfig FROM pg_proc WHERE proname = 'transaction_test5c';

CALL transaction_test5c();

SELECT * FROM test1;

CREATE PROCEDURE transaction_test5e()
LANGUAGE plpgsql
AS $$
BEGIN
    CALL transaction_test5();
END;
$$;

CALL transaction_test5e();
