-- P1-349: join leftovers.
create table j9_tk (thousand int, twothousand int, tenthous int);
insert into j9_tk select g % 1000, g % 2000, g from generate_series(0, 9999) g;
create index j9_tk_th on j9_tk (thousand, tenthous);
analyze j9_tk;

-- a merge key's useful direction is the ORDER BY's for its class
-- (pathkeys.c right_merge_direction): a backward index scan feeds the
-- eager Partial GroupAggregate
set enable_hashjoin = 0;
set enable_nestloop = 0;
set enable_hashagg = 0;
explain (costs off)
select x.thousand, x.twothousand, count(*)
from j9_tk x inner join j9_tk y on x.thousand = y.thousand
group by x.thousand, x.twothousand
order by x.thousand desc, x.twothousand;
select x.thousand, x.twothousand, count(*)
from j9_tk x inner join j9_tk y on x.thousand = y.thousand
group by x.thousand, x.twothousand
order by x.thousand desc, x.twothousand limit 3;
reset enable_hashagg;
reset enable_nestloop;
reset enable_hashjoin;

-- a LEFT join's nullable side emptied by a constant FALSE ON clause has 0
-- rows for later estimates (joinrels.c mark_dummy_rel): one distinct
-- Memoize key
create table j9_i4 (f1 int);
insert into j9_i4 values (0), (123456), (-123456), (2147483647), (-2147483647);
analyze j9_i4;
explain (costs off)
select * from j9_i4 i42 left join j9_i4 i41 on false,
     lateral (select i41.f1 + 1 as c2 from j9_i4 i43 join j9_i4 i44 on true
              offset 0) ss2;
select count(*) from j9_i4 i42 left join j9_i4 i41 on false,
     lateral (select i41.f1 + 1 as c2 from j9_i4 i43 join j9_i4 i44 on true
              offset 0) ss2;

-- a VALUES list's columns are unique, its size known (selfuncs.c
-- get_variable_numdistinct): a Memoize keyed by one
create table j9_tk2 (unique1 int, unique2 int);
insert into j9_tk2 select g, (g * 7919) % 10000 from generate_series(0, 9999) g;
create unique index j9_tk2_u1 on j9_tk2 (unique1);
create unique index j9_tk2_u2 on j9_tk2 (unique2);
vacuum analyze j9_tk2;
set enable_hashjoin = off;
set enable_mergejoin = off;
explain (costs off)
select count(*) from j9_tk2 a,
  j9_tk2 b join lateral (values(a.unique1),(-1)) ss(x) on b.unique2 = ss.x;
select count(*) from j9_tk2 a,
  j9_tk2 b join lateral (values(a.unique1),(-1)) ss(x) on b.unique2 = ss.x;
reset enable_hashjoin;
reset enable_mergejoin;

-- PlaceHolderVars read inside a sublink are preprocessed first
-- (planner.c preprocess_subquery_phvs): their SubPlans number first
create table j9_a (id int primary key);
explain (verbose, costs off)
select (select ss1.c1 from j9_i4 i43 offset 0) as c2
from (select case when false then remov.id else (select i41.f1) end as c1
      from j9_i4 i41 left join j9_a remov on i41.f1 = remov.id) ss1
     right join j9_i4 i42 on true;
explain (verbose, costs off)
select (select j.c1 from j9_i4 i43 offset 0) as c2
from ((select (select i41.f1) as c1 from j9_i4 i41) ss1
      full join j9_i4 i42(c1) using (c1)) j;
select (select j.c1 from j9_i4 i43 offset 0) as c2
from ((select (select i41.f1) as c1 from j9_i4 i41) ss1
      full join j9_i4 i42(c1) using (c1)) j;

-- a LATERAL UNION ALL appendrel's movable join clauses go to each member,
-- translated (set_append_rel_size; a subquery member's scan filter)
create table j9_i8 (q1 int8, q2 int8);
insert into j9_i8 values (123, 456), (123, 4567890123456789), (4567890123456789, 123),
  (4567890123456789, 4567890123456789), (4567890123456789, -4567890123456789);
analyze j9_i8;
-- ponytail: a Memoize over it doesn't key on the moved clauses yet
set enable_memoize = off;
explain (costs off)
select * from
  j9_i8 x, lateral (select y.q1 as v from j9_i8 y where y.q2 > x.q1
                    union all select z.q2 from j9_i8 z) ss
where x.q2 = ss.v;
select * from
  j9_i8 x, lateral (select y.q1 as v from j9_i8 y where y.q2 > x.q1
                    union all select z.q2 from j9_i8 z) ss
where x.q2 = ss.v;
reset enable_memoize;

-- UNION ALL leaves with LATERAL references pull up (RESULT and table
-- members), their quals per member
explain (costs off)
select * from
  j9_i8 x left join j9_i8 y on x.q2 = y.q1,
  lateral (select x.q1 as v union all select x.q1 + y.q2) ss
where x.q2 = ss.v;
select * from
  j9_i8 x left join j9_i8 y on x.q2 = y.q1,
  lateral (select x.q1 as v union all select x.q1 + y.q2) ss
where x.q2 = ss.v;
explain (costs off)
select * from
  j9_i8 x, lateral (select x.q1 as v from j9_i8 y union all select x.q1 + 1 from j9_i8 z) ss
where x.q2 = ss.v;
select count(*) from
  j9_i8 x, lateral (select x.q1 as v from j9_i8 y union all select x.q1 + 1 from j9_i8 z) ss
where x.q2 = ss.v;

-- a FROM-less UNION ALL leaf with a sublink pulls up too: the sublink is
-- this level's SubPlan, reading the lateral PlaceHolderVar
explain (verbose, costs off)
select ss2.c2
from (select case when false then remov.id end as c1
      from j9_i4 i41 left join j9_a remov on i41.f1 = remov.id) ss1
     right join j9_i4 i42 on true,
     lateral ((select (select ss1.c1) as c2) union all (select (select ss1.c1))) ss2;
select ss2.c2
from (select case when false then remov.id end as c1
      from j9_i4 i41 left join j9_a remov on i41.f1 = remov.id) ss1
     right join j9_i4 i42 on true,
     lateral ((select (select ss1.c1) as c2) union all (select (select ss1.c1))) ss2;
select x.q1, ss.v from j9_i8 x,
  lateral (select (select x.q2 + 1) as v union all select (select max(q1) from j9_i8 where q1 < x.q1)) ss
order by 1, 2;
-- a joined grouped or DISTINCT subquery's sorted path feeds a merge join;
-- several empty grouping sets: an Append of Results
CREATE TEMP TABLE j9_b (id int PRIMARY KEY, c_id int);
CREATE TEMP TABLE j9_d (a int, b int);
INSERT INTO j9_b VALUES (0, 0), (1, NULL);
INSERT INTO j9_d VALUES (1,3), (2,2), (3,1);
explain (costs off)
select j9_d.* from j9_d left join (select * from j9_b group by j9_b.id, j9_b.c_id) s
  on j9_d.a = s.id;
explain (costs off)
select j9_d.* from j9_d left join (select distinct * from j9_b) s
  on j9_d.a = s.id;
select j9_d.* from j9_d left join (select distinct * from j9_b) s
  on j9_d.a = s.id order by 1;
explain (costs off)
select j9_d.* from j9_d left join (select 1 as x from j9_b group by grouping sets((), ())) s
  on j9_d.a = s.x;
select 1 as x from j9_b group by grouping sets((), ());
explain (costs off) select 1 as x from j9_b group by grouping sets((), ()) order by 1;
select count(*) from (select 1 as x from j9_b group by grouping sets((), (), ())) s;
