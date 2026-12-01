SELECT '2001-02-03'::date, '04:05:06.789'::time, '04:05:06+01'::timetz;
SELECT '2001-02-03 04:05:06.789'::timestamp, '2001-02-03 04:05:06.789+00'::timestamptz;
SELECT '1 year 2 mons 3 days 04:05:06.7'::interval, 'infinity'::date, '-infinity'::timestamp;
SELECT '4713-01-01 BC'::date, '5874897-12-31'::date;
SELECT '1999-12-31 23:59:59.999999-08'::timestamptz, 'epoch'::timestamp, '-1 days'::interval;
SELECT pg_sleep(0), 1;
SELECT 'pg_class'::regclass::oid, 'int4'::regtype, 'pg_class'::regclass, 'int4'::regtype::oid;
