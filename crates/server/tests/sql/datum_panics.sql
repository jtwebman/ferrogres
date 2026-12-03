-- P1-165: type changes under views, functions and extended statistics
create table tt14t (f1 text, f2 text, f3 text, f4 text);
insert into tt14t values('foo','bar','baz','42');
create function tt14f() returns setof tt14t as
$$
declare
    rec1 record;
begin
    for rec1 in select * from tt14t
    loop
        return next rec1;
    end loop;
end;
$$
language plpgsql;
create view tt14v as select t.* from tt14f() t;
begin;
delete from pg_depend where
  objid = (select oid from pg_rewrite
           where ev_class = 'tt14v'::regclass and rulename = '_RETURN')
  and refobjsubid = 4;
alter table tt14t alter column f4 type integer using f4::integer;
select * from tt14v;
select f1, f3 from tt14v;
rollback;
begin;
delete from pg_depend where
  objid = (select oid from pg_rewrite
           where ev_class = 'tt14v'::regclass and rulename = '_RETURN')
  and refobjsubid = 3;
alter table tt14t drop column f3;
select * from tt14v;
rollback;

create table users (userid text, seq int, email text, todrop bool, moredrop int, enabled bool);
insert into users values ('id',1,'email',true,11,true);
insert into users values ('id2',2,'email2',true,12,true);
alter table users drop column todrop;
create function get_users() returns setof users as
$$ SELECT * FROM users ORDER BY userid; $$
language sql stable;
create view usersview as
SELECT * FROM ROWS FROM(get_users(), generate_series(10,11)) WITH ORDINALITY;
begin;
delete from pg_depend where
  objid = (select oid from pg_rewrite
           where ev_class = 'usersview'::regclass and rulename = '_RETURN')
  and refobjsubid = 2;
alter table users alter column seq type numeric;
select * from usersview;
rollback;
begin;
delete from pg_depend where
  objid = (select oid from pg_rewrite
           where ev_class = 'usersview'::regclass and rulename = '_RETURN')
  and refobjsubid = 5;
alter table users drop column moredrop;
select * from usersview;
rollback;
select * from usersview;

create table fd (filler1 int, filler2 int, a int, b text, filler3 int, c int, d int) with (autovacuum_enabled = off);
insert into fd select i/100, i/100, i/100, (i/100)::text, i/100, i/100, i/100 from generate_series(1,1000) s(i);
create statistics fds (dependencies) on a, b, c from fd;
analyze fd;
alter table fd alter column c type numeric;
explain (costs off) select * from fd where a = 1 and b = '1' and c = 1;
