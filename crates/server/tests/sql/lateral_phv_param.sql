-- P1-315: a table computing lateral PlaceHolderVars has parameterized
-- paths (by its references, with the join clauses movable into it):
-- index scans under the nested loop, seq scans with the clauses as
-- filters, Memoize keys with the lateral references; also for
-- partitioned and sub-partitioned tables, partitionwise.
create table lpa (a int, b int, c text);
insert into lpa select g, g % 25, to_char(g, 'FM0000') from generate_series(0, 599, 2) g;
create index lpa_a on lpa (a);
create table lpb (a int, b int, c text);
insert into lpb select g % 25, g, to_char(g, 'FM0000') from generate_series(0, 599, 3) g;
create index lpb_b on lpb (b);
analyze lpa;
analyze lpb;
explain (costs off)
select count(*) from lpa t1 left join lateral
  (select t1.b as t1b, t2.* from lpb t2) s on t1.a = s.b where s.t1b = s.a;
select count(*) from lpa t1 left join lateral
  (select t1.b as t1b, t2.* from lpb t2) s on t1.a = s.b where s.t1b = s.a;
explain (costs off)
select count(*) from lpa t1 left join lateral
  (select t1.b as t1b, t2.* from lpb t2) s on t1.a = s.b where s.t1b = s.b;
select * from lpa t1 left join lateral
  (select t1.b as t1b, t2.* from lpb t2) s on t1.a = s.b
  where t1.a < 40 order by 1, 2, 3, 4, 5, 6;
-- (no index: a seq scan with the movable join clause as a filter, the
-- Memoize keyed by both)
explain (costs off)
select count(*), avg(t1.b) from lpa t1 left join lateral
  (select t1.a as c1, t2.b as c2, t2.a from lpb t2) s on t1.b = s.a
  where s.c1 = s.c2;
select count(*), avg(t1.b) from lpa t1 left join lateral
  (select t1.a as c1, t2.b as c2, t2.a from lpb t2) s on t1.b = s.a
  where s.c1 = s.c2;
-- partitioned
create table lpp1 (a int, b int, c text) partition by range (a);
create table lpp1_1 partition of lpp1 for values from (0) to (250);
create table lpp1_2 partition of lpp1 for values from (250) to (600);
insert into lpp1 select g, g % 25, to_char(g, 'FM0000') from generate_series(0, 599, 2) g;
create table lpp2 (a int, b int, c text) partition by range (b);
create table lpp2_1 partition of lpp2 for values from (0) to (250);
create table lpp2_2 partition of lpp2 for values from (250) to (600);
insert into lpp2 select g % 25, g, to_char(g, 'FM0000') from generate_series(0, 599, 3) g;
create index lpp2_b on lpp2 (b);
analyze lpp1;
analyze lpp2;
explain (costs off)
select count(*) from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b where s.t1b = s.a;
select count(*) from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b where s.t1b = s.a;
select * from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b
  where t1.a < 40 order by 1, 2, 3, 4, 5, 6;
set enable_partitionwise_join = on;
explain (costs off)
select count(*) from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b where s.t1b = s.a;
select count(*) from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b where s.t1b = s.a;
select count(*), sum(s.t1b) from lpp1 t1 left join lateral
  (select t1.b as t1b, t2.* from lpp2 t2) s on t1.a = s.b where s.t1b = s.b;
-- sub-partitioned, no index
create table lps1 (a int, b int, c text) partition by range (a);
create table lps1_1 partition of lps1 for values from (0) to (250);
create table lps1_2 partition of lps1 for values from (250) to (600) partition by list (c);
create table lps1_2a partition of lps1_2 for values in ('0250', '0300', '0350');
create table lps1_2b partition of lps1_2 default;
insert into lps1 select g, g % 25, to_char(g, 'FM0000') from generate_series(0, 599, 2) g;
create table lps2 (a int, b int, c text) partition by range (b);
create table lps2_1 partition of lps2 for values from (0) to (250);
create table lps2_2 partition of lps2 for values from (250) to (600) partition by list (c);
create table lps2_2a partition of lps2_2 for values in ('0250', '0300', '0350');
create table lps2_2b partition of lps2_2 default;
insert into lps2 select g % 25, g, to_char(g, 'FM0000') from generate_series(0, 599, 3) g;
analyze lps1;
analyze lps2;
explain (costs off)
select count(*) from lps1 t1 left join lateral
  (select t1.b as t1b, t2.* from lps2 t2) s
  on t1.a = s.b and t1.b = s.a and t1.c = s.c where s.t1b = s.a;
select count(*) from lps1 t1 left join lateral
  (select t1.b as t1b, t2.* from lps2 t2) s
  on t1.a = s.b and t1.b = s.a and t1.c = s.c where s.t1b = s.a;
select * from lps1 t1 left join lateral
  (select t1.b as t1b, t2.* from lps2 t2) s on t1.a = s.b and t1.c = s.c
  where t1.a % 50 = 0 order by 1, 2, 3, 4, 5, 6;
reset enable_partitionwise_join;
