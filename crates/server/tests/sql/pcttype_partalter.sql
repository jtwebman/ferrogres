-- P1-166: %TYPE in function types, functional notation, ALTER TABLE on partitioned tables
create table pt_a (name text, n int4);
create function pt_f(pt_a.n%TYPE) returns pt_a.name%TYPE language sql as 'select $1::text';
select pt_f(3);
\df pt_f
create function pt_g(public.pt_a.n%TYPE) returns int language sql as 'select $1';
create function pt_bad1(pt_a.zzz%TYPE) returns int language sql as 'select 1';
create function pt_bad2(pt_zzz.n%TYPE) returns int language sql as 'select 1';
create function pt_bad3(n%TYPE) returns int language sql as 'select 1';
create function pt_bad4(a.b.c.d.e%TYPE) returns int language sql as 'select 1';
create table pt_b (id int, a pt_a);
create function pt_b_name(pt_b) returns text language sql as 'select ''x''::text';
insert into pt_a values ('one', 1);
insert into pt_b values (1, row('one', 1));
select b.pt_b_name, name(b), (b.a).name, name(b.a), a.name from pt_b b, pt_a a;
select b.nosuch from pt_b b;
-- partitioned tables
create table pp (a int4range, b int4range, c int4range) partition by range (a, b);
alter table pp add exclude using gist (a with =);
alter table pp add exclude using gist (a with -|-);
alter table pp add exclude using gist (a with =, b with =, c with &&);
\d pp
create table pi (a int, b int, c text) partition by range (a);
create index pi_c on only pi (c);
create table pi1 partition of pi for values from (0) to (10);
create index pi1_c on pi1 (c);
alter table pi_c attach partition pi1_c for values from (10) to (20);
alter table pi1_c attach partition pi1_c for values from (10) to (20);
alter table pi attach partition pi1 for values from (10) to (20);
create table pr (a int);
alter table pr attach partition pi1 for values from (0) to (1);
alter index pi attach partition pi1_c;
alter index pi_c attach partition pi1;
alter index pi1_c attach partition pi1_c;
alter index pi_c attach partition pi1_c;
\d+ pi1_c
create table pu (a int, b int) partition by range (a);
create unique index pu_a_idx on pu (a);
alter table pu add primary key using index pu_a_idx;
alter table pu add constraint pu_ck check (a > 0);
alter table pu add unique (a, b);
drop table pu, pi, pp, pt_b, pt_a cascade;
