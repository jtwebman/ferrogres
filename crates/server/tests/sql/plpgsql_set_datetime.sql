-- SET of date/time and output GUCs inside procedural code applies to the
-- statements after it in the same call (P1-66b)
set timezone = 'UTC';
set datestyle = 'ISO, MDY';
do $$ begin
  set timezone = 'UTC';
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  set timezone = 'Asia/Tokyo';
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  raise notice '%', '2024-04-03 12:00'::timestamptz::text;
  raise notice '%', (select (timestamptz '2024-04-03 00:00:00+00')::text);
end $$;
show timezone;
select (timestamptz '2024-04-03 00:00:00+00')::text;
reset timezone;
set timezone = 'UTC';
do $$ begin
  set datestyle = 'SQL, DMY';
  raise notice '%', '2024-04-03'::date::text;
  raise notice '%', '03/04/2024'::date::text;
  set datestyle to German;
  raise notice '%', (timestamp '2024-04-03 01:02:03')::text;
  set intervalstyle = 'sql_standard';
  raise notice '%', interval '1 day 2 hours'::text;
  set intervalstyle = 'iso_8601';
  raise notice '%', interval '1 day 2 hours'::text;
  set extra_float_digits = 3;
  raise notice '%', 0.1::float8::text;
  set extra_float_digits = 0;
  raise notice '%', 0.1::float8::text;
  set bytea_output = 'escape';
  raise notice '%', 'ab'::bytea::text;
  set bytea_output = 'hex';
  raise notice '%', 'ab'::bytea::text;
end $$;
show datestyle;
show intervalstyle;
select '2024-04-03'::date::text, interval '1 day'::text;
reset datestyle;
reset intervalstyle;
reset extra_float_digits;
-- set_config, session and local
do $$ begin
  perform set_config('TimeZone', 'America/New_York', false);
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  perform set_config('DateStyle', 'SQL', true);
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  perform set_config('bytea_output', 'escape', true);
  raise notice '%', 'ab'::bytea::text;
end $$;
select (timestamptz '2024-04-03 00:00:00+00')::text, 'ab'::bytea::text;
set timezone = 'UTC';
-- functions, with and without SET clauses
create function sd_f() returns text language plpgsql as $$
begin
  set timezone = 'Asia/Tokyo';
  return (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
select sd_f();
select (timestamptz '2024-04-03 00:00:00+00')::text;
set timezone = 'UTC';
create function sd_g() returns text language plpgsql set timezone = 'Europe/Paris' as $$
declare r text;
begin
  r := (timestamptz '2024-04-03 00:00:00+00')::text;
  set timezone = 'Asia/Tokyo';
  return r || ' / ' || (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
select sd_g();
select (timestamptz '2024-04-03 00:00:00+00')::text;
create function sd_h() returns text language plpgsql set datestyle = 'German' as $$
begin
  perform set_config('DateStyle', 'SQL, DMY', false);
  return '2024-04-03'::date::text;
end $$;
select sd_h();
select '2024-04-03'::date::text;
-- SQL-language function
create function sd_s() returns text language sql as $$
  select set_config('TimeZone', 'Asia/Tokyo', false);
  select (timestamptz '2024-04-03 00:00:00+00')::text;
$$;
select sd_s();
select (timestamptz '2024-04-03 00:00:00+00')::text;
set timezone = 'UTC';
-- a plpgsql function calling a SQL function that runs SET
create function sd_s2() returns void language sql as $$
  set timezone = 'America/New_York';
$$;
do $$ begin
  perform sd_s2();
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
set timezone = 'UTC';
-- procedures, with COMMIT in between
create procedure sd_p() language plpgsql as $$
begin
  set timezone = 'Asia/Tokyo';
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  commit;
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
  set timezone = 'Europe/Paris';
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
call sd_p();
show timezone;
set timezone = 'UTC';
do $$ begin
  call sd_p();
  raise notice 'after call: %', (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
set timezone = 'UTC';
create procedure sd_p2() language plpgsql set datestyle = 'SQL' as $$
begin
  raise notice '%', '2024-04-03'::date::text;
  set datestyle = 'German';
  raise notice '%', '2024-04-03'::date::text;
end $$;
call sd_p2();
show datestyle;
-- exceptions roll a SET back
do $$ begin
  begin
    set timezone = 'Asia/Tokyo';
    raise notice 'in block: %', (timestamptz '2024-04-03 00:00:00+00')::text;
    perform 1/0;
  exception when division_by_zero then
    raise notice 'handler: %', (timestamptz '2024-04-03 00:00:00+00')::text;
  end;
  raise notice 'after: %', (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
do $$ begin
  begin
    set datestyle = 'German';
    set extra_float_digits = -3;
    raise exception 'boom';
  exception when others then
    raise notice '% %', '2024-04-03'::date::text, (1.0/3)::float8::text;
  end;
end $$;
-- SET LOCAL lasts to the end of the transaction
begin;
do $$ begin
  set local timezone = 'Asia/Tokyo';
  raise notice '%', (timestamptz '2024-04-03 00:00:00+00')::text;
end $$;
select (timestamptz '2024-04-03 00:00:00+00')::text;
commit;
select (timestamptz '2024-04-03 00:00:00+00')::text;
-- a function that sets the zone, called in a select list (values the
-- statement computes after it still use the statement's zone: not tested)
select (timestamptz '2024-04-03 00:00:00+00')::text, sd_f();
set timezone = 'UTC';
-- transaction statements in SQL functions and procedures
create table sd_t (a int);
create procedure sd_c() language sql as $$ insert into sd_t values (1); commit; $$;
call sd_c();
create procedure sd_c2() language sql as $$ rollback; $$;
call sd_c2();
create procedure sd_c3() language sql as $$ insert into sd_t values (2); savepoint a; $$;
call sd_c3();
create function sd_c4() returns int language sql as $$ begin; select 1; $$;
select sd_c4();
create function sd_c5() returns int language sql as $$ select 1; release a; $$;
select sd_c5();
create procedure sd_c6() language sql begin atomic insert into sd_t values (3); end;
call sd_c6();
do $$ begin call sd_c(); end $$;
select * from sd_t;
create procedure sd_c7(out x int) language sql as $$ select 1; reset datestyle $$;
create function sd_c8() returns int language sql as $$ call sd_c6() $$;
create function sd_c9() returns void language sql as $$ select 1; reset datestyle $$;
select sd_c9();
