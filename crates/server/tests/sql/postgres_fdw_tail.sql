-- P1-340q: postgres_fdw.sql's last differences, over a loopback server.
create extension postgres_fdw;
do $d$ begin
  execute $$create server loopback foreign data wrapper postgres_fdw options (dbname '$$ || current_database()
    || $$', port '$$ || current_setting('port') || $$', host '$$ || current_setting('unix_socket_directories') || $$')$$;
end $d$;
create user mapping for current_user server loopback options (user 'postgres');
-- a Limit over a partitioned table's Append whose members return a
-- constant shows it as a constant (setrefs.c set_dummy_tlist_references)
create table pt (a int, b int) partition by range (a);
create table pt1 partition of pt for values from (0) to (100);
create table pt2 partition of pt for values from (100) to (200);
create table bt1 (a int, b int);
create table bt2 (a int, b int);
create table fpt (a int, b int) partition by range (a);
create foreign table fp1 partition of fpt for values from (0) to (100) server loopback options (table_name 'bt1');
create foreign table fp2 partition of fpt for values from (100) to (200) server loopback options (table_name 'bt2');
explain (verbose, costs off)
select o.x from (values (25), (35)) o(x), lateral (select a from pt where a = o.x or a = 15 limit 1) s order by o.x;
explain (verbose, costs off)
select o.x from (values (25), (35)) o(x), lateral (select a from fpt where a = o.x or a = 15 limit 1) s order by o.x;
explain (verbose, costs off) select 1 from pt limit 1;
explain (verbose, costs off) select 1 union all select 2 limit 1;
-- CLOSE of a cursor whose remote connection broke reports the remote
-- error (PortalCleanup: ExecutorEnd, postgresEndForeignScan)
create table loc (a int);
insert into loc select generate_series(1, 5);
create foreign table floc (a int) server loopback options (table_name 'loc');
create view my_backend_pid (pid) as select pg_backend_pid();
create foreign table remote_backend_pid (pid int) server loopback options (table_name 'my_backend_pid');
create function wait_for_backend_termination(int) returns void as $$
  begin
    while (select count(*) from pg_stat_activity where pid = $1) > 0
    loop
      perform pg_stat_clear_snapshot();
    end loop;
  end
$$ language plpgsql;
set client_min_messages = 'ERROR';
begin;
declare c cursor for select * from floc order by a;
fetch c;
savepoint s;
create temp table rp as select pid from remote_backend_pid;
select pg_terminate_backend(pid) from rp;
select wait_for_backend_termination(pid) from rp;
rollback to savepoint s;
do $$ begin perform pid from remote_backend_pid; end $$;
rollback to savepoint s;
release savepoint s;
close c;
abort;
begin;
declare c cursor for select * from floc order by a;
fetch c;
close c;
fetch c;
abort;
reset client_min_messages;
-- a join clause between a pulled-up constant and a column makes the
-- column's order useful (mergeopfamilies, get_useful_ecs_for_relation):
-- the sorted remote scan at no extra cost wins (add_path)
create table t1 (c1 int primary key, c2 int, c3 text);
insert into t1 select i, i % 10, 'x' || i from generate_series(1, 1000) i;
analyze t1;
create foreign table ft1 (c1 int, c2 int, c3 text) server loopback options (table_name 't1');
create foreign table ft2 (c1 int, c2 int, c3 text) server loopback options (table_name 't1', use_remote_estimate 'true');
explain (verbose, costs off)
select q.a, ft2.c1 from (select 13 from ft1 where c1 = 13) q(a) right join ft2 on (q.a = ft2.c1) where ft2.c1 between 10 and 15;
select q.a, ft2.c1 from (select 13 from ft1 where c1 = 13) q(a) right join ft2 on (q.a = ft2.c1) where ft2.c1 between 10 and 15;
explain (verbose, costs off)
select q.a, ft2.c1 from (select 13 from ft1 where c1 = 13) q(a) right join ft2 on (ft2.c1 = q.a) where ft2.c1 between 10 and 15;
