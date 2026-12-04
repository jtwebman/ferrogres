-- arbiter inference: COALESCE over a NOT NULL column simplifies to the column
create table np159_nn (a int not null, b text);
create unique index np159_nn_key on np159_nn(coalesce(a, 0), lower(b));
explain (costs off) insert into np159_nn values(1, 'x') on conflict (coalesce(a, 0), lower(b)) do nothing;
explain (costs off) insert into np159_nn values(1, 'x') on conflict (a int4_ops, lower(b)) do nothing;
explain (costs off) insert into np159_nn values(1, 'x') on conflict (a) do nothing;
insert into np159_nn values(1, 'x') on conflict (a, lower(b)) do nothing;
insert into np159_nn values(1, 'X') on conflict (a, lower(b)) do nothing;
select * from np159_nn;
drop table np159_nn;
-- an EXISTS subplan is planned for its first row
create table np159_ic(key int4, fruit text);
create unique index np159_ic_key on np159_ic(key, lower(fruit) collate "C" text_pattern_ops);
explain (costs off) insert into np159_ic values(0, 'Crowberry') on conflict (key, lower(fruit)) do update set fruit = excluded.fruit
  where exists (select 1 from np159_ic ii where ii.key = excluded.key);
drop table np159_ic;
-- a lower ProjectSet's result in the top tlist is a reference
explain (verbose, costs off)
select generate_series(1, generate_series(1, 3)), generate_series(2, 4);
-- ORDER BY a constant needs no Sort
create table np159_few(id int, dataa text, datab text);
insert into np159_few values (1, 'a', 'b'), (2, 'c', 'd');
explain (costs off)
select 'foo' as f, generate_series(1,2) as g from np159_few order by 1;
select 'foo' as f, generate_series(1,2) as g from np159_few order by 1;
explain (costs off) select 'foo' as f, id from np159_few order by 1, 2;
drop table np159_few;
-- a VIRTUAL NOT NULL column is checked during a table rewrite
create table np159_g (a int, b int, x int generated always as ((a + b) * 2) virtual);
insert into np159_g (a, b) values (3, 7), (null, null);
alter table np159_g
  drop column x,
  alter column a type bigint,
  alter column b type bigint,
  add column x bigint generated always as ((a + b) * 2) virtual not null;  -- error
delete from np159_g where a is null;
alter table np159_g
  drop column x,
  alter column a type bigint,
  add column x bigint generated always as ((a + b) * 2) virtual not null;
select * from np159_g;
drop table np159_g;
-- VIRTUAL columns of an empty nullable side
create table np159_one (a int);
insert into np159_one values (1), (2);
create table np159_v (
  a int primary key,
  b int generated always as (a * 2),
  c int generated always as (10 + 10),
  d int generated always as (coalesce(f, 100)),
  e int,
  f int
);
insert into np159_v (a, f) values (1, 1), (2, 2);
explain (verbose, costs off)
select np159_one.a, t2.* from np159_one left join np159_v t2 on false;
select np159_one.a, t2.* from np159_one left join np159_v t2 on false;
drop table np159_one, np159_v;
-- a constant function call in FROM is pulled up
create table np159_ts (txtsample tsvector);
insert into np159_ts values ('new york'), ('old');
explain (costs off)
select * from np159_ts, to_tsquery('english', 'new') q where txtsample @@ q;
select * from np159_ts, to_tsquery('english', 'new') q where txtsample @@ q;
explain (costs off) select * from upper('a') u;
select * from upper('a') u;
select * from upper('a') with ordinality u;
select u, x from upper('a') u, generate_series(1,2) x;
select * from abs(-1) a, lateral (select a + 1) s;
drop table np159_ts;
