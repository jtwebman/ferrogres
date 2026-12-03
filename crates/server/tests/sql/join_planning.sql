-- P1-123: equivalence classes (equivclass.c), outer-join reduction
-- (prepjointree.c reduce_outer_joins) and Material over uncorrelated
-- unhashed SubPlans (subselect.c build_subplan), in the style of
-- upstream join.sql. Tables are never analyzed (autovacuum off): both
-- servers estimate without statistics.

create table jp1 (a int4, b text) with (autovacuum_enabled = off);
create table jp2 (a int4, c int4) with (autovacuum_enabled = off);
create table jp3 (c int4, d text) with (autovacuum_enabled = off);
create table jp4 (a int8, e int4) with (autovacuum_enabled = off);
create table oj1 (a int4 not null, b int4) with (autovacuum_enabled = off);
create table oj2 (a int4 not null, c int4) with (autovacuum_enabled = off);
insert into jp1 select i, 'x' || i from generate_series(1, 1000) i;
insert into jp1 values (null, 'null a'), (5, 'dup 5');
insert into jp2 select i % 500, i from generate_series(1, 2000) i;
insert into jp2 values (null, -1), (1001, -2);
insert into jp3 select i, 'y' || i from generate_series(1, 300) i;
insert into jp4 select i, i % 7 from generate_series(1, 50) i;
insert into oj1 select i, i % 10 from generate_series(1, 100) i;
insert into oj2 select i * 2, case when i % 3 = 0 then null else i end from generate_series(1, 40) i;

-- equivalence classes: restrictions given back to one relation
explain (costs off) select * from jp2 where a = c and c = 5;
select * from jp2 where a = c and c = 5;
explain (costs off) select * from jp2 where c = a and a = c;
explain (costs off) select * from jp2 where a = 5 and a = 5;
explain (costs off) select * from jp2 where a = 5 and a = 6;
select * from jp2 where a = 5 and a = 6;
explain (costs off) select * from jp2 where a = a;
explain (costs off) select * from jp2 where 5 = c;
explain (costs off) select * from jp1 where a = 5 and b like 'x1%' and a < 7;
-- constants through joins
explain (costs off) select * from jp1, jp3 where jp1.a = jp3.c and jp3.c = 5;
select * from jp1, jp3 where jp1.a = jp3.c and jp3.c = 5 order by b;
explain (costs off) select * from jp1, jp3 where jp1.b like 'x1%' and jp1.a = jp3.c and jp3.c = 5;
explain (costs off) select * from jp1, jp3 where jp1.a = jp3.c and 5 = jp3.c;
explain (costs off) select * from jp1, jp2 where jp1.a = jp2.a and jp2.a = 5;
select count(*) from jp1, jp2 where jp1.a = jp2.a and jp2.a = 5;
explain (costs off) select * from jp1 where exists (select 1 from jp2 where jp2.a = jp1.a and jp2.a = 5);
-- derived join clauses: one per class, from any two relations
explain select * from jp1 join jp3 on jp1.a = jp3.c join jp2 on jp2.a = jp3.c;
explain (costs off) select * from jp1, jp2, jp3 where jp1.a = jp2.a and jp2.a = jp3.c;
select count(*) from jp1, jp2, jp3 where jp1.a = jp2.a and jp2.a = jp3.c;
explain (costs off) select * from jp1, jp2, jp3 where jp1.a = jp3.c and jp2.a = jp3.c;
explain (costs off) select * from jp1 join jp2 on jp1.a = jp2.a join jp3 on jp3.c = jp2.c where jp2.a = jp2.c;
select count(*) from jp1 join jp2 on jp1.a = jp2.a join jp3 on jp3.c = jp2.c where jp2.a = jp2.c;
explain (costs off) select * from jp1, jp2, jp4 where jp1.a = jp2.a and jp2.a = jp4.a;
select count(*) from jp1, jp2, jp4 where jp1.a = jp2.a and jp2.a = jp4.a;
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (costs off) select * from jp1, jp2, jp3 where jp1.a = jp2.a and jp2.a = jp3.c and jp3.d = 'y7';
select * from jp1, jp2, jp3 where jp1.a = jp2.a and jp2.a = jp3.c and jp3.d = 'y7' order by c;
reset enable_hashjoin;
reset enable_mergejoin;
-- correlated IN: the subquery's equality joins the class
explain select * from jp1 where a in (select c from jp2 where jp2.a = jp1.a);
select * from jp1 where a in (select c from jp2 where jp2.a = jp1.a) order by a;
explain select * from jp1 where a in (select a from jp2 where jp2.c = jp1.a);

