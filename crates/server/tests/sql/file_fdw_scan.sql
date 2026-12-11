-- P1-323: Foreign Scans through file_fdw (@DATA@: contrib/file_fdw/data).
create extension file_fdw;
create server fs foreign data wrapper file_fdw;
create foreign table ft_csv (a int2, b float4) server fs
  options (format 'csv', filename '@DATA@/agg.csv', header 'true', delimiter ';', quote '@', escape '"', null '');
create foreign table ft_text (a int2, b float4) server fs
  options (format 'text', filename '@DATA@/agg.data', delimiter '	', null '\N');
create foreign table ft_prog (x int, y text) server fs
  options (program 'printf "1,one\n2,two\n3,three\n"', format 'csv');
-- scans, costs from the file size, the wrapper's EXPLAIN lines
explain select * from ft_csv;
explain select * from ft_csv where a > 10;
explain (costs off) select * from ft_csv c join ft_text t on t.a = c.a;
explain select * from ft_csv c join ft_text t on t.a = c.a;
select * from ft_csv c join ft_text t on t.a = c.a order by c.a;
select * from ft_prog order by x;
explain (verbose) select * from ft_prog;
explain (costs off, format json) select * from ft_csv;
explain (analyze, costs off, timing off, summary off, buffers off) select * from ft_csv where a > 0;
select count(*), sum(b) from ft_text;
select a from ft_csv where b > 1 order by a;
create table loc (a int2, w text);
insert into loc values (0, 'zero'), (42, 'answer'), (7, 'seven');
select * from loc left join ft_csv using (a) order by a;
explain (costs off) select * from loc left join ft_csv using (a) order by a;
select * from loc where a in (select a from ft_text) order by a;
prepare p(int) as select * from ft_csv where a = $1;
execute p(42);
execute p(0);
deallocate p;
-- a partition and an inheritance child
create table pt (a int, b text) partition by list (a);
create foreign table pt1 partition of pt for values in (1) server fs
  options (format 'csv', filename '@DATA@/list1.csv', delimiter ',');
create table pt2 partition of pt for values in (2);
insert into pt values (2, 'local');
select tableoid::regclass, * from pt order by a, b;
explain (costs off) select * from pt where a = 1;
explain (costs off) select * from pt;
explain select * from pt;
select count(*) from pt join ft_csv on ft_csv.a + 1 = pt.a;
insert into pt values (1, 'x');
update pt set b = 'y' where a = 1;
update pt set a = 1 where a = 2;
delete from pt where a = 1;
merge into pt t using (values (1, 'x')) s(a, b) on t.a = s.a when matched then delete;
-- every partition excluded: a no-op, pruning off or on (file_fdw.sql)
drop table pt2;
set enable_partition_pruning to off;
delete from pt where false;
update pt set b = 'x' where false;
explain (verbose, costs off) update pt set b = 'x' where false;
merge into pt t using (values (1, 'x'::text)) as s(a, b) on false when matched then update set b = s.b;
set enable_partition_pruning to on;
delete from pt where false;
update pt set b = 'x' where false;
explain (verbose, costs off) update pt set b = 'x' where false;
merge into pt t using (values (1, 'x'::text)) as s(a, b) on false when matched then update set b = s.b;
reset enable_partition_pruning;
create table par (a int2, b float4);
alter foreign table ft_csv inherit par;
select tableoid::regclass, * from par order by a;
explain (costs off) select * from par where b > 1;
select tableoid::regclass, * from par for update;
update par set a = 1;
alter foreign table ft_csv no inherit par;
-- analyze: later estimates scale its density by the file size
analyze ft_csv;
select relpages, reltuples from pg_class where relname = 'ft_csv';
select attname, null_frac, n_distinct from pg_stats where tablename = 'ft_csv' order by attname;
explain select * from ft_csv;
explain select * from ft_csv where a = 100;
analyze ft_prog;
-- errors
create foreign data wrapper nohandler;
create server nh foreign data wrapper nohandler;
create foreign table ft_nh (a int) server nh;
select * from ft_nh;
explain select * from ft_nh;
insert into ft_nh values (1);
analyze ft_nh;
truncate ft_csv;
insert into ft_csv values (1, 2);
update ft_csv set a = 1;
delete from ft_csv;
select xmin from ft_csv;
select ctid, tableoid::regclass from ft_csv limit 1;
create foreign table ft_missing (a int) server fs options (filename '@DATA@/nonexistent.csv');
explain (analyze, costs off, timing off, summary off) select * from ft_missing;
explain select * from ft_missing;
create foreign table ft_dir (a int) server fs options (filename '@DATA@', format 'csv');
explain (analyze, costs off, timing off, summary off) select * from ft_dir;
create foreign table ft_prog_fail (a int) server fs options (program 'exit 3');
explain (analyze, costs off, timing off, summary off) select * from ft_prog_fail;
create foreign table ft_bad (a int2, b float4) server fs
  options (format 'csv', filename '@DATA@/agg.bad', header 'true', delimiter ';', quote '@', escape '"', null '');
select * from ft_bad;
alter foreign table ft_bad options (add on_error 'ignore', log_verbosity 'verbose');
explain (analyze, costs off, timing off, summary off, buffers off) select * from ft_bad;
alter foreign table ft_csv options (add filename 'x');
alter foreign table ft_csv options (set format 'binary');
select * from ft_csv;
alter foreign table ft_csv options (set format 'csv');
alter foreign table ft_csv alter column a options (force_null 'maybe');
create foreign table ft_opts (a int) server fs options (filename 'x', program 'y');
create foreign table ft_opts (a int) server fs options (filenam 'x');
create foreign table ft_opts (a int) server fs options (filename 'x', format 'csv', header 'match', delimiter '|', quote '|');
alter server fs options (format 'csv');
import foreign schema public from server fs into public;
create role fdw_user;
grant usage on foreign server fs to fdw_user;
grant create on schema public to fdw_user;
set role fdw_user;
create foreign table ft_user (a int) server fs options (filename '/etc/passwd');
create foreign table ft_user (a int) server fs options (program 'true');
reset role;
drop extension file_fdw cascade;
