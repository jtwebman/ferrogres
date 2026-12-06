-- P1-296: UPDATE/DELETE junk column order (row marks, RETURNING columns of
-- other tables, parents' tableoids after the target's row identity) and
-- join output columns in the join relation's order.
create table p (a int, b text);
create table c () inherits (p);
create table o (x int, y text);
create table lone (k int, v text);
create table lone_kid () inherits (lone);
insert into p values (1, 'p1'), (2, 'p2');
insert into c values (1, 'c1'), (3, 'c3');
insert into o values (1, 'o1'), (2, 'o2'), (3, 'o3');
insert into lone values (1, 'l1'), (2, 'l2'), (3, 'l3');
analyze p, c, o, lone;
drop table lone_kid;  -- relhassubclass stays: a one-member parent
-- inherited target, inheritance parent in FROM, RETURNING reads both
explain (verbose, costs off)
update p set b = b || '+' from lone, o
  where p.a = lone.k and o.x = p.a
  returning p.*, lone.v, o.y;
update p set b = b || '+' from lone, o
  where p.a = lone.k and o.x = p.a
  returning p.*, lone.v, o.y;
-- plain target, inheritance parent in USING
explain (verbose, costs off)
delete from o using p where o.x = p.a and p.b like 'c%' returning o.*, p.b;
delete from o using p where o.x = p.a and p.b like 'c%' returning o.*, p.b;
-- one-member parent as target, joined to a one-member parent
explain (verbose, costs off)
update lone set v = lone.v || '!' from lone l2 where l2.k = lone.k + 1
  returning lone.*, l2.v;
update lone set v = lone.v || '!' from lone l2 where l2.k = lone.k + 1
  returning lone.*, l2.v;
-- join columns in the joinrel's order whichever side is outer
explain (verbose, costs off)
select o.y, lone.v, p.b from o join lone on o.x = lone.k join p on p.a = o.x;
select * from p order by a, b;
select * from lone order by k;
