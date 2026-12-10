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

-- P1-349b: a LEFT join's ON clause moves into the LATERAL-parameterized
-- inner join below it (restrictinfo.c join_clause_is_movable_into)
explain (costs off)
select count(*) from j9_i4 t1 left join
  (select b.q1 as bx, 1 as one from j9_i4 a left join j9_i8 b on a.f1 = b.q2) t2
    on true
  left join
    (lateral (select c.f1 as cnt from j9_i4 c where c.f1 = t2.one offset 0) t3
     join j9_i4 t4 on t3.cnt = t4.f1)
    on t2.bx = t3.cnt + t4.f1;
select count(*) from j9_i4 t1 left join
  (select b.q1 as bx, 1 as one from j9_i4 a left join j9_i8 b on a.f1 = b.q2) t2
    on true
  left join
    (lateral (select c.f1 as cnt from j9_i4 c where c.f1 = t2.one offset 0) t3
     join j9_i4 t4 on t3.cnt = t4.f1)
    on t2.bx = t3.cnt + t4.f1;
-- a PlaceHolderVar needed at a join only (joinrels.c
-- have_join_order_restriction: its computing join may join its references)
explain (costs off)
select * from
  j9_i4 as i41,
  lateral
    (select 1 as x from
      (select i41.f1 as lat,
              i42.f1 as loc from
         j9_i8 as i81, j9_i4 as i42) as ss1
      right join j9_i4 as i43 on (i43.f1 > 1)
      where ss1.loc = ss1.lat) as ss2
where i41.f1 > 0;
-- a hash clause over a join PlaceHolderVar is placed by its ph_eval_at
-- (restrictinfo.c clause_sides_match_join)
create table j9_txt (f1 text);
insert into j9_txt values ('doh!'), ('hi de ho neighbor');
analyze j9_txt;
explain (verbose, costs off)
select t1.* from
  j9_txt t1
  left join (select *, '***'::text as d1 from j9_i8 i8b1) b1
    left join j9_i8 i8
      left join (select *, null::int as d2 from j9_i8 i8b2, j9_i4 i4b2) b2
      on (i8.q1 = b2.q1)
    on (b2.d2 = b1.q2)
  on (t1.f1 = b1.d1)
  left join j9_i4 i4
  on (i8.q2 = i4.f1);
select t1.* from
  j9_txt t1
  left join (select *, '***'::text as d1 from j9_i8 i8b1) b1
    left join j9_i8 i8
      left join (select *, null::int as d2 from j9_i8 i8b2, j9_i4 i4b2) b2
      on (i8.q1 = b2.q1)
    on (b2.d2 = b1.q2)
  on (t1.f1 = b1.d1)
  left join j9_i4 i4
  on (i8.q2 = i4.f1) order by 1;
-- a semi join of a partial LHS: Parallel Hash Semi Join (joinpath.c
-- hash_inner_and_outer)
create table j9_tk5 (fivethous int, pad text);
insert into j9_tk5 select g % 5000, repeat('x', 200) from generate_series(0, 9999) g;
analyze j9_tk5;
begin;
set local parallel_setup_cost=0;
set local parallel_tuple_cost=0;
set local min_parallel_table_scan_size=0;
set local max_parallel_workers_per_gather=4;
explain (costs off)
select * from j9_tk5 t1
where exists (select 1 from j9_tk5 t2 where fivethous = t1.fivethous)
and t1.fivethous < 5;
select count(*) from j9_tk5 t1
where exists (select 1 from j9_tk5 t2 where fivethous = t1.fivethous)
and t1.fivethous < 5;
rollback;
-- a semi join's RHS joined at its own level, by the outer relations'
-- parameterized paths (joinrels.c join_search_one_level, joinpath.c
-- match_unsorted_outer)
create table j9_s1 (id serial, a int);
create table j9_s2 (id serial, a int);
create table j9_s3 (id serial, a int);
create table j9_s4 (id serial, a int);
create unique index on j9_s3 using btree (a, id);
create unique index on j9_s2 using btree (id);
begin;
set local enable_hashjoin to off;
set local enable_mergejoin to off;
explain (costs off)
select * from j9_s1
join (select j9_s2.id as id from j9_s2
      where exists (select true from j9_s3, j9_s4
                    where j9_s3.a = 1 and j9_s3.id = j9_s2.id)) a
on j9_s1.id = a.id
join (select j9_s2.id as id from j9_s2
      where exists (select true from j9_s3, j9_s4
                    where j9_s3.a = 1 and j9_s3.id = j9_s2.id)) b
on j9_s1.id = b.id;
rollback;
-- a pseudoconstant ON conjunct gates the join of its inner join's
-- relations, inside an outer join (initsplan.c qualscope,
-- createplan.c create_gating_plan)
create table j9_q (q1 int8, q2 int8);
insert into j9_q values (123, 456), (123, 4567890123456789),
  (4567890123456789, 123), (4567890123456789, 4567890123456789),
  (4567890123456789, -4567890123456789);
