-- P1-351: CREATE SCHEMA elements run with search_path = the new schema.
create table sp_log (sp text, cs text);
create function sp_peek(i int) returns int language plpgsql as
$$ begin insert into public.sp_log values (current_setting('search_path'), current_schema()); return i; end $$;
set search_path = public, pg_catalog;
create schema "Sp One"
  create table pt (a int) partition by range (a)
  create table pt1 partition of pt for values from (0) to (public.sp_peek(2));
select * from sp_log;
show search_path;
set search_path = '';
create schema sp_two
  create table pt (a int) partition by range (a)
  create table pt1 partition of pt for values from (0) to (public.sp_peek(3));
select * from public.sp_log;
show search_path;
set search_path = public;
create schema sp_err
  create table pt (a int) partition by range (a)
  create table pt1 partition of pt for values from (0) to (public.sp_peek(4))
  create table pt2 partition of nosuch for values from (0) to (1);
show search_path;
select * from sp_log;
