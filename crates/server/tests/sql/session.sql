-- Session-level SQL that needs no catalog or executor: transaction blocks,
-- savepoints, SET/SHOW/RESET, syntax errors. Run with `psql -X -a -f`;
-- tests/stock.rs checks that ferrogres prints exactly what stock prints.
\set VERBOSITY default
-- Transaction statements outside a block.
COMMIT;
ROLLBACK;
END;
ABORT;
COMMIT AND CHAIN;
ROLLBACK AND CHAIN;
COMMIT AND NO CHAIN;
SAVEPOINT a;
RELEASE a;
RELEASE SAVEPOINT a;
ROLLBACK TO a;
ROLLBACK TO SAVEPOINT a;
-- Plain blocks.
BEGIN;
COMMIT;
BEGIN WORK;
ROLLBACK WORK;
START TRANSACTION;
END TRANSACTION;
BEGIN TRANSACTION;
ABORT TRANSACTION;
BEGIN;
BEGIN;
START TRANSACTION;
COMMIT;
-- Savepoints.
BEGIN;
SAVEPOINT a;
SAVEPOINT b;
SAVEPOINT a;
RELEASE a;
RELEASE a;
RELEASE b;
RELEASE a;
ROLLBACK;
BEGIN;
SAVEPOINT a;
ROLLBACK TO a;
ROLLBACK TO a;
RELEASE SAVEPOINT a;
ROLLBACK TO a;
ROLLBACK;
BEGIN;
SAVEPOINT savepoint;
RELEASE SAVEPOINT savepoint;
SAVEPOINT "Mixed Case";
ROLLBACK TO SAVEPOINT "Mixed Case";
RELEASE "Mixed Case";
COMMIT;
-- Errors inside blocks abort the block.
BEGIN;
SHOW no_such_setting;
SHOW work_mem;
SET work_mem = '2MB';
BEGIN;
SAVEPOINT a;
RELEASE a;
COMMIT;
BEGIN;
SELEC 1;
ROLLBACK;
BEGIN;
SET work_mem = 'lots';
END;
-- Recovering with ROLLBACK TO.
BEGIN;
SAVEPOINT a;
SET work_mem = '3MB';
SHOW work_mem;
SET nope = 1;
SHOW work_mem;
ROLLBACK TO a;
SHOW work_mem;
SAVEPOINT b;
SET work_mem = 'x';
ROLLBACK TO a;
SHOW work_mem;
RELEASE a;
SET work_mem = '4MB';
COMMIT;
SHOW work_mem;
-- An error in a subtransaction, then ROLLBACK/COMMIT.
BEGIN;
SAVEPOINT a;
SAVEPOINT b;
SHOW nothing_here;
COMMIT;
BEGIN;
SAVEPOINT a;
SHOW nothing_here;
ROLLBACK;
BEGIN;
SAVEPOINT a;
SHOW nothing_here;
RELEASE a;
ROLLBACK;
-- SET, SET LOCAL, RESET and nesting.
SET work_mem = '1MB';
SHOW work_mem;
SET LOCAL work_mem = '5MB';
SHOW work_mem;
SET SESSION work_mem TO '6MB';
SHOW work_mem;
BEGIN;
SET LOCAL work_mem = '7MB';
SHOW work_mem;
SAVEPOINT a;
SET work_mem = '8MB';
SHOW work_mem;
RELEASE a;
SHOW work_mem;
COMMIT;
SHOW work_mem;
BEGIN;
SET work_mem = '9MB';
SET LOCAL work_mem = '10MB';
SHOW work_mem;
COMMIT;
SHOW work_mem;
BEGIN;
SET work_mem = '11MB';
ROLLBACK;
SHOW work_mem;
SET work_mem TO DEFAULT;
SHOW work_mem;
SET work_mem = 2048;
SHOW work_mem;
RESET work_mem;
SHOW work_mem;
SET LOCAL work_mem TO DEFAULT;
SET work_mem = '1MB';
SET enable_seqscan = off;
SET search_path = foo, "Bar", public;
SHOW search_path;
SET search_path TO DEFAULT;
SHOW search_path;
RESET ALL;
SHOW work_mem;
SHOW enable_seqscan;
SHOW WORK_MEM;
SHOW "work_mem";
SET extra_float_digits = 3;
SET extra_float_digits = 4;
SHOW extra_float_digits;
RESET extra_float_digits;
SET random_page_cost = 1.5;
SHOW random_page_cost;
RESET random_page_cost;
SET work_mem = '1MB', '2MB';
SET work_mem = NULL;
SET search_path = NULL;
SET server_version = '1';
SET port = 1;
SET no_such_thing = 1;
SET my.custom = 'value';
SHOW my.custom;
SHOW my.other;
RESET my.custom;
SHOW my.custom;
SET TIME ZONE 'UTC';
SHOW TIME ZONE;
SHOW timezone;
SET TIME ZONE DEFAULT;
SET SCHEMA 'public';
SHOW search_path;
RESET search_path;
SET NAMES 'UTF8';
SHOW client_encoding;
SET datestyle = 'German';
SHOW DateStyle;
SET datestyle = 'sql, dmy';
SHOW datestyle;
RESET datestyle;
SET intervalstyle = 'iso_8601';
SHOW intervalstyle;
RESET intervalstyle;
SET application_name = 'session test';
SHOW application_name;
SET application_name TO DEFAULT;
-- Transaction characteristics.
SHOW transaction_isolation;
SHOW TRANSACTION ISOLATION LEVEL;
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;
SHOW transaction_isolation;
BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY;
SHOW transaction_isolation;
SHOW transaction_read_only;
SET TRANSACTION READ WRITE;
SAVEPOINT a;
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;
ROLLBACK TO a;
SET TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SET TRANSACTION DEFERRABLE;
ROLLBACK;
BEGIN;
SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;
SHOW transaction_isolation;
COMMIT;
SHOW transaction_isolation;
SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL REPEATABLE READ;
SHOW default_transaction_isolation;
SHOW transaction_isolation;
BEGIN;
SHOW transaction_isolation;
COMMIT AND CHAIN;
SHOW transaction_isolation;
ROLLBACK AND CHAIN;
COMMIT;
RESET default_transaction_isolation;
SHOW transaction_isolation;
RESET transaction_isolation;
START TRANSACTION READ ONLY, DEFERRABLE;
SHOW transaction_read_only;
SHOW transaction_deferrable;
COMMIT;
BEGIN ISOLATION LEVEL SERIALIZABLE;
SHOW nope;
ROLLBACK AND CHAIN;
SHOW transaction_isolation;
COMMIT;
-- Nested savepoints.
BEGIN;
SAVEPOINT a;
SET work_mem = '1MB';
SAVEPOINT b;
SET work_mem = '2MB';
SAVEPOINT c;
SET work_mem = '3MB';
SHOW nope;
ROLLBACK TO b;
SHOW work_mem;
RELEASE a;
SHOW work_mem;
ROLLBACK TO a;
ROLLBACK;
SHOW work_mem;
BEGIN;
SAVEPOINT a;
SAVEPOINT a;
SET work_mem = '5MB';
RELEASE a;
SHOW work_mem;
ROLLBACK TO a;
SHOW work_mem;
RELEASE a;
COMMIT;
SHOW work_mem;
RESET work_mem;
-- Long names are truncated, with a NOTICE.
BEGIN;
SAVEPOINT a123456789012345678901234567890123456789012345678901234567890123456789;
RELEASE a1234567890123456789012345678901234567890123456789012345678901234567890000;
COMMIT;
SET work_mem FROM CURRENT;
SHOW work_mem;
-- client_min_messages hides the WARNING.
SET client_min_messages = error;
COMMIT;
RESET client_min_messages;
-- Two-phase commit is off.
PREPARE TRANSACTION 'x';
BEGIN;
PREPARE TRANSACTION 'x';
COMMIT PREPARED 'x';
ROLLBACK PREPARED 'x';
BEGIN;
COMMIT PREPARED 'x';
ROLLBACK;
-- Syntax errors and lexer errors (with cursor).
SELEC 1;
SET work_mem 1;
SHOW;
BEGIN TRANSACTION ISOLATION LEVEL FOO;
SAVEPOINT;
SET LOCAL;
SELECT 1abc;
SELECT 0x;
SELECT 'a' 'b';
SELECT 1 +;
COMMIT \; SELEC 2;
-- Empty queries.
;
-- comment only
;;;
-- Multi-statement strings are one implicit transaction.
SET work_mem = '2MB' \; SET LOCAL work_mem = '3MB' \; SHOW work_mem;
SHOW work_mem;
SET work_mem = '4MB' \; SHOW no_such \; SHOW work_mem;
SHOW work_mem;
SAVEPOINT a \; SHOW work_mem;
SHOW work_mem \; SAVEPOINT a;
SHOW work_mem \; RELEASE a;
SHOW work_mem \; ROLLBACK TO a;
COMMIT \; COMMIT;
ROLLBACK \; SHOW work_mem;
SET work_mem = '5MB' \; COMMIT \; SHOW work_mem;
SET work_mem = '6MB' \; ROLLBACK \; SHOW work_mem;
SET work_mem = '7MB' \; COMMIT AND CHAIN;
SET TRANSACTION READ ONLY \; SHOW transaction_read_only;
BEGIN \; SET work_mem = '8MB' \; COMMIT \; SHOW work_mem;
BEGIN \; SHOW work_mem;
COMMIT;
BEGIN \; SHOW nope \; SHOW work_mem;
ROLLBACK;
BEGIN \; SAVEPOINT a \; SHOW nope \; ROLLBACK TO a \; SHOW work_mem \; COMMIT;
ROLLBACK;
RESET work_mem \; BEGIN \; SET work_mem = '9MB';
SHOW work_mem \; COMMIT;
-- Extended protocol.
SHOW work_mem \bind \g
SET work_mem = '3MB' \bind \g
SHOW work_mem \parse s1
\bind_named s1 \g
SET work_mem = '4MB' \bind \g
\bind_named s1 \g
SHOW nope \parse s2
SHOW work_mem \parse s1
\close_prepared s1
\close_prepared s1
\bind_named s1 \g
SHOW work_mem \parse s0
BEGIN \bind \g
SHOW nope \bind \g
SHOW work_mem \bind \g
SHOW work_mem \parse s3
\bind_named s0 \g
COMMIT \bind \g
BEGIN \bind \g
SAVEPOINT a \bind \g
SHOW nope \bind \g
ROLLBACK TO a \bind \g
SHOW work_mem \bind \g
ROLLBACK \bind \g
SET work_mem = $1 \bind '1MB' \g
SHOW work_mem \bind 1 \g
RESET work_mem;
-- SHOW ALL (paths, ports and values sized from shared memory are masked by the test).
SHOW ALL;
