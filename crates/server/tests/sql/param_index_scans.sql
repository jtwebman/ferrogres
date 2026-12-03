-- P1-123: parameterized inner index scans on nested loops (indxpath.c
-- join clauses and equivalence-class clauses as index conditions,
-- relnode.c get_baserel_parampathinfo, costsize.c loop_count costs,
-- NestLoop params), plain and LEFT joins, semi joins made unique.
create table pk (id int primary key, grp int, val text);
create table pk2 (a int, b int, note text);
create index pk2_ab on pk2 (a, b);
create index pk2_b on pk2 (b);
create table small (x int, y int);
create table tiny (z int);
insert into pk select g, g % 50, 'v' || g from generate_series(1, 5000) g;
insert into pk2 select g % 1000, g % 37, 'n' || g from generate_series(1, 4000) g;
insert into small select g * 7, g % 5 from generate_series(1, 40) g;
insert into small values (null, 1), (99999, 2);
insert into tiny values (3), (14), (null), (700);
analyze pk;
analyze pk2;
analyze small;
analyze tiny;
-- ponytail: no Memoize nodes yet, and merge joins need mergejoinscansel
-- (P2-9b) to cost like stock
set enable_memoize = off;
set enable_mergejoin = off;

-- a small outer side probes the index of the inner one
explain (costs off) select * from small s, pk where pk.id = s.x;
select * from small s, pk where pk.id = s.x order by s.x;
explain (costs off) select * from tiny t join pk on pk.id = t.z;
select * from tiny t join pk on pk.id = t.z order by t.z;
explain (costs off) select pk.val from tiny t, pk where t.z = pk.id and pk.grp < 20;
select pk.val from tiny t, pk where t.z = pk.id and pk.grp < 20 order by 1;
-- expressions of the outer side
explain (costs off) select * from tiny t, pk where pk.id = t.z + 1;
select * from tiny t, pk where pk.id = t.z + 1 order by t.z;
-- LEFT JOIN: the ON clause goes into the nullable side's scan
explain (costs off) select * from tiny t left join pk on pk.id = t.z;
select * from tiny t left join pk on pk.id = t.z order by t.z;
explain (costs off) select * from tiny t left join pk on pk.id = t.z and pk.grp > 10;
select * from tiny t left join pk on pk.id = t.z and pk.grp > 10 order by t.z;
explain (costs off) select * from tiny t left join pk on pk.id = t.z where pk.val is null;
select * from tiny t left join pk on pk.id = t.z where pk.val is null order by t.z;
-- equivalence classes: one class feeds two index columns
explain (costs off) select * from tiny t, pk2 where pk2.a = t.z and pk2.b = t.z;
select * from tiny t, pk2 where pk2.a = t.z and pk2.b = t.z order by 1, 2, 3;
explain (costs off) select * from small s, pk2 where pk2.a = s.x and pk2.b = s.y;
select count(*) from small s, pk2 where pk2.a = s.x and pk2.b = s.y;
explain (costs off) select * from tiny t, pk2 where pk2.a = t.z and pk2.b > 30;
select * from tiny t, pk2 where pk2.a = t.z and pk2.b > 30 order by 1, 2, 3;
-- three tables
explain (costs off) select * from tiny t, small s, pk where pk.id = t.z and s.x = pk.grp;
select * from tiny t, small s, pk where pk.id = t.z and s.x = pk.grp order by 1, 2;
explain (costs off) select count(*) from tiny t, pk p1, pk p2 where p1.id = t.z and p2.id = p1.grp;
select count(*) from tiny t, pk p1, pk p2 where p1.id = t.z and p2.id = p1.grp;
-- nested loops forced: every join probes an index
set enable_hashjoin = off;
explain (costs off) select count(*) from pk p1 join pk p2 on p1.id = p2.grp where p2.id < 1000;
select count(*) from pk p1 join pk p2 on p1.id = p2.grp where p2.id < 1000;
explain (costs off) select count(*) from pk2 join pk on pk.id = pk2.a where pk2.b = 3;
select count(*) from pk2 join pk on pk.id = pk2.a where pk2.b = 3;
explain (costs off) select count(*) from pk where id in (select a from pk2 where b = 5);
select count(*) from pk where id in (select a from pk2 where b = 5);
explain (costs off) select count(*) from small s left join pk2 on pk2.a = s.x where s.y < 3;
select count(*) from small s left join pk2 on pk2.a = s.x where s.y < 3;
reset enable_hashjoin;
-- no usable index: no parameterized scan
explain (costs off) select * from tiny t, pk where pk.grp = t.z;
-- upstream join.sql shapes over a tenk1-like table
create table tk (unique1 int, unique2 int, thousand int, tenthous int);
insert into tk select g, (g * 7919) % 10000, g % 1000, g from generate_series(0, 9999) g;
create unique index tk_u1 on tk (unique1);
create unique index tk_u2 on tk (unique2);
create index tk_th on tk (thousand, tenthous);
create table i4 (f1 int);
insert into i4 values (0), (123456), (-123456), (2147483647), (-2147483647);
analyze tk;
analyze i4;
explain (costs off) select * from i4 a, tk b where b.unique1 = a.f1;
select * from i4 a, tk b where b.unique1 = a.f1;
explain (costs off) select a.f1, b.unique1 from i4 a left join tk b on b.unique2 = a.f1;
select a.f1, b.unique1 from i4 a left join tk b on b.unique2 = a.f1 order by 1;
explain (costs off) select * from i4 a, tk b where b.thousand = a.f1 and b.tenthous = a.f1;
select * from i4 a, tk b where b.thousand = a.f1 and b.tenthous = a.f1;
explain (costs off) select 1 from tk where thousand in (select f1 from i4);
