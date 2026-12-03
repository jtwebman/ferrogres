-- row types stored elsewhere block layout-changing ALTERs
create table rt (a int, b text);
create table holder (id int, r rt);
alter table rt alter column a type bigint;
alter table rt add column c int default 1;
alter table rt add column d int;
alter table rt drop column d;
alter table rt add column e int generated always as (a + 1) stored;
alter table rt alter column b type varchar;
alter table rt alter column b type text;
alter table rt rename column a to a2;
alter table rt rename column a2 to a;
alter table rt alter column a set not null;
drop table holder;
alter table rt alter column a type bigint;
alter table rt add column c int default 1;
alter table rt drop column c;
-- array of the row type
create table holder2 (xs rt[]);
alter table rt alter column a type int;
alter table rt add column f int default 2;
drop table holder2;
-- domain over the row type
create domain rtd as rt;
create table holder3 (v rtd);
alter table rt alter column a type bigint;
drop table holder3;
alter table rt alter column a type int;
drop domain rtd;
-- index expression and view
create table holder4 (id int);
create index holder4_idx on holder4 (id) where (row(id, 'x')::rt) is not null;
alter table rt alter column a type bigint;
drop table holder4;
create view v1 as select row(1, 'x')::rt as r;
alter table rt alter column a type bigint;
drop view v1;
-- check constraint
create table holder5 (x int check (row(x, 'y')::rt is not null));
alter table rt alter column a type bigint;
drop table holder5;
alter table rt alter column a type bigint;
-- composite types
create type ct as (a int, b text);
create table h6 (c ct);
alter type ct alter attribute a type bigint;
alter type ct add attribute z int;
alter type ct drop attribute b;
alter type ct rename attribute b to b2;
drop table h6;
create table h7 (cs ct[]);
alter type ct alter attribute a type bigint;
drop table h7;
create domain ctd as ct;
create table h8 (c ctd);
alter type ct alter attribute a type bigint;
drop table h8;
alter type ct alter attribute a type bigint;
-- typed tables and cascade
create type ct2 as (a int, b text);
create table tt (a int, b text);
alter table tt of ct2;
create table h9 (c tt);
alter type ct2 alter attribute a type bigint cascade;
alter type ct2 add attribute q int cascade;
alter type ct2 drop attribute b cascade;
drop table h9;
alter type ct2 add attribute q int cascade;
-- domains whose base table row type is stored
create table dt (a int);
create domain dd as int;
create table dh (x dd, y int);
create table dhh (r dh);
alter domain dd add constraint c1 check (value > 0);
drop table dhh;
alter domain dd add constraint c1 check (value > 0);
-- partitioned table, foreign-ish: partitioned parent
create table pt (a int, b int) partition by range (a);
create table ph (p pt);
alter table pt alter column b type bigint;
alter table pt add column c int default 3;
drop table ph;
alter table pt alter column b type bigint;
