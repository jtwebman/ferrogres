-- P1-142: subfield assignment, record expansion, composite FROM functions
-- with dropped columns.
create type cpx as (r float8, i float8);
create type quad as (c1 cpx, c2 cpx);
create table qt (f1 int, q quad);
insert into qt values (1, ((3.3,4.4),(5.5,6.6)));
insert into qt (f1, q.c1.r, q.c2.i) values (44, 55, 66);
update qt set q.c1.r = 12 where f1 = 1;
update qt set q.c1 = 12;
update qt set q.c2.i = q.c2.i;
select * from qt order by f1;
update qt set q.c1.r = 1, q.c1.i = 2, q.c2 = row(7, 8) where f1 = 44;
select * from qt order by f1;
update qt set q.c1.nope = 1;
update qt set f1.x = 1;
update qt set q.c1 = 'x';
update qt set q.c1.r = default;
update qt set q = row(1,1), q.c1.r = 2;
-- arrays of composites, composites holding arrays
create type ifa as (if1 int, if2 text[]);
create table it (f3 ifa, f4 ifa[]);
insert into it (f3.if1, f3.if2) values (1, '{foo}'), (2, '{bar}');
insert into it (f3.if2[1], f3.if2[2]) values ('foo', 'bar');
insert into it (f4[1].if2[1], f4[1].if2[2]) values ('foo', 'bar'), ('baz', 'quux');
insert into it (f4[1].if2[1], f4[1].if2[2]) select 'bear', 'beer';
select * from it;
update it set f4[1].if1 = 5 where f4 is not null;
update it set f3.if2[3] = 'z' where f3 is not null;
select * from it;
-- domains over composites check the merged value
create domain dcpx as cpx check ((value).r <= (value).i);
create table dt (d1 dcpx, d2 dcpx[]);
insert into dt (d1.r, d1.i) values (1, 2);
insert into dt (d1.r, d1.i) values (3, 2);
insert into dt (d2[1].r, d2[1].i) values (1, 5);
update dt set d1.r = (d1).r + 10 where d1 is not null;
update dt set d1.r = (d1).r - 10, d1.i = (d1).i + 1 where d1 is not null;
update dt set d2[1].i = d2[1].i + 1 where d2 is not null;
select * from dt;
explain (verbose, costs off)
  update dt set d1.r = (d1).r - 1, d1.i = (d1).i + 1 where (d1).i > 0;
explain (verbose, costs off)
  update dt set d2[1].r = d2[1].r - 1, d2[1].i = d2[1].i + 1 where d2[1].i > 0;
-- rules keep the assignments as written
create table src (a text, b text);
create rule r1 as on insert to src do instead
  insert into it (f3.if2[1], f3.if2[2]) values (new.a, new.b);
create rule r2 as on update to src do instead
  update qt set q.c1.r = 0, q.c2.i = 1 where f1 = 44;
select pg_get_ruledef(oid, true) from pg_rewrite where rulename in ('r1', 'r2') order by rulename;
insert into src values ('x', 'y');
update src set a = 'q';
select * from it where (f3).if2[1] = 'x';
select * from qt order by f1;
-- record expansion
create function outs(a int, out x int, out y text) as $$ select a, a::text || '!' $$ language sql;
select (outs(3)).*;
select (outs(3)).y, (outs(4)).x;
select (r).* from (select row(1, 2.0) as r) ss;
select (r).f2 from (select row(1, 2.0) as r) ss;
select (s.o).* from (select outs(5) as o) s;
create function tab(n int) returns table (p int, q int) as $$ select n, n * 2 $$ language sql;
select (tab(7)).*;
select (pg_identify_object('pg_class'::regclass, 'pg_class'::regclass, 0)).*;
-- FROM functions over row types with dropped columns
create table users (userid text, seq int, email text, todrop bool, moredrop int, enabled bool);
insert into users values ('id', 1, 'email', true, 11, true);
insert into users values ('id2', 2, 'email2', true, 12, true);
alter table users drop column todrop;
create function first_user() returns users as
  $$ select * from users order by userid limit 1 $$ language sql stable;
create function all_users() returns setof users as
  $$ select * from users order by userid $$ language sql stable;
select first_user();
select * from first_user();
select all_users();
select * from all_users();
select * from all_users() with ordinality;
select * from rows from (generate_series(10, 11), all_users()) with ordinality;
select * from rows from (all_users(), generate_series(10, 11)) with ordinality;
select * from all_users() u(a, b, c, d, e);
select * from all_users() u(a, b, c, d, e, f);
create view usersview as
  select * from rows from (all_users(), generate_series(10, 11)) with ordinality;
select * from usersview;
alter table users add column junk text;
select * from usersview;
alter table users drop column moredrop;
drop view usersview;
alter table users drop column moredrop;
select * from all_users();
