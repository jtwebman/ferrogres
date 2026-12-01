-- Date/time types (P1-38) through the session: DateStyle, IntervalStyle and
-- TimeZone settings, literal input and output, arithmetic, casts between
-- the types, extract/date_trunc, SQL value functions, now() defaults,
-- interval avg/sum and generate_series over timestamps.
-- Must match stock in simple and extended protocol.
set timezone = 'America/New_York';
show timezone;
select '2015-07-17'::date, '2015-07-17 12:34:56'::timestamp, '2015-07-17 12:34:56+02'::timestamptz;
select '12:34:56'::time, '12:34:56-05'::timetz, '1 year 2 mons 3 days 04:05:06'::interval;
set datestyle = 'Postgres, MDY';
select '2015-07-17'::date, '2015-07-17 12:34:56'::timestamp, '2015-07-17 12:34:56+02'::timestamptz;
set datestyle = 'SQL, DMY';
select '17/07/2015'::date, '17/07/2015 12:34:56'::timestamp, '17/07/2015 12:34:56+02'::timestamptz;
set datestyle = 'German';
select '17.07.2015'::date, '17.07.2015 12:34:56'::timestamp, '17.07.2015 12:34:56+02'::timestamptz;
show datestyle;
set datestyle = 'ISO, YMD';
select '2015-07-17'::date, '15-07-17'::date;
set datestyle = 'ISO, DMY';
select '1/2/2003'::date;
set datestyle = 'ISO, MDY';
select '1/2/2003'::date;
set datestyle = 'foo';
set datestyle = 'iso, sql';
show datestyle;
-- time zones
set timezone = 'Europe/Berlin';
select '2015-07-17 12:00+00'::timestamptz, '2015-01-17 12:00+00'::timestamptz;
set timezone = 'Asia/Kolkata';
select '2015-07-17 12:00+00'::timestamptz;
set timezone = '-8';
show timezone;
select '2015-07-17 12:00+00'::timestamptz;
set time zone interval '+02:30' hour to minute;
show timezone;
select '2015-07-17 12:00+00'::timestamptz;
set time zone interval '1 month';
set time zone interval '1 day';
set timezone = 'no/such_zone';
set time zone local;
set time zone 'PST8PDT';
show timezone;
select '2015-07-17 12:00 EST'::timestamptz, '2015-07-17 12:00 PST'::timestamptz;
set timezone_abbreviations = 'Australia';
select '2015-07-17 12:00 EST'::timestamptz;
set timezone_abbreviations = 'Default';
set timezone_abbreviations = 'nonesuch';
set timezone = 'UTC';
-- IntervalStyle
set intervalstyle = 'sql_standard';
select '1 year 2 mons 3 days 04:05:06'::interval, '-1 day -2 hours'::interval;
set intervalstyle = 'iso_8601';
select '1 year 2 mons 3 days 04:05:06'::interval;
set intervalstyle = 'postgres_verbose';
select '1 year 2 mons 3 days 04:05:06'::interval;
set intervalstyle = 'postgres';
-- errors
select 'foo'::date;
select '2015-13-45'::date;
select '2015-02-30'::timestamp;
select '25:00'::time;
select 'xyz'::interval;
-- arithmetic and casts
select date '2015-07-17' + 7, date '2015-07-17' - date '2015-01-01', date '2015-07-17' + interval '1 month';
select timestamp '2015-07-17 12:00' + interval '1 day 2 hours', timestamp '2015-07-17 12:00' - timestamp '2015-07-01';
select timestamptz '2015-03-08 01:30-05' + interval '1 day';
select timestamptz '2015-07-17 12:00+00' - timestamptz '2015-07-01 00:00+00';
select '2015-07-17'::date::timestamp, '2015-07-17'::date::timestamptz, '2015-07-17 12:34:56'::timestamp::date;
select '2015-07-17 12:34:56'::timestamptz::time, '2015-07-17 12:34:56'::timestamp::timestamptz;
select '2015-07-17 12:34:56.789'::timestamp(1), '12:34:56.789'::time(0), '1 day 12:34:56.789'::interval(1);
select '2015-07-17 12:00'::timestamp < '2015-07-18'::date, '2015-07-17'::date = '2015-07-17 00:00+00'::timestamptz;
select 'infinity'::timestamp, '-infinity'::timestamptz, 'infinity'::date, 'epoch'::timestamp;
select interval '1 day' * 2.5, interval '1 hour' / 4, -interval '1 day 2 hours';
select justify_hours(interval '50 hours'), justify_days(interval '45 days'), justify_interval(interval '1 mon -1 hour');
select age(timestamp '2015-07-17', timestamp '2010-02-28');
select extract(year from timestamp '2015-07-17 12:34:56'), extract(dow from date '2015-07-17'), extract(epoch from interval '1 day');
select date_part('hour', timestamptz '2015-07-17 12:34:56+00'), date_trunc('month', timestamp '2015-07-17 12:34:56'), date_trunc('day', timestamptz '2015-07-17 12:34:56+00');
select timestamptz '2015-07-17 12:34:56+00' at time zone 'Asia/Tokyo', timestamp '2015-07-17 12:34:56' at time zone 'Asia/Tokyo';
select make_date(2015, 7, 17), make_time(12, 34, 56.5), make_timestamp(2015, 7, 17, 12, 34, 56), make_interval(1, 2, 0, 3);
select to_timestamp(1437136496), to_date('17 Jul 2015', 'DD Mon YYYY');
select (timestamp '2015-07-17', interval '1 day') overlaps (timestamp '2015-07-17 12:00', interval '1 day');
-- SQL value functions and the statement clock
select current_date = now()::date, current_timestamp = now(), localtimestamp = now()::timestamp, current_time(0) is not null, localtime(2) is not null;
begin;
select now() = transaction_timestamp(), now() = statement_timestamp(), clock_timestamp() >= now();
select now() = transaction_timestamp(), now() < statement_timestamp();
commit;
select now() - now(), pg_typeof(now()), pg_typeof(current_date), pg_typeof(current_time), pg_typeof(localtime), pg_typeof(localtimestamp), pg_typeof(current_timestamp(3));
-- tables
create table dt (d date, t time, tz timetz, ts timestamp, tstz timestamptz, i interval, created timestamptz default now(), day date default current_date);
insert into dt (d, t, tz, ts, tstz, i) values
  ('2015-07-17', '12:34:56', '12:34:56+02', '2015-07-17 12:34:56', '2015-07-17 12:34:56+02', '1 day'),
  ('2016-02-29', '00:00', '00:00-08', '2016-02-29 23:59:59.5', '2016-02-29 23:59:59.5-08', '2 days 3 hours'),
  ('1999-12-31', '23:59:59', '23:59:59+00', '1999-12-31 23:59:59', '1999-12-31 23:59:59+00', '-1 month'),
  (null, null, null, null, null, null);
