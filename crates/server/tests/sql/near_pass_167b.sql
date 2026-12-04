-- user-defined base type with text I/O functions and no RECEIVE/SEND
create type np167b_ctext;
create function np167b_ctext_in(cstring) returns np167b_ctext
    as 'textin' language internal immutable strict;
create function np167b_ctext_out(np167b_ctext) returns cstring
    as 'textout' language internal immutable strict;
create type np167b_ctext (input = np167b_ctext_in, output = np167b_ctext_out,
                          like = text, collatable = true);
create function np167b_ctext_lower(np167b_ctext) returns text
    as 'lower' language internal immutable strict;
create cast (np167b_ctext as text) with function np167b_ctext_lower(np167b_ctext) as implicit;
create table np167b_pk (k text primary key);
insert into np167b_pk values ('abc');
create table np167b_fk (a np167b_ctext references np167b_pk);
insert into np167b_fk values ('ABC');
select a from np167b_fk;
drop table np167b_fk, np167b_pk;
drop cast (np167b_ctext as text);
drop type np167b_ctext cascade;

-- FK lock in a read-only transaction
create table np167b_p (a int primary key);
insert into np167b_p values (1);
create table np167b_f (a int references np167b_p deferrable initially deferred);
begin;
insert into np167b_f values (1);
set transaction read only;
commit;
select count(*) from np167b_f;
drop table np167b_f, np167b_p;

-- ALTER CONSTRAINT: enforceability and deferrability together
create table np167b_p2 (a int primary key);
create table np167b_f2 (a int, constraint np167b_fk foreign key (a) references np167b_p2 deferrable initially deferred);
alter table np167b_f2 alter constraint np167b_fk not enforced not deferrable;
select condeferrable, condeferred, conenforced, convalidated from pg_constraint where conname = 'np167b_fk';
drop table np167b_f2, np167b_p2;

-- ON_ERROR SET_NULL into a NOT NULL domain
create domain np167b_nn as int not null;
create table np167b_c (a np167b_nn, b int);
copy np167b_c from stdin with (on_error set_null);
x	1
\.
drop table np167b_c;
drop domain np167b_nn;

-- JSON_TABLE view deparse has no default alias
create view np167b_jt as select * from json_table('[1]', '$[*]' columns (a int path '$'));
\sv np167b_jt
drop view np167b_jt;

-- PASSING a string-category base type; hard errors in domain checks
create type np167b_str;
create function np167b_str_in(cstring) returns np167b_str as 'textin' language internal immutable strict;
create function np167b_str_out(np167b_str) returns cstring as 'textout' language internal immutable strict;
create type np167b_str (input = np167b_str_in, output = np167b_str_out, like = text, category = 'S');
select json_query(jsonb 'null', '$c' passing 'abc'::np167b_str as c);
drop type np167b_str cascade;
create domain np167b_int as int check (1 / coalesce(value, 0) = 0);
create type np167b_comp as (a int, b np167b_int);
select json_query(jsonb '{"a": 1, "b": "B"}', '$' returning np167b_comp);
select json_query(jsonb '{"a": 1, "b": 0}', '$' returning np167b_comp);
drop type np167b_comp;
drop domain np167b_int;

-- child row type cast to its parent
create table np167b_parent (a int);
create table np167b_child () inherits (np167b_parent);
select '(1)'::np167b_child::np167b_parent;
select json_query('"a"', '$.a' returning np167b_parent default (select '(1)')::np167b_child::np167b_parent on error);
drop table np167b_parent, np167b_child;
