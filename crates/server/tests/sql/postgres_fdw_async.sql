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