-- outer joins reduced to inner joins
explain (costs off) select * from jp1 left join jp3 on jp1.a = jp3.c where jp3.d = 'y1';
select * from jp1 left join jp3 on jp1.a = jp3.c where jp3.d = 'y1';
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.c > 5;
select count(*) from oj1 left join oj2 on oj1.a = oj2.a where oj2.c > 5;
explain (costs off) select * from oj1 right join oj2 on oj1.a = oj2.a where oj1.b > 2;
select count(*) from oj1 right join oj2 on oj1.a = oj2.a where oj1.b > 2;
explain (costs off) select * from oj1 full join oj2 on oj1.a = oj2.a where oj1.b = 1;
select count(*) from oj1 full join oj2 on oj1.a = oj2.a where oj1.b = 1;
explain (costs off) select * from oj1 full join oj2 on oj1.a = oj2.a where oj2.c = 1;
select count(*) from oj1 full join oj2 on oj1.a = oj2.a where oj2.c = 1;
explain (costs off) select * from oj1 full join oj2 on oj1.a = oj2.a where oj2.c = oj1.b;
select count(*) from oj1 full join oj2 on oj1.a = oj2.a where oj2.c = oj1.b;
explain (costs off) select * from jp1 full join jp3 on jp1.a = jp3.c where jp3.d = 'y1' and jp1.b = 'x';
-- not strict: not reduced
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where coalesce(oj2.c, 0) = 0;
select count(*) from oj1 left join oj2 on oj1.a = oj2.a where coalesce(oj2.c, 0) = 0;
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.c > 5 or oj1.b = 2;
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.c > 5 or oj2.c < 2;
-- nested outer joins
explain (costs off) select * from oj1 left join (oj2 left join jp3 on oj2.c = jp3.c) on oj1.a = oj2.a where jp3.d = 'y1';
explain (costs off) select * from oj1 left join (oj2 left join jp3 on oj2.c = jp3.c) on oj1.a = oj2.a where jp3.c > 1;
explain (costs off) select * from oj1 left join (oj2 join jp3 on oj2.c = jp3.c) on oj1.a = oj2.a where oj2.c = 1;
explain (costs off) select * from oj1 join oj2 on oj1.a = oj2.a left join jp3 on jp3.c = oj2.c where jp3.c = oj1.b;
select count(*) from oj1 join oj2 on oj1.a = oj2.a left join jp3 on jp3.c = oj2.c where jp3.c = oj1.b;
-- outer joins reduced to anti joins
explain (costs off) select * from jp1 left join jp3 on jp1.a = jp3.c where jp3.c is null;
select count(*) from jp1 left join jp3 on jp1.a = jp3.c where jp3.c is null;
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.a is null;
select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.a is null and oj1.a < 10 order by oj1.a;
explain (costs off) select * from oj1 left join oj2 on oj1.b = oj2.c where oj2.a is null;
select count(*) from oj1 left join oj2 on oj1.b = oj2.c where oj2.a is null;
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a and oj2.c = 4 where oj2.a is null;
select count(*) from oj1 left join oj2 on oj1.a = oj2.a and oj2.c = 4 where oj2.a is null;
explain (costs off) select * from oj1 left join oj2 on true where oj2.a is null;
select count(*) from oj1 left join oj2 on true where oj2.a is null;
-- a nullable column IS NULL: still a left join
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.c is null;
select count(*) from oj1 left join oj2 on oj1.a = oj2.a where oj2.c is null;
explain (costs off) select * from oj1 left join oj2 on oj1.a = oj2.a where oj2.c is null and oj1.b = 3;

-- uncorrelated SubPlans that aren't hashed read a Material
explain select * from jp1 where a > all (select a from jp2 where a < 10);
select count(*) from jp1 where a > all (select a from jp2 where a < 10);
explain select * from jp1 where a < any (select c from jp3);
select count(*) from jp1 where a < any (select c from jp3);
explain (costs off) select * from jp1 where a = any (select c from jp3) or b = 'x1';
set enable_material = off;
explain (costs off) select * from jp1 where a > all (select a from jp2 where a < 10);
reset enable_material;
explain (costs off) select * from jp1 where a > all (select a from jp2 where jp2.c = jp1.a);
