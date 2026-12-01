-- CREATE/DROP/ALTER DATABASE and ALTER ROLE SET (P1-16); run with psql -a
-- against "postgres". pg_regress's setup first.
SET client_min_messages = warning;
DROP DATABASE IF EXISTS "regression_p16";
RESET client_min_messages;
DROP DATABASE IF EXISTS "regression_p16";
CREATE DATABASE "regression_p16" TEMPLATE=template0;
ALTER DATABASE "regression_p16" SET lc_messages TO 'C';ALTER DATABASE "regression_p16" SET lc_monetary TO 'C';ALTER DATABASE "regression_p16" SET lc_numeric TO 'C';ALTER DATABASE "regression_p16" SET lc_time TO 'C';ALTER DATABASE "regression_p16" SET bytea_output TO 'hex';ALTER DATABASE "regression_p16" SET timezone_abbreviations TO 'Default';
SELECT datname, datdba, encoding, datlocprovider, datistemplate, datallowconn,
       dathasloginevt, datconnlimit, datfrozenxid, datminmxid, dattablespace,
       datcollate, datctype, datlocale, daticurules, datcollversion, datacl IS NULL AS noacl
  FROM pg_database WHERE datname = 'regression_p16';
SELECT d.datname, s.setrole, s.setconfig
  FROM pg_db_role_setting s, pg_database d WHERE d.oid = s.setdatabase;

-- errors
CREATE DATABASE "regression_p16";
CREATE DATABASE regression_p16b TEMPLATE nosuch;
CREATE DATABASE regression_p16b STRATEGY bogus;
CREATE DATABASE regression_p16b ENCODING 'bogus';
CREATE DATABASE regression_p16b ENCODING 99;
CREATE DATABASE regression_p16b ENCODING 'LATIN1';
CREATE DATABASE regression_p16b ENCODING 'SQL_ASCII' LC_COLLATE 'C' TEMPLATE template1;
CREATE DATABASE regression_p16b LOCALE_PROVIDER 'nope';
CREATE DATABASE regression_p16b BOGUS 1;
CREATE DATABASE regression_p16b OWNER nosuchrole;
CREATE DATABASE regression_p16b TEMPLATE template0 TEMPLATE template0;
CREATE DATABASE regression_p16b CONNECTION LIMIT -5;
CREATE DATABASE regression_p16b IS_TEMPLATE 'maybe';
CREATE DATABASE regression_p16b CONNECTION LIMIT 'x';
CREATE DATABASE regression_p16b BUILTIN_LOCALE 'C';
CREATE DATABASE regression_p16b LOCALE 'nope' LOCALE_PROVIDER builtin TEMPLATE template0;
CREATE DATABASE regression_p16b TABLESPACE pg_global;
CREATE DATABASE regression_p16b TABLESPACE nosuch;
CREATE DATABASE regression_p16b OID 100;
CREATE DATABASE "regression
p16";
BEGIN; CREATE DATABASE regression_p16b; ROLLBACK;
CREATE DATABASE regression_p16b; SELECT 1;
SET default_transaction_read_only = on;
CREATE DATABASE regression_p16b;
RESET default_transaction_read_only;

-- builtin provider, copies of a non-template database, LOCATION
CREATE DATABASE regression_p16b LOCALE 'C' LOCALE_PROVIDER builtin TEMPLATE template0 ENCODING 'UTF8' CONNECTION LIMIT 3 IS_TEMPLATE true ALLOW_CONNECTIONS false;
SELECT datname, encoding, datlocprovider, datistemplate, datallowconn, datconnlimit,
       datcollate, datctype, datlocale, datcollversion
  FROM pg_database WHERE datname = 'regression_p16b';
CREATE DATABASE regression_p16c TEMPLATE regression_p16 STRATEGY file_copy LOCATION 'x';
CREATE DATABASE regression_p16d WITH TEMPLATE = regression_p16b STRATEGY = WAL_LOG;
SELECT datname, datistemplate, datallowconn, datconnlimit FROM pg_database
  WHERE datname LIKE 'regression_p16%' ORDER BY 1;

-- settings at connection start
ALTER DATABASE nosuch SET work_mem = '1MB';
ALTER DATABASE regression_p16 SET work_mem = 'abc';
ALTER DATABASE regression_p16 SET nosuch = 1;
ALTER DATABASE regression_p16 SET work_mem TO DEFAULT;
ALTER DATABASE regression_p16 RESET lc_monetary;
ALTER DATABASE regression_p16 RESET nosuch.thing;
ALTER DATABASE regression_p16 SET TimeZone = 'UTC';
ALTER DATABASE regression_p16 SET search_path = a, "B c";
ALTER DATABASE regression_p16 SET my.custom = 'x';
ALTER DATABASE regression_p16 SET datestyle FROM CURRENT;
ALTER DATABASE regression_p16 SET lc_numeric = 'C';
ALTER ROLE postgres SET work_mem = '2MB';
ALTER ROLE postgres IN DATABASE regression_p16 SET work_mem = '3MB';
ALTER ROLE ALL SET maintenance_work_mem = '20MB';
ALTER ROLE nosuchrole SET work_mem = '2MB';
ALTER ROLE pg_monitor SET work_mem = '2MB';
ALTER ROLE public SET work_mem = '2MB';
SELECT d.datname, s.setrole, s.setconfig
  FROM pg_db_role_setting s, pg_database d WHERE d.oid = s.setdatabase;
SELECT setrole, setconfig FROM pg_db_role_setting WHERE setdatabase = 0 ORDER BY 1;
\c regression_p16
SHOW work_mem;
SHOW maintenance_work_mem;
SHOW lc_monetary;
SHOW TimeZone;
SHOW search_path;
SHOW my.custom;
DROP DATABASE regression_p16;
DROP DATABASE regression_p16x;
CREATE DATABASE regression_p16e TEMPLATE regression_p16;
\c postgres
\c regression_p16b
\c postgres
ALTER ROLE postgres RESET ALL;
ALTER ROLE ALL RESET ALL;
ALTER ROLE postgres IN DATABASE regression_p16 RESET work_mem;
ALTER DATABASE regression_p16 RESET ALL;
SELECT setdatabase, setrole, setconfig FROM pg_db_role_setting;

-- drops
DROP DATABASE regression_p16 WITH (BOGUS);
DROP DATABASE template1;
DROP DATABASE regression_p16b;
ALTER DATABASE regression_p16 SET work_mem = '1MB';
DROP DATABASE regression_p16 WITH (FORCE);
DROP DATABASE IF EXISTS regression_p16;
DROP DATABASE regression_p16c;
DROP DATABASE regression_p16d;
DROP DATABASE regression_p16e;
SELECT datname FROM pg_database ORDER BY 1;
SELECT setdatabase, setrole, setconfig FROM pg_db_role_setting;
SELECT dbid, classid, objid, refclassid, refobjid, deptype FROM pg_shdepend;
\c regression_p16
