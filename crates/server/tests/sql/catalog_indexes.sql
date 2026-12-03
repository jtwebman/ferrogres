-- Broad DDL whose catalog rows (and their catalog index entries) stock
-- must find through its system indexes (P2-4c).
create schema cidx;
set search_path = cidx, public;
create type mood as enum ('sad', 'ok');
alter type mood add value 'happy';
create type pair as (a int, b text);
create domain posint as int check (value > 0);
create type floatrange as range (subtype = float8);
create sequence seq1 start 10;
create table t1 (
    id int primary key,
    name text not null unique,
    m mood default 'ok',
    p pair,
    n posint,
    r floatrange,
    created int generated always as identity,
    check (id < 1000)
);
create table t2 (
    id int references t1 (id) on delete cascade,
    v numeric(10, 2) default 0,
    big text
);
create index t2_v on t2 (v desc nulls last);
create index t2_expr on t2 (lower(left(big, 5))) where v > 0;
create unique index t1_lower on t1 (lower(name));
insert into t1 (id, name, m, n) values (1, 'one', 'happy', 5), (2, 'two', 'sad', 7);
insert into t2 values (1, 1.5, repeat('x', 5000)), (2, 2.5, 'y');
create function add1(int) returns int language sql immutable as 'select $1 + 1';
create function body(a int) returns int language sql begin atomic select a * 2; end;
create function trg() returns trigger language plpgsql as $$
begin new.v := coalesce(new.v, 0) + 1; return new; end $$;
create trigger t2_trg before insert on t2 for each row execute function trg();
create view v1 as select id, name, add1(id) as next from t1;
create view v2 as select t1.name, t2.v from t1 join t2 using (id);
create materialized view mv1 as select id, count(*) from t2 group by id;
create table parted (k int, x text) partition by range (k);
create table parted_1 partition of parted for values from (0) to (100);
create table kid (extra int) inherits (t2);
alter table t1 add column note varchar(20) default 'n';
alter table t1 rename column note to remark;
alter table t1 alter column remark set not null;
alter table t2 add constraint v_pos check (v >= 0);
alter table t2 rename to t2r;
alter index t2_v rename to t2r_v;
alter view v1 rename to v1r;
alter function add1(int) rename to plus1;
alter table t1 drop column n;
alter sequence seq1 owned by t1.id;
comment on table t1 is 'the first';
comment on column t1.name is 'its name';
create role cidx_role;
grant select on t1 to cidx_role;
alter table t1 enable row level security;
create policy p1 on t1 using (id > 0);
create statistics st1 on id, name from t1;
create table gone (a int primary key, b text);
create type gone_t as (x int);
create function gone_f() returns int language sql as 'select 1';
drop table gone;
drop type gone_t;
drop function gone_f();
analyze t1;
vacuum t2r;
create table t3 (a int, b text);
create index t3_a on t3 (a);
alter table t3 alter column b type varchar(30);
truncate t3;
drop index t3_a;
-- DML on system catalogs: index entries, and the session sees it
update pg_class set reltuples = 10 where relname = 't3';
select relname, reltuples from pg_class where relname = 't3';
update pg_class set reloptions = '{fillfactor=13,illegal_option=4}' where oid = 't3'::regclass;
alter table t3 reset (illegal_option);
select reloptions from pg_class where oid = 't3'::regclass;
begin;
update pg_attribute set attoptions = null where attrelid = 't3'::regclass;
delete from pg_description where objoid = 't1'::regclass and objsubid = 1;
rollback;
select col_description('t1'::regclass, 1);
reset search_path;