analyze j9_q;
create table j9_x (f1 int);
insert into j9_x values (0), (1), (-1);
analyze j9_x;
explain (costs off)
select exists(
  select * from j9_q t1 left join
    (j9_q t2 inner join j9_q t3 on x0.f1 = 1
     left join j9_q t4 on t2.q2 = t4.q2)
  on t1.q1 = t2.q1
) from j9_x x0;
select x0.f1, exists(
  select * from j9_q t1 left join
    (j9_q t2 inner join j9_q t3 on x0.f1 = 1
     left join j9_q t4 on t2.q2 = t4.q2)
  on t1.q1 = t2.q1 where t2.q1 is not null
) from j9_x x0 order by 1;
-- an empty join relation's Result computes its PlaceHolderVars
-- (setrefs.c fix_scan_expr)
explain (verbose, costs off)
select s.c, s.f1
from j9_x t1
  inner join (j9_q t2
              left join (select current_database() as c, a.f1 from j9_x a, j9_x b) s on null)
  on null;
-- (a parallel-restricted one: no partial paths of the relations it gates)
create table j9_big (a int, b int);
insert into j9_big select g, g % 100 from generate_series(1, 2000) g;
analyze j9_big;
begin;
set local parallel_setup_cost = 0;
set local parallel_tuple_cost = 0;
set local min_parallel_table_scan_size = 0;
set local max_parallel_workers_per_gather = 2;
explain (costs off)
select x0.f1, (select count(*) from j9_big t1 left join
    (j9_big t2 inner join j9_q t3 on x0.f1 = 1
     left join j9_q t4 on t2.a = t4.q2)
  on t1.a = t2.b) from j9_x x0;
select x0.f1, (select count(*) from j9_big t1 left join
    (j9_big t2 inner join j9_q t3 on x0.f1 = 1
     left join j9_q t4 on t2.a = t4.q2)
  on t1.a = t2.b) from j9_x x0 order by 1;
rollback;
-- P1-349d: a nestloop parameter PlaceHolderVar whose ph_eval_at mentions an
-- outer join computed in the rels supplying the parameters is computed in
-- the left path (paramassign.c identify_current_nestloop_params)
create table j9_one ();
insert into j9_one default values;
analyze j9_one;
explain (verbose, costs off)
select v.k from (select 1) d
  left join (select t1.f1, 1 from j9_i4 t1, j9_one t2
               left join j9_one t3 on true) s(x, y) on true
  left join lateral (select s.y from j9_one t4) v(k) on true
where v.k > s.x;
select v.k from (select 1) d
  left join (select t1.f1, 1 from j9_i4 t1, j9_one t2
               left join j9_one t3 on true) s(x, y) on true
  left join lateral (select s.y from j9_one t4) v(k) on true
where v.k > s.x;
explain (verbose, costs off)
select v.k, g from (select 1) d
  left join (select t1.f1, 1 from j9_i4 t1, j9_one t2
               left join j9_one t3 on true) s(x, y) on true
  left join lateral (select s.y from j9_one t4) v(k) on true,
  lateral generate_series(v.k, 1) g
where v.k > s.x;
select v.k, g from (select 1) d
  left join (select t1.f1, 1 from j9_i4 t1, j9_one t2
               left join j9_one t3 on true) s(x, y) on true
  left join lateral (select s.y from j9_one t4) v(k) on true,
  lateral generate_series(v.k, 1) g
where v.k > s.x order by 2;
-- PHVs containing SubLinks: each copy in a LATERAL subquery gets its own
-- (unused) InitPlan; the PHV is computed at the nestloop's left scan and
-- again where all of ph_eval_at is joined
explain (verbose, costs off)
select *
from j9_q i8
  inner join
    (select (select true) as x
       from j9_i4 i4, lateral (select i4.f1 as y limit 1) ss1
       where i4.f1 = 0) ss2 on true
  right join (select false as z) ss3 on true,
  lateral (select i8.q2 as q2l where x limit 1) ss4
where i8.q2 = 123;
select *
from j9_q i8
  inner join
    (select (select true) as x
       from j9_i4 i4, lateral (select i4.f1 as y limit 1) ss1
       where i4.f1 = 0) ss2 on true
  right join (select false as z) ss3 on true,
  lateral (select i8.q2 as q2l where x limit 1) ss4
where i8.q2 = 123;
explain (verbose, costs off)
select *
from j9_q i8
  inner join
    (select (select true) as x
       from j9_i4 i4, lateral (select 1 as y limit 1) ss1
       where i4.f1 = 0) ss2 on true
  right join (select false as z) ss3 on true,
  lateral (select i8.q2 as q2l where x limit 1) ss4
