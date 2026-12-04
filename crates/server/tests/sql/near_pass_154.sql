-- function SET clauses apply for the call, also under an inlinable SQL body
set work_mem = '3MB';
create function np154_report(text) returns text as $$ select current_setting($1) $$
language sql set work_mem = '1MB';
select np154_report('work_mem'), current_setting('work_mem');
alter function np154_report(text) set work_mem = '2MB';
select np154_report('work_mem'), current_setting('work_mem');
alter function np154_report(text) reset all;
select np154_report('work_mem'), current_setting('work_mem');
-- SET LOCAL is restricted by a function SET option
create function np154_f(int) returns text as $$
begin
  set local work_mem = '2MB';
  return current_setting('work_mem');
end $$ language plpgsql set work_mem = '1MB';
select np154_f(0), current_setting('work_mem');
drop function np154_f(int);
drop function np154_report(text);
reset work_mem;

-- a bad text search configuration in a function SET: NOTICE, then an ERROR
-- only if check_function_bodies is on or when called
create function np154_bad() returns int as $$ select 1 $$ language sql
set default_text_search_config = no_such_config;
set check_function_bodies = off;
create function np154_bad() returns int as $$ select 1 $$ language sql
set default_text_search_config = no_such_config;
select np154_bad();
reset check_function_bodies;
drop function np154_bad();

-- own pg_locks virtualxid row, own query_id
select count(*) > 0 from pg_locks;
select locktype, mode, granted from pg_locks where pid = pg_backend_pid() and locktype = 'virtualxid';
set compute_query_id = on;
select query_id is not null from pg_stat_activity where pid = pg_backend_pid();
reset compute_query_id;

-- composite type used by a domain CHECK: altering rebuilds the constraint
create type np154_ct as (r float8, i float8);
create domain np154_d as np154_ct;
alter domain np154_d add constraint c1 check ((value).r > 0);
comment on constraint c1 on domain np154_d is 'random commentary';
select row(0,1)::np154_d;
alter type np154_ct alter attribute r type varchar;
alter type np154_ct alter attribute r type bigint;
alter type np154_ct drop attribute r;
alter type np154_ct drop attribute i;
select conname, obj_description(oid, 'pg_constraint') from pg_constraint where contypid = 'np154_d'::regtype;
drop type np154_ct cascade;

-- set-returning operator
create operator |@@| (procedure = unnest, rightarg = anyarray);
select |@@|array[1,2,3];
drop operator |@@| (none, anyarray);
