-- P1-135 vacuum_files: deletes, VACUUM, inserts that reuse the space,
-- on a table with btree, hash and GIN indexes (and a TOAST table).
create table v (id int4, k int4, t text, arr int4[], pad text) with (autovacuum_enabled = off);
insert into v select g, g % 100, md5(g::text), array[g % 7, g % 11, g], null
  from generate_series(1, 5000) g;
create index v_id on v (id);
create index v_k on v using hash (k);
create index v_arr on v using gin (arr) with (fastupdate = off);
delete from v where id % 3 = 0;
-- (every leaf keeps a row: btree page deletion isn't done here)
delete from v where id > 4200 and id % 10 <> 0;
vacuum v;
insert into v select g, g % 100, md5(g::text), array[g % 5, g], null
  from generate_series(5001, 6500) g;
delete from v where id between 1000 and 1300;
vacuum (index_cleanup on) v;
insert into v select g, g % 100, md5(g::text), array[g % 3, g], repeat('x', 300)
  from generate_series(6501, 7300) g;
update v set k = k + 1 where id between 2000 and 2100;
vacuum v;
-- a table without indexes: dead tuples become unused at once
create table w (a int4, b text) with (autovacuum_enabled = off);
insert into w select g, repeat('y', g % 50) from generate_series(1, 3000) g;
delete from w where a % 2 = 0 or a > 2500;
vacuum w;
insert into w select g, 'z' from generate_series(3001, 4000) g;
