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
-- a sorted local join plan for EvalPlanQual keeps its join filter (the
-- Sort is the outer plan's top: postgresGetForeignPlan)
create function postgres_fdw_abs(int) returns int as $$
begin
return abs($1);
end
$$ language plpgsql immutable;
create table local_tbl (c1 int not null, c2 int not null, c3 text, constraint local_tbl_pkey primary key (c1));
insert into local_tbl select id, id % 10, to_char(id, 'FM0000') from generate_series(1, 1000) id;
analyze local_tbl;
alter server loopback options (add fdw_startup_cost '10000.0');
explain (verbose, costs off)
select * from local_tbl left join (select ft1.* from ft1 inner join ft2 on (ft1.c1 = ft2.c1 and ft1.c1 < 100 and (ft1.c1 - postgres_fdw_abs(ft2.c2)) = 0)) ss on (local_tbl.c3 = ss.c3) order by local_tbl.c1 for update of local_tbl;
alter server loopback options (drop fdw_startup_cost);
-- a conversion error's context names the column and table as the query
-- does (conversion_error_callback reads the range table)
create table conv (c1 int, c2 int, c8 text);
insert into conv values (1, 2, 'foo');
create foreign table fconv (c1 int, c2 int, c8 int) server loopback options (table_name 'conv');
select * from fconv ftx(x1, x2, x8) where x1 = 1;
select * from fconv where c1 = 1;
select ftx.x1, ft2.c2, ftx.x8 from fconv ftx(x1, x2, x8), ft2 where ftx.x1 = ft2.c1 and ftx.x1 = 1;
select ftx.x1, ft2.c2, ftx from fconv ftx(x1, x2, x8), ft2 where ftx.x1 = ft2.c1 and ftx.x1 = 1;
select sum(c2), array_agg(c8) from fconv group by c8;
analyze fconv;
-- a foreign full join of pulled-up subqueries sorted on the query's
-- pathkeys (a key equated to a constant is redundant; the nulled columns
-- are the join's)
create table t3 (c1 int primary key, c2 int, c3 text);
create table t4 (c1 int primary key, c2 int, c3 text);
insert into t3 select i, i + 1, 'AAA' || i from generate_series(1, 100) i;
insert into t4 select i, i + 1, 'AAA' || i from generate_series(1, 100, 3) i;
analyze t3;
analyze t4;
create foreign table ft4 (c1 int, c2 int, c3 text) server loopback options (table_name 't3');
create foreign table ft5 (c1 int, c2 int, c3 text) server loopback options (table_name 't4');
explain (verbose, costs off)
select t1.c1, ss.a, ss.b from (select c1 from t3 where c1 = 50) t1 inner join (select t2.c1, t3.c1 from (select c1 from ft4 where c1 between 50 and 60) t2 full join (select c1 from ft5 where c1 between 50 and 60) t3 on (t2.c1 = t3.c1) where t2.c1 is null or t2.c1 is not null) ss(a, b) on (true) order by t1.c1, ss.a, ss.b for update of t1;
select t1.c1, ss.a, ss.b from (select c1 from t3 where c1 = 50) t1 inner join (select t2.c1, t3.c1 from (select c1 from ft4 where c1 between 50 and 60) t2 full join (select c1 from ft5 where c1 between 50 and 60) t3 on (t2.c1 = t3.c1) where t2.c1 is null or t2.c1 is not null) ss(a, b) on (true) order by t1.c1, ss.a, ss.b for update of t1;
-- P1-340r: only the partitions pruning keeps get range table entries
-- (expand_partitioned_rtentry), so the remote aliases match stock's; not
-- by quals over an outer join's outer side or nulled columns
set enable_partitionwise_join = on;
create table fprt1 (a int, b int, c varchar) partition by range (a);
create table fprt1_p1 (like fprt1);
create table fprt1_p2 (like fprt1);
insert into fprt1_p1 select i, i, to_char(i/50, 'FM0000') from generate_series(0, 249, 2) i;
insert into fprt1_p2 select i, i, to_char(i/50, 'FM0000') from generate_series(250, 499, 2) i;
create foreign table ftprt1_p1 partition of fprt1 for values from (0) to (250) server loopback options (table_name 'fprt1_p1', use_remote_estimate 'true');
create foreign table ftprt1_p2 partition of fprt1 for values from (250) to (500) server loopback options (table_name 'fprt1_p2');
create table fprt2 (a int, b int, c varchar) partition by range (b);
create table fprt2_p1 (like fprt2);
create table fprt2_p2 (like fprt2);
insert into fprt2_p1 select i, i, to_char(i/50, 'FM0000') from generate_series(0, 249, 3) i;
insert into fprt2_p2 select i, i, to_char(i/50, 'FM0000') from generate_series(250, 499, 3) i;
create foreign table ftprt2_p1 (b int, c varchar, a int) server loopback options (table_name 'fprt2_p1', use_remote_estimate 'true');
alter table fprt2 attach partition ftprt2_p1 for values from (0) to (250);
create foreign table ftprt2_p2 partition of fprt2 for values from (250) to (500) server loopback options (table_name 'fprt2_p2', use_remote_estimate 'true');
analyze fprt1;
analyze fprt2;
explain (verbose, costs off)
select t1.a, t2.b, t2.c from fprt1 t1 left join (select * from fprt2 where a < 10) t2 on (t1.a = t2.b and t1.b = t2.a) where t1.a < 10 order by 1, 2, 3;
select t1.a, t2.b, t2.c from fprt1 t1 left join (select * from fprt2 where a < 10) t2 on (t1.a = t2.b and t1.b = t2.a) where t1.a < 10 order by 1, 2, 3;
explain (verbose, costs off)
select t1.a, t2.b from fprt1 t1 left join fprt2 t2 on t1.a = t2.b and t2.b > 400 where t1.a > 480;
select count(*), count(t2.b) from fprt1 t1 left join fprt2 t2 on t1.a = t2.b and t1.a < 10;
select count(*) from fprt1 t1 left join fprt2 t2 on t1.a = t2.b where t2.b is null and t1.a < 20;
select count(*), count(t1.a), count(t2.b) from fprt1 t1 full join fprt2 t2 on t1.a = t2.b and t2.b < 10;
reset enable_partitionwise_join;
-- P1-397: partitionwise aggregation over a whole-row reference: each
-- partition's scan returns its converted whole row
create table wpa (a int, b int, c text) partition by range (a);
create table wpa_p1 (like wpa);
create table wpa_p2 (like wpa);
insert into wpa_p1 select i % 10, i % 50, 'x' from generate_series(1, 300) i;
insert into wpa_p2 select i % 10 + 10, i % 50, 'y' from generate_series(1, 300) i;
create foreign table fwpa_p1 partition of wpa for values from (0) to (10) server loopback options (table_name 'wpa_p1');
create foreign table fwpa_p2 partition of wpa for values from (10) to (20) server loopback options (table_name 'wpa_p2');
analyze wpa;
set enable_partitionwise_aggregate = true;
explain (verbose, costs off)
select a, count(t1) from wpa t1 group by a having avg(b) < 22 order by 1;
select a, count(t1) from wpa t1 group by a having avg(b) < 22 order by 1;
explain (verbose, costs off)
select b, count(t1), max(t1::text) from wpa t1 group by b order by 1 limit 3;
select b, count(t1), max(t1::text) from wpa t1 group by b order by 1 limit 3;
reset enable_partitionwise_aggregate;
