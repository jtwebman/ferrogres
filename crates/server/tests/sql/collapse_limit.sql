-- P1-316: join_collapse_limit and from_collapse_limit. Past a limit the
-- planner keeps a sub-joinlist (deconstruct_recurse) and plans it as a
-- sub-problem of its own; join_collapse_limit = 1 keeps the written JOIN
-- order.
show join_collapse_limit;
show from_collapse_limit;
set join_collapse_limit = 3;
show join_collapse_limit;
reset join_collapse_limit;
show join_collapse_limit;
create table cl_big (id int primary key, k int, v int);
insert into cl_big select g, g % 100, g % 7 from generate_series(1, 5000) g;
create table cl_mid (id int primary key, k int);
insert into cl_mid select g, g % 10 from generate_series(1, 500) g;
create table cl_small (id int primary key, w int);
insert into cl_small select g, g from generate_series(1, 10) g;
create table cl_tiny (id int, w int);
insert into cl_tiny values (1, 1), (2, 2), (3, 3);
analyze cl_big;
analyze cl_mid;
analyze cl_small;
analyze cl_tiny;
-- reordered freely at the defaults
explain (costs off)
select count(*) from cl_big b join cl_mid m on b.k = m.id
  join cl_small s on m.k = s.id join cl_tiny t on s.w = t.w;
-- the written order with join_collapse_limit = 1
set join_collapse_limit = 1;
explain (costs off)
select count(*) from cl_big b join cl_mid m on b.k = m.id
  join cl_small s on m.k = s.id join cl_tiny t on s.w = t.w;
select count(*) from cl_big b join cl_mid m on b.k = m.id
  join cl_small s on m.k = s.id join cl_tiny t on s.w = t.w;
-- each parenthesized pair is a sub-problem
explain (costs off)
select count(*) from (cl_big b join cl_mid m on b.k = m.id)
  join (cl_small s join cl_tiny t on s.w = t.w) on m.k = s.id;
select count(*) from (cl_big b join cl_mid m on b.k = m.id)
  join (cl_small s join cl_tiny t on s.w = t.w) on m.k = s.id;
-- a FROM list still collapses
explain (costs off)
select count(*) from cl_big b, cl_mid m, cl_small s, cl_tiny t
  where b.k = m.id and m.k = s.id and s.w = t.w;
-- outer joins keep their order too
explain (costs off)
select count(*) from cl_tiny t left join cl_small s on s.w = t.w
  left join cl_mid m on m.k = s.id;
reset join_collapse_limit;
-- from_collapse_limit: a pulled-up subquery's FROM list stays a
-- sub-problem when merging it would pass the limit
set from_collapse_limit = 2;
explain (costs off)
select count(*) from cl_tiny t,
  (select m.k, s.id from cl_mid m, cl_small s where m.k = s.w) ss
  where ss.id = t.w;
select count(*) from cl_tiny t,
  (select m.k, s.id from cl_mid m, cl_small s where m.k = s.w) ss
  where ss.id = t.w;
set from_collapse_limit = 1;
explain (costs off)
select count(*) from cl_tiny t,
  (select b.v, m.id from cl_big b, cl_mid m where b.k = m.id) ss
  where ss.v = t.w;
-- one-item FROM lists always merge
explain (costs off)
select count(*) from cl_tiny t, (select * from cl_small s) ss
  where ss.w = t.w;
reset from_collapse_limit;
-- a LATERAL reference out of a sub-problem: it is parameterized
set join_collapse_limit = 1;
explain (costs off)
select * from cl_tiny t1 join
  (cl_small s cross join lateral
     (select id from cl_mid where k < t1.w
      union all
      select id from cl_mid where k < t1.w) u)
  on t1.w = u.id + t1.w;
reset join_collapse_limit;
set from_collapse_limit = 1;
explain (costs off)
select count(*) from cl_tiny t1,
  lateral (select * from cl_mid t2,
           lateral (select t2.k as x offset 0) s0
           join cl_big t3 on t3.v = t1.w
           where t3.id = t2.id + s0.x) ss1;
select count(*) from cl_tiny t1,
  lateral (select * from cl_mid t2,
           lateral (select t2.k as x offset 0) s0
           join cl_big t3 on t3.v = t1.w
           where t3.id = t2.id + s0.x) ss1;
reset from_collapse_limit;
