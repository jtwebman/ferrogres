-- P1-219: per-member access paths of an Append (partitions and
-- inheritance children): parameterized Appends under nested loops,
-- run-time pruning with exec params (nested loop params, initplans),
-- ordered Appends of index-ordered members.
set enable_indexonlyscan = off;

-- partitions with their own column orders and dropped columns
create table ap (a int not null, b int not null, c text) partition by range (a);
create table ap1 (c text, b int not null, a int not null);
alter table ap attach partition ap1 for values from (0) to (1000);
create table ap2 (x int, a int not null, c text, b int not null);
alter table ap2 drop column x;
alter table ap attach partition ap2 for values from (1000) to (2000);
create table ap3 partition of ap for values from (2000) to (3000);
insert into ap select i, i % 10, 'v' || i from generate_series(0, 2999) i;
create index on ap1 (a);
create index on ap2 (a);
create index on ap3 (a);
create table apo (k int);
insert into apo values (5), (1500), (1501), (9999);
analyze ap;
analyze apo;
set enable_hashjoin = off;
set enable_mergejoin = off;
set enable_memoize = off;
explain (costs off) select * from apo join ap on ap.a = apo.k;
select * from apo join ap on ap.a = apo.k order by k;
explain (analyze, costs off, summary off, timing off, buffers off)
select * from apo join ap on ap.a = apo.k;
explain (costs off) select apo.k, ap.c from apo join ap on ap.a = apo.k + 1 where ap.b < 5;
select apo.k, ap.c from apo join ap on ap.a = apo.k + 1 where ap.b < 5 order by 1;
-- a non-equality join clause prunes too
explain (analyze, costs off, summary off, timing off, buffers off)
select count(*) from apo join ap on ap.a < apo.k where apo.k < 1000;
select count(*) from apo join ap on ap.a < apo.k where apo.k < 1000;
reset enable_hashjoin;
reset enable_mergejoin;
reset enable_memoize;

-- inheritance children, one without an index: its seq scan takes the
-- join clause as a filter
create table ip (id int, x int);
create table ip1 () inherits (ip);
create table ip2 () inherits (ip);
insert into ip select i, i from generate_series(0, 1000) i;
insert into ip1 select i, i from generate_series(0, 1000) i;
insert into ip2 select i, i from generate_series(0, 1000) i;
create index on ip (id);
create index on ip1 (id);
analyze ip;
analyze ip1;
analyze ip2;
explain (costs off)
select * from ip join (select k from apo order by k limit 1) ss on id = k;
select * from ip join (select k from apo order by k limit 1) ss on id = k;

-- exec-time pruning with initplans
explain (analyze, costs off, summary off, timing off, buffers off)
select * from ap where a = (select 1500);
select * from ap where a = (select 1500);
explain (analyze, costs off, summary off, timing off, buffers off)
select count(*) from ap where a > (select 2500) and b = (select 3);

-- a generic plan's external params in EXPLAIN ANALYZE EXECUTE
set plan_cache_mode = force_generic_plan;
prepare apq (int) as select * from ap where a = $1;
explain (analyze, costs off, summary off, timing off, buffers off) execute apq (42);
execute apq (42);
deallocate apq;
reset plan_cache_mode;

-- ordered Append: a member without a sorted path is sorted, on an
-- expression key too; a sub-partitioned partition scanning one leaf
create table mo (a int, b int, c int) partition by range (a, abs(b), c);
create table mo0 partition of mo for values from (minvalue, minvalue, minvalue) to (1, 1, 1);
create table mo1 partition of mo for values from (1, 1, 1) to (10, 5, 10);
create table mo2 partition of mo for values from (10, 5, 10) to (20, 20, 20);
create table mo3 partition of mo for values from (20, 20, 20) to (maxvalue, maxvalue, maxvalue) partition by list (a);
create table mo3a partition of mo3 for values in (20);
insert into mo select i % 20, (i % 9) - 4, i from generate_series(1, 400) i;
insert into mo values (20, 30, 1), (20, 25, 7);
create index on mo1 (a, abs(b), c);
create index on mo2 (a, abs(b), c);
create index on mo3a (a, abs(b), c);
analyze mo;
explain (costs off) select * from mo where a < 20 order by a, abs(b), c limit 3;
select * from mo where a < 20 order by a, abs(b), c limit 3;
explain (costs off) select a + 1, c from mo order by a desc, abs(b) desc, c desc limit 4;
select a + 1, c from mo order by a desc, abs(b) desc, c desc limit 4;
set enable_sort = off;
explain (costs off) select * from mo where a >= 10 order by a, abs(b), c;
select * from mo where a >= 10 order by a, abs(b), c limit 5;
reset enable_sort;

drop table ap, apo, ip, ip1, ip2, mo;
reset enable_indexonlyscan;