where i8.q2 = 123;
-- a lateral PlaceHolderVar evaluated at a function scan: the LATERAL
-- subquery is pulled up, the PHV follows the scan's columns
create table j9_emp (id int, code int);
insert into j9_emp values (1, 10), (2, 20), (3, null);
analyze j9_emp;
explain (verbose, costs off)
select * from j9_emp t2 left join
    lateral (select t2.id as t1id, * from generate_series(1,1) t3) s on true;
select * from j9_emp t2 left join
    lateral (select t2.id as t1id, * from generate_series(1,1) t3) s on true order by 1;
explain (verbose, costs off)
select * from j9_emp t2 left join
    lateral (select t2.id + t3 as x, * from generate_series(t2.id,3) t3) s on true;
select * from j9_emp t2 left join
    lateral (select t2.id + t3 as x, * from generate_series(t2.id,3) t3) s on true order by 1, 3;
select * from j9_emp t2 left join
    lateral (select t2.code as c, * from generate_series(1,2) with ordinality t3(a,b)) s on true
where s.c is null order by 1, 3;
-- grouping sets: a RESULT entry inside an inner join under an outer join's
-- nullable side goes (prepjointree.c remove_useless_result_rtes), its PHV
-- evaluated at the table's scan; the FROM-less LATERAL subquery reading
-- the nulled whole-row join reference goes too
explain (verbose, costs off)
select ss.x, count(*) from
  j9_i8 a left join (j9_i4 b cross join (select 1 as c) s) j
  on a.q1 = j.f1
  cross join lateral (select j as x) ss
where ss.x::text is not null
group by rollup (ss.x);
select ss.x, count(*) from
  j9_i8 a left join (j9_i4 b cross join (select 1 as c) s) j
  on a.q1 = j.f1
  cross join lateral (select j as x) ss
where ss.x::text is not null
group by rollup (ss.x) order by 1;
select x, count(*) from j9_i4 a left join ((select 1 as x) s cross join j9_i4 b)
  on a.f1 = b.f1 group by rollup(x) order by 1;
-- a parameterized Append over a UNION ALL with a FROM-less member: its
-- Result gated by the join clause (reparameterize_path's T_Result); the
-- LATERAL subquery's PHV computed in a Result over it, inside a
-- parameterized join (param_source_rels' lateral_relids)
create table j9_t (i int primary key);
explain (verbose, costs off)
select * from
     (select k from
         (select i, coalesce(i, j) as k from
             (select i from j9_t union all select 0)
             join (select 1 as j limit 1) on i = j)
         right join (select 2 as x) on true
         join (select 3 as y) on i is not null
     ),
     lateral (select k as kl limit 1);
insert into j9_t values (0), (1), (2);
select * from
     (select k from
         (select i, coalesce(i, j) as k from
             (select i from j9_t union all select 0)
             join (select 1 as j limit 1) on i = j)
         right join (select 2 as x) on true
         join (select 3 as y) on i is not null
     ),
     lateral (select k as kl limit 1);
select * from
     (select k from
         (select i, coalesce(i, j) as k from
             (select i from j9_t union all select 1)
             join (select 1 as j limit 1) on i = j)
         right join (select 2 as x) on true
         join (select 3 as y) on i is not null
     ),
     lateral (select k as kl limit 1);
-- a parameterized join's moved-down clauses are not its own join clauses
-- (get_joinrel_parampathinfo's joininfo): the parameterized join under the
-- relations of a LATERAL PHV is no costlier than stock's, which picks it
create table j9_tenk (unique1 int, unique2 int, two int, four int, ten int, twenty int,
  hundred int, thousand int, twothousand int, fivethous int, tenthous int, odd int,
  even int, stringu1 name, stringu2 name, string4 name);
insert into j9_tenk select u, (u * 7919) % 10000, u % 2, u % 4, u % 10, u % 20, u % 100,
  u % 1000, u % 2000, u % 5000, u, (u % 100) * 2 + 1, (u % 100) * 2, 'AAAA' || u, 'BBBB' || u, 'HHHH'
  from (select (g * 3037) % 10000 as u from generate_series(0, 9999) g) s;
create index j9_tenk_th on j9_tenk (thousand, tenthous);
create index j9_tenk_u1 on j9_tenk (unique1);
analyze j9_tenk;
explain (verbose, costs off)
select ss1.d1 from
  j9_tenk as t1
  inner join j9_tenk as t2
  on t1.tenthous = t2.ten
  inner join
    j9_i8 as i8
    left join j9_i4 as i4
      inner join (select 64::information_schema.cardinal_number as d1
                  from j9_tenk t3,
                       lateral (select abs(t3.unique1) + random()) ss0(x)
                  where t3.fivethous < 0) as ss1
      on i4.f1 = ss1.d1
    on i8.q1 = i4.f1
  on t1.tenthous = ss1.d1
where t1.unique1 < i4.f1;
