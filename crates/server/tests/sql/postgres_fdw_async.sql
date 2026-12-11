-- P1-340e: postgres_fdw async Append (async_capable), over loopback servers.
create extension postgres_fdw;
do $d$ begin
  execute $$create server loopback foreign data wrapper postgres_fdw options (dbname '$$ || current_database()
    || $$', port '$$ || current_setting('port') || $$', host '$$ || current_setting('unix_socket_directories') || $$')$$;
  execute $$create server loopback2 foreign data wrapper postgres_fdw options (dbname '$$ || current_database()
    || $$', port '$$ || current_setting('port') || $$', host '$$ || current_setting('unix_socket_directories') || $$')$$;
end $d$;
create user mapping for current_user server loopback options (user 'postgres');
create user mapping for current_user server loopback2 options (user 'postgres');
alter server loopback options (add async_capable 'true');
alter server loopback2 options (add async_capable 'true');
create function same_505(int, int) returns bool language sql immutable as 'select $1 = $2';
create operator === (leftarg = int, rightarg = int, procedure = same_505);
create table async_pt (a int, b int, c text) partition by range (a);
create table base_tbl1 (a int, b int, c text);
create table base_tbl2 (a int, b int, c text);
create foreign table async_p1 partition of async_pt for values from (1000) to (2000)
  server loopback options (table_name 'base_tbl1');
create foreign table async_p2 partition of async_pt for values from (2000) to (3000)
  server loopback2 options (table_name 'base_tbl2');
create table async_p3 partition of async_pt for values from (3000) to (4000);
insert into async_p1 select 1000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
insert into async_p2 select 2000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
insert into async_p3 select 3000 + i, i, to_char(i, 'FM0000') from generate_series(0, 999, 5) i;
analyze async_pt;
-- the async subplans, a plain Append's only
explain (verbose, costs off) select * from async_pt where b % 100 = 0;
select * from async_pt where b % 100 = 0 order by a;
explain (verbose, costs off) select * from async_pt where a < 2000;
explain (verbose, costs off) select count(*) from async_pt where a < 3000;
-- the sync subplan's rows come while the async ones are pending
explain (verbose, costs off) select * from async_pt t1 where t1.b === 505 limit 1;
explain (analyze, costs off, summary off, timing off, buffers off)
  select * from async_pt t1 where t1.b === 505 limit 1;
select * from async_pt t1 where t1.b === 505 limit 1;
-- a rescanned async Append
select o.x from (values (2505), (3505)) o(x),
  lateral (select a from async_pt where a = o.x or a = 1505 limit 1) s order by o.x;
-- UNION ALL members
explain (verbose, costs off)
  (select a, b, 'AAA' || c from async_p1 where b < 10) union all (select a, b, 'AAA' || c from async_p2 where b < 10);
-- off: by the table's option, by enable_async_append
alter foreign table async_p2 options (add async_capable 'false');
explain (costs off) select * from async_pt;
alter foreign table async_p2 options (drop async_capable);
set enable_async_append = off;
explain (costs off) select * from async_pt;
reset enable_async_append;
explain (analyze, costs off, summary off, timing off, buffers off) select * from async_pt where a < 0;
copy async_pt to stdout;
-- a foreign table's inheritance children
create foreign table foreign_tbl (a int, b int) server loopback options (table_name 'base_tbl1');
create foreign table foreign_tbl2 () inherits (foreign_tbl) server loopback2 options (table_name 'base_tbl2');
explain (verbose, costs off) select count(*) from foreign_tbl where b < 20;
select count(*) from foreign_tbl where b < 20;
-- P1-367: RETURNING old/new of foreign tables (row by row: old is the
-- row the remote DELETE sent back, the old whole row of an UPDATE)
create table rt_base (c1 int primary key, c2 int, c3 text);
create table rt_other (c1 int primary key, c2 int, c3 text);
create table rt_third (c1 int primary key, c2 int);
insert into rt_base select i, i % 10, to_char(i, 'FM0000') from generate_series(1, 100) i;
insert into rt_other select i, i + 1, 'o' || i from generate_series(1, 20) i;
insert into rt_third select i, i * 2 from generate_series(1, 20, 3) i;
create foreign table rt_ft (c1 int, c2 int, c3 text) server loopback options (table_name 'rt_base');
create foreign table rt_fo (c1 int, c2 int, c3 text) server loopback options (table_name 'rt_other');
create foreign table rt_f3 (c1 int, c2 int) server loopback options (table_name 'rt_third');
analyze rt_ft;
analyze rt_fo;
analyze rt_f3;
begin;
explain (verbose, costs off) delete from rt_ft where c1 % 10 = 6 and c1 < 40 returning old.c1, c3;
delete from rt_ft where c1 % 10 = 6 and c1 < 40 returning old.c1, c3;
with d as (delete from rt_ft where c1 % 10 = 7 returning old.*, new.*, old, new) select * from d order by 1;
with u as (update rt_ft set c2 = c2 + 400, c3 = c3 || '_x' where c1 % 10 = 8 returning old.*, new.*)
  select * from u order by 1;
update rt_ft set c2 = c2 + 1 where c1 = 9 returning old.c2, new.c2, old, new;
insert into rt_ft values (201, 1, 'a'), (202, 2, 'b') returning old, new, old.*, new.*;
alter foreign table rt_ft options (add batch_size '10');
insert into rt_ft values (203, 1, 'a'), (204, 2, 'b') returning old.c1, new.c1;
insert into rt_ft values (205, 1, 'a'), (206, 2, 'b');
with d as (delete from rt_ft where c1 > 200 returning old.c1, new.c1, c1) select * from d order by 1;
rollback;
-- direct modify of a join: one remote UPDATE .. FROM / DELETE .. USING
begin;
explain (verbose, costs off)
  update rt_ft set c2 = rt_ft.c2 + 500, c3 = rt_fo.c3 || rt_ft.c3 from rt_fo where rt_fo.c1 = rt_ft.c2 and rt_fo.c1 % 2 = 1;
update rt_ft set c2 = rt_ft.c2 + 500, c3 = rt_fo.c3 || rt_ft.c3 from rt_fo where rt_fo.c1 = rt_ft.c2 and rt_fo.c1 % 2 = 1;
select * from rt_ft where c2 > 500 order by c1 limit 5;
explain (verbose, costs off)
  update rt_ft set c3 = 'foo' from rt_fo inner join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 50 and rt_ft.c2 = rt_fo.c1 returning rt_ft, rt_ft.*, rt_fo, rt_fo.*;
with u as (update rt_ft set c3 = 'foo' from rt_fo inner join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 50 and rt_ft.c2 = rt_fo.c1 returning rt_ft, rt_ft.*, rt_fo, rt_fo.*) select * from u order by 2;
explain (verbose, costs off)
  update rt_ft set c3 = rt_fo.c3 from rt_fo left join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 80 and rt_ft.c2 = rt_fo.c1 returning rt_ft.c1, rt_fo, rt_f3.c2, rt_ft.tableoid::regclass;
with u as (update rt_ft set c3 = rt_fo.c3 from rt_fo left join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 80 and rt_ft.c2 = rt_fo.c1 returning rt_ft.c1, rt_fo, rt_f3.c2, rt_ft.tableoid::regclass)
  select * from u order by c1;
update rt_ft set c3 = 'bar' from rt_fo where rt_ft.c1 = 41 and rt_fo.c1 = rt_ft.c2 returning rt_ft.tableoid::regclass;
explain (verbose, costs off)
  delete from rt_ft using rt_fo left join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 60 and rt_ft.c1 % 10 = 0 and rt_ft.c2 = rt_fo.c1 returning 100;
delete from rt_ft using rt_fo left join rt_f3 on (rt_fo.c1 = rt_f3.c1)
  where rt_ft.c1 > 60 and rt_ft.c1 % 10 = 0 and rt_ft.c2 = rt_fo.c1 returning 100;
with d as (delete from rt_ft using rt_fo where rt_ft.c1 > 90 and rt_ft.c2 = rt_fo.c1
  returning old.c1, rt_fo.c1 as f) select * from d order by 1;
with d as (delete from rt_ft using rt_fo where rt_ft.c2 = rt_fo.c1 + 1 and rt_ft.c1 < 30
  returning rt_fo.*, rt_ft.c1 as x) select * from d order by x;
select count(*), sum(c2) from rt_ft;
rollback;
-- P1-340h: ANALYZE with import_stats copies the remote statistics
create table si_t (c1 int, c2 text);
create foreign table si_ft (c1 int, c2 text, cx int) server loopback options (table_name 'si_t', import_stats 'true');
alter foreign table si_ft alter column cx options (add column_name 'c1');
analyze si_ft;
insert into si_t select g % 7, 'v' || (g % 3) from generate_series(1, 100) g;
analyze si_t;
alter table si_t alter column c2 set statistics 0;
analyze si_t;
analyze si_ft;
alter table si_t alter column c2 set statistics default;
analyze si_t;
analyze verbose si_ft (c1, cx);
analyze verbose si_ft;
select relpages, reltuples from pg_class where relname in ('si_t', 'si_ft') order by relname;
select attname, null_frac, avg_width, n_distinct, most_common_vals::text, most_common_freqs
  from pg_stats where tablename in ('si_t', 'si_ft') order by tablename, attname;
create view si_v as select * from si_t;
create foreign table si_fv (c1 int) server loopback options (table_name 'si_v', import_stats 'true');
analyze si_fv;
create statistics si_s (dependencies) on c1, c2 from si_ft;
analyze si_ft;
-- column aliases skip dropped columns (buildRelationAliases)
create table da_t (c0 int, c1 int, c2 int);
insert into da_t values (0, 1, 2);
alter table da_t drop column c0;
select * from da_t x(a, b);
select a, b, x from da_t x(a, b);
select * from da_t x(a, b, c);
create foreign table da_ft (c0 int, c1 int, c2 int) server loopback options (table_name 'da_t');
alter foreign table da_ft drop column c0;
select x1, x2 from da_ft ftx(x1, x2) where x1 = 1;
-- COPY into a foreign table: AFTER ROW triggers see the remote's row; errors carry COPY's context
create table cp_loc (f1 int constraint cp_pos check (f1 >= 0), f2 text);
create foreign table cp_rem (f1 int, f2 text) server loopback options (table_name 'cp_loc');
create function cp_bi() returns trigger language plpgsql as $$ begin new.f2 := new.f2 || ' trig'; return new; end $$;
create function cp_ai() returns trigger language plpgsql as $$ begin raise notice 'NEW: %', new; return new; end $$;
create trigger cp_bi before insert on cp_loc for each row execute function cp_bi();
create trigger cp_ai after insert on cp_rem for each row execute function cp_ai();
copy cp_rem from stdin;
1	foo
2	bar
\.
drop trigger cp_ai on cp_rem;
copy cp_rem from stdin;
-1	xyzzy
\.
alter foreign table cp_rem options (add batch_size '2');
copy cp_rem from stdin;
3	baz
-1	xyzzy
\.
select * from cp_rem order by f1;
-- a transaction made read-only after a remote write commits the remote one read-only
create table ro_loc (f1 int, f2 text);
create function ro_trig() returns trigger language plpgsql as $$
begin update public.ro_loc set f2 = f2 || f2 where f1 = new.f1; return null; end $$;
create constraint trigger ro_defer after insert on ro_loc deferrable initially deferred
  for each row execute procedure ro_trig();
create foreign table ro_rem (f1 int, f2 text) server loopback options (table_name 'ro_loc');
start transaction;
insert into ro_rem values (3, 'baz');
set transaction read only;
commit;
select * from ro_rem;
