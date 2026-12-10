-- P8-4d bloom_wal_recovery: a bloom index built, inserted into (the
-- not-full list, new pages), vacuumed (deleted pages, the FSM), reused,
-- after the extension and an empty unlogged index (made before the
-- checkpoint: stock does not WAL-log its init fork). Checked by
-- bloom_wal_check.sql.
create table bl (i int4, t text) with (autovacuum_enabled = off);
insert into bl select i % 10, substr(md5(i::text), 1, 1) from generate_series(1, 3000) i;
create index bl_idx on bl using bloom (i, t) with (col1 = 3);
insert into bl select i % 10, substr(md5(i::text), 1, 1) from generate_series(3001, 4000) i;
delete from bl where i > 1 or t = 'a';
vacuum bl;
insert into bl select i % 10, substr(md5(i::text), 1, 1) from generate_series(1, 2500) i;
create table bl2 (a int4, b int4, c text) with (autovacuum_enabled = off);
create index bl2_idx on bl2 using bloom (a, b, c) with (length = 64, col2 = 4);
insert into bl2 select i, i % 13, i::text from generate_series(1, 1500) i;
