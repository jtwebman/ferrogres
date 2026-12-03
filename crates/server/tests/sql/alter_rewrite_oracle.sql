-- P1-127 oracle: tables whose indexes ALTER TABLE rebuilt (rewrites, type
-- changes, a reused index file), checked by stock in our folder with
-- sql/alter_rewrite_check.sql.
create table ra (a int primary key, b text, c int[], d point, e int);
insert into ra select g, 'x' || (g % 700), array[g % 50, g], point(g % 90, g / 90), g
  from generate_series(1, 4000) g;
create index ra_b on ra (b);
create index ra_bh on ra using hash (b);
create index ra_c on ra using gin (c);
create index ra_d on ra using gist (d);
create unique index ra_e on ra (e);
alter table ra add column f float8 default random();
alter table ra alter column a type bigint, alter column c type bigint[];
alter table ra alter column b type varchar(30);
alter table ra alter column e type int8 using e * 2;
create table rb (k varchar(10) primary key, v varchar(10));
create index rb_v on rb (v);
insert into rb select 'k' || g, 'v' || (g % 13) from generate_series(1, 3000) g;
alter table rb alter column k type varchar(20), alter column v type text;
insert into rb select 'n' || g, 'w' || g from generate_series(1, 500) g;
create table rc (id int primary key, r int references rc);
insert into rc select g, nullif(g - 1, 0) from generate_series(1, 2000) g;
alter table rc alter column id type bigint, alter column r type bigint;
