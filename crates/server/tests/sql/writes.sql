-- Writes (P1-24): CREATE/DROP TABLE, INSERT/UPDATE/DELETE with RETURNING,
-- assignment coercion, NOT NULL, transactions, defaults (P1-15). Must match
-- stock in simple and extended protocol. Left out (not supported yet,
-- errors instead): aggregates, indexes/constraints, rolling back to a
-- savepoint after writing in it, defaults we can't evaluate (now()).
create table w (a int4 not null, b text, c float8, d int2, e varchar(5));
create table w (x int);
create table if not exists w (x int);
create table w2 (a int, a text);
create table w2 (a nosuchtype);
create table w2 (a int null not null);
create table w2 (a int default null, b bool default null::bool);
create table nosuchschema.w3 (a int);
drop table w2;
-- INSERT
insert into w values (1, 'one', 1.5, 1, 'abc');
insert into w values (2, 'two', null, null, null), (3, 'three', 3, 3, 'x');
insert into w (a, b) values (4, 'four') returning *;
insert into w (b, a) values ('five', 5) returning a, b, a * 2 as twice;
insert into w values (6) returning b, a;
insert into w values ('7', 7, '7.5', '7') returning *;
insert into w values (8, 8, 8, 8, 8) returning *;
insert into w values (default, 'd');
insert into w (a, e) values (9, default) returning e;
insert into w (a) select a + 100 from w where a < 3 returning a;
insert into w values (null, 'null a');
insert into w (b) values ('no a');
insert into w values ('x');
insert into w values (10, 'x', 'y');
insert into w (a, e) values (11, 'toolong');
insert into w (a, d) values (12, 100000);
insert into w (nosuch) values (1);
insert into w (a, a) values (1, 2);
insert into w values (1, 'a', 1, 1, 'a', 'extra');
insert into w (a, b) values (1);
insert into nosuch values (1);
insert into w values (13, 'r') returning nosuch;
insert into w values (14, 'r') returning ctid;
select * from w order by a;
-- UPDATE
update w set b = 'uno' where a = 1;
update w set b = b || '!' , c = a * 10 where a < 4 returning a, b, c;
update w set d = d + 1 where d is not null returning *;
update w set a = null where a = 2;
update w set a = 'x';
update w set e = 'toolong' where a = 1;
update w set nosuch = 1;
update w set w.b = 'q';
update w set a = 1, a = 2;
update w set xmin = 1;
update w set b = default where a = 4 returning a, b;
update w set c = 1 where false;
update nosuch set a = 1;
update w set b = 'x' where nosuch = 1;
update w set b = 'x' where a;
update w set b = 'x' returning nosuch;
select * from w order by a;
-- UPDATE ... FROM, DELETE ... USING
create table w2 (k int, v text);
insert into w2 values (1, 'from-w2'), (3, 'three-w2'), (3, 'dup');
update w set b = w2.v from w2 where w.a = w2.k and w2.v <> 'dup' returning w.a, w.b;
update w set b = 'self' from w2 where w.a = w2.k and w2.k = 3 returning a;
delete from w using w2 where w.a = w2.k and w2.v = 'from-w2' returning w.a;
select * from w order by a;
-- DELETE
delete from w where a > 100 returning a, b;
delete from w where a = 999;
delete from w where nosuch = 1;
delete from nosuch;
delete from w where a = 5 returning *, a + 1 as next;
select * from w order by a;
-- transactions
begin;
insert into w values (20, 'in xact');
select a, b from w where a = 20;
update w set b = 'changed in xact' where a = 20 returning b;
rollback;
select a from w where a = 20;
begin;
insert into w values (21, 'committed');
delete from w where a = 3;
commit;
select a, b from w order by a;
begin;
insert into w values (22, 'before error');
insert into w values (null);
select 1;
commit;
select a from w where a = 22;
begin;
create table w3 (x int);
insert into w3 values (1), (2);
select * from w3 order by x;
rollback;
select * from w3;
begin;
create table w3 (x int);
insert into w3 values (1);
drop table w3;
commit;
select * from w3;
begin;
drop table w2;
select * from w2;
rollback;
select k from w2 order by k;
begin;
savepoint s;
select a from w where a = 1;
rollback to s;
release s;
insert into w values (23);
commit;
select a from w where a = 23;
-- multi-statement implicit transactions
insert into w values (24); insert into w values (25); select a from w where a > 23 order by a;
insert into w values (26); insert into w values (null);
select a from w where a >= 26;
-- read-only transactions
begin read only;
insert into w values (30);
rollback;
begin read only;
create table w4 (a int);
rollback;
begin isolation level repeatable read;
select a from w where a = 1;
set transaction isolation level read committed;
rollback;
-- DROP TABLE
drop table nosuch;
drop table if exists nosuch;
drop table if exists nosuch, w2;
drop table nosuchschema.w;
drop table if exists nosuchschema.w;
drop table pg_class;
drop table pg_class_oid_index;
drop table w;
select * from w;
-- defaults
create table wd (a int default 1+2, b text default 'x', c int8 default 7,
  d varchar(5) default 'ab', e int2 default -3, f bool default true, h int);
insert into wd default values;
insert into wd (h) values (1) returning *;
insert into wd values (default, default, 1, default, 2, false, 3) returning *;
insert into wd (a, h) values (10, 4), (default, 5) returning *;
insert into wd (h) select 6 returning a, b, h;
update wd set a = default, b = 'changed' where h = 4 returning *;
update wd set h = default where h = 6 returning *;
select * from wd order by h;
create table wd2 (a int default x);
create table wd2 (a int default 'abc'::text);
create table wd2 (a int default nosuchfunc());
create table wd2 (a int default 1, a2 int default 2 default 3);
create table wd2 (c timestamptz default now(), d text default current_user, e date default current_date);
drop table wd2;
drop table wd;
