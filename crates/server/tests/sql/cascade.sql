create schema c1;
create table c1.t (a int, b int);
create view c1.v as select a, b from c1.t;
create function c1.f() returns setof c1.v language sql as 'select * from c1.v';
drop schema c1 cascade;
