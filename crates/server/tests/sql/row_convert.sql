-- ConvertRowtypeExpr: a child table's row cast to an ancestor's row type
create table rp (a int, b text);
create table rc (c int) inherits (rp);
select ('(1,x,5)'::rc)::rp;
select row_to_json(('(1,x,5)'::rc)::rp);
select (('(1,x,5)'::rc)::rp).b;
insert into rc values (2, 'y', 6), (3, null, 7);
select r::rp from rc r order by a;
select (r::rp).* from rc r order by a;
create table holder (v rp);
insert into holder select r from rc r;
insert into holder values ('(4,z,8)'::rc);
select v, v is null from holder order by (v).a;
select v::text from holder order by 1;
-- reordered columns: an extra parent and a second-level child
create table rq (b text, d int);
create table rc2 (e int) inherits (rc, rq);
insert into rc2 values (10, 'w', 11, 12, 13);
select r::rp, r::rq, r::rc from rc2 r;
select row_to_json(r::rq) from rc2 r;
select ((r::rc)::rp) from rc2 r;
-- dropped columns in parent and child
create table dp (x int, gone int, y text);
create table dc (z int) inherits (dp);
alter table dp drop column gone;
alter table dc add column w int;
insert into dc values (1, 'one', 2, 3);
select d::dp, d from dc d;
select row_to_json(d::dp) from dc d;
create table dc2 (q int, y text, x int);
alter table dc2 inherit dp;
insert into dc2 values (9, 'nine', 8);
select d::dp from dc2 d;
-- deparse and EXPLAIN
create view rv as select r::rp as p, (r::rp).a from rc r;
select pg_get_viewdef('rv');
select * from rv order by a;
explain (verbose, costs off) select ((r::rc)::rp) from rc2 r;
explain (verbose, costs off) select ('(1,x,5)'::rc)::rp;
-- a function taking the parent row type
create function pa(rp) returns int language sql as 'select $1.a * 100';
select pa(r) from rc r order by 1;
select pa(r::rp) from rc r order by 1;
-- typed table
create type tt as (f1 int, f2 text);
create table ttab of tt;
insert into ttab values (1, 'a');
select t::tt from ttab t;
-- not a child: still refused
select ('(1,x)'::rp)::rc;
-- RECORD → named composite, composite[] → record[]
select * from rc r where r in (row(2,'y',6)::rc, '(3,,7)');
explain (costs off) select * from rc r where r in (row(2,'y',6)::rc, '(3,,7)');
drop view rv;
drop function pa(rp);
drop table holder, rc2, rq, rc, rp, dc2, dc, dp, ttab;
drop type tt;