select d, t, tz, ts, tstz, i from dt order by d;
select created = now(), day = current_date from dt where d is not null order by d limit 1;
select min(d), max(ts), min(tstz), max(t) from dt;
select d from dt where d > '2000-01-01' order by d desc;
select count(*) from dt where ts between '2000-01-01' and '2016-01-01';
select sum(i), avg(i), min(i), max(i) from dt;
select avg(i), sum(i) from dt where d is null;
select sum(i) from (values (interval '1 day'), (interval '25 hours'), (null)) v(i);
set datestyle = 'Postgres, DMY';
select d, ts, tstz from dt order by d;
set timezone = 'Australia/Sydney';
select tstz, tz from dt order by d;
reset datestyle;
reset timezone;
update dt set d = d + 1 where d = '2016-02-29';
select d from dt order by d;
select d, ts - lag(ts) over (order by d) from dt where d is not null order by d;
select distinct i from dt order by i;
select d::text, ts::text, tstz::text, i::text from dt where d = '1999-12-31';
select '2015-07-17'::date::text::date, '2015-07-17 12:00+00'::timestamptz::text::timestamptz;
-- generate_series
select * from generate_series('2015-07-17'::timestamp, '2015-07-20'::timestamp, interval '1 day');
select * from generate_series('2015-07-17 00:00+00'::timestamptz, '2015-07-17 03:00+00'::timestamptz, interval '90 minutes');
select * from generate_series('2015-07-20'::timestamp, '2015-07-17'::timestamp, interval '-1 day');
select * from generate_series('2015-07-17'::timestamp, '2015-07-20'::timestamp, interval '0');
select count(*) from generate_series('2015-01-31'::timestamp, '2015-12-31'::timestamp, interval '1 month');
select generate_series('2015-07-17'::date, '2015-07-19'::date, '1 day');
-- explain
select pg_sleep(0.01);
select pg_sleep(0);
select pg_sleep('NaN');
select pg_sleep_for('10 milliseconds');
select pg_sleep_until(now());
set statement_timeout = '50ms';
select pg_sleep(5);
reset statement_timeout;
set datestyle = 'DMY';
create function dtlit() returns date as $$ select '03/04/2020'::date $$ language sql;
select dtlit();
create function dtlit2() returns text as $$ begin return '03/04/2020'::date::text; end $$ language plpgsql;
select dtlit2();
reset datestyle;
select dtlit();
create function voidf1() returns void as 'select 1' language sql;
select voidf1();
create function voidf2() returns void as 'select pg_sleep(0)' language sql;
select voidf2();
select '12:00'::time(7);
select '2020-01-01'::timestamp(9);
select '2020-01-01'::timestamptz(8);
select '12:00'::timetz(10);
create table tw (a time(8), b timestamp(7));
select cast('12:00' as time(7));
