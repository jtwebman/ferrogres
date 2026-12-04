-- P1-210: a hash or merge clause needs one side reading only outer
-- relations and the other only inner ones, both non-empty
-- (restrictinfo.c can_join, joinpath.c clause_sides_match_join). An ON
-- clause of an outer join reading one side only is a join filter; rows
-- of the preserved side failing it are still null-extended.
create table jcs1 (a int, b int);
create table jcs2 (a int, b int);
insert into jcs1 values (1, 1), (2, 2), (3, null);
insert into jcs2 values (1, 10), (2, 20);
analyze jcs1;
analyze jcs2;
-- ON clause reading only the outer side
explain (costs off) select * from jcs1 t1 left join jcs2 t2 on t1.a = 1;
select * from jcs1 t1 left join jcs2 t2 on t1.a = 1 order by 1, 3;
explain (costs off) select * from jcs2 t2 right join jcs1 t1 on t1.a = 1;
select * from jcs2 t2 right join jcs1 t1 on t1.a = 1 order by 3, 1;
-- ... next to a real join clause
explain (costs off) select * from jcs1 t1 left join jcs2 t2
  on t1.a = t2.a and t1.b = 2;
select * from jcs1 t1 left join jcs2 t2 on t1.a = t2.a and t1.b = 2
  order by 1, 3;
-- ON clause reading only the nullable side
explain (costs off) select * from jcs1 t1 left join jcs2 t2 on t2.a = 1;
select * from jcs1 t1 left join jcs2 t2 on t2.a = 1 order by 1, 3;
-- no hash or merge join without clauses reading both sides
set enable_nestloop = off;
explain (costs off) select * from jcs1 t1 left join jcs2 t2 on t1.a = 1;
select * from jcs1 t1 left join jcs2 t2 on t1.a = 1 order by 1, 3;
set enable_hashjoin = off;
explain (costs off) select * from jcs1 t1 left join jcs2 t2 on t1.a = 1;
reset enable_hashjoin;
reset enable_nestloop;
select * from jcs1 t1 full join jcs2 t2 on t1.a = 1;
-- nested: the predicate.sql shape
explain (costs off) select * from jcs1 t1
  left join jcs2 t2 on t1.a = 1
  left join jcs1 t3 on t2.a is null;
select * from jcs1 t1
  left join jcs2 t2 on t1.a = 1
  left join jcs1 t3 on t2.a is null
  order by 1, 3, 5;
drop table jcs1, jcs2;
