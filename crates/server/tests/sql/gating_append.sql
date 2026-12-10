-- P1-357: a pseudoconstant qual of a lone appendrel is checked by a gating
-- Result over each member (allpaths.c set_append_rel_size,
-- createplan.c create_gating_plan), not one Result over the Append.
create table pt (a int, b text) partition by range (a);
create table pt1 partition of pt for values from (0) to (10);
create table pt2 partition of pt for values from (10) to (20);
create table ip (a int);
create table ic1 () inherits (ip);
create table ic2 () inherits (ip);
create table u1 (a int);
create table u2 (a int);
insert into pt values (1, 'x'), (15, 'y');
insert into ic1 values (2);
insert into u1 values (3);
insert into u2 values (4);
explain (costs off) select * from pt where current_user = session_user;
explain (costs off, verbose) select * from pt where current_user = session_user;
explain (costs off, verbose) select b from pt where a < 15 and current_user = session_user;
explain (costs off, verbose) select a + 1 from pt where current_user = session_user;
explain (costs off) select * from pt where a = 15 and current_user = session_user;
explain (costs off) select * from pt where a = 100 and current_user = session_user;
explain (costs off) select * from pt where current_user = session_user and random() >= 0;
explain (costs off) select count(*) from pt where current_user = session_user;
explain (costs off) select * from pt where a < 25 and current_user = session_user order by a;
explain (costs off, verbose) select * from ip where current_user = session_user;
explain (costs off) select * from ip where current_user = session_user order by a;
explain (costs off) select * from (select a from u1 union all select a from u2) s
  where current_user = session_user;
explain (costs off) select * from (select a from u1 union all select a + 1 from u2 group by a) s
  where current_user = session_user;
explain (costs off) select * from (select 1 as x union all select 2) s where current_user = session_user;
explain (costs off) select * from (select 1 as x union all select 2) s
  where current_user = session_user and x = 1;
select * from pt where current_user = session_user order by a;
select * from pt where current_user <> session_user;
select * from ip where current_user = session_user;
select * from (select a from u1 union all select a + 1 from u2 group by a) s
  where current_user = session_user order by a;
select * from (select 1 as x union all select 2) s where current_user = session_user;
-- sub-partitions, a Merge Append over index scans
create table sp (a int, b int) partition by range (a);
create table sp1 partition of sp for values from (0) to (10) partition by range (b);
create table sp11 partition of sp1 for values from (0) to (10);
create table sp12 partition of sp1 for values from (10) to (20);
create table sp2 partition of sp for values from (10) to (20);
create index on sp (a);
explain (costs off) select * from sp where current_user = session_user;
set enable_seqscan = off;
explain (costs off) select * from sp where current_user = session_user order by a limit 1;
reset enable_seqscan;
-- a generic plan's parameter
prepare q(int) as select * from pt where $1 = 1;
set plan_cache_mode = force_generic_plan;
explain (costs off) execute q(1);
execute q(1);
execute q(2);
reset plan_cache_mode;
-- a parallel Append: the gates under the Gather
insert into pt select g % 20, 'x' from generate_series(1, 200000) g;
analyze pt;
explain (costs off) select count(*) from pt where current_user = session_user;
select count(*) from pt where current_user = session_user;
explain (costs off) update pt set b = 'z' where current_user = session_user;
-- postgres_fdw foreign partitions: the qual isn't shipped, and the gate
-- keeps the scans synchronous
create extension postgres_fdw;
do $d$ begin
  execute $$create server loopback foreign data wrapper postgres_fdw options (dbname '$$ || current_database()
    || $$', port '$$ || current_setting('port') || $$', host '$$ || current_setting('unix_socket_directories') || $$', async_capable 'true')$$;
end $d$;
create user mapping for current_user server loopback options (user 'postgres');
create table fpt (a int, b int, c text) partition by range (a);
create table fbase1 (a int, b int, c text);
create table fbase2 (a int, b int, c text);
create foreign table fp1 partition of fpt for values from (1000) to (2000)
  server loopback options (table_name 'fbase1');
create foreign table fp2 partition of fpt for values from (2000) to (3000)
  server loopback options (table_name 'fbase2');
create table fp3 partition of fpt for values from (3000) to (4000);
insert into fpt values (1005, 5, 'a'), (2005, 5, 'b'), (3005, 5, 'c');
analyze fpt;
explain (verbose, costs off) select * from fpt where current_user = session_user;
explain (verbose, costs off) select * from fpt where b < 10 and current_user = session_user;
explain (verbose, costs off)
  select * from ((select * from fp1 where b < 10) union all (select * from fp2 where b < 10)) s
  where current_user = session_user;
select * from fpt where current_user = session_user order by a;
