-- P2-1a: a table and indexes several times shared_buffers (1MB), so
-- inserts, updates and scans evict dirty pages between checkpoints.
create table ev (id int primary key, v int, pad text) with (autovacuum_enabled = off);
insert into ev select g, g, repeat('x', 200) from generate_series(1, 20000) g;
update ev set v = v + 1 where id % 3 = 0;
checkpoint;
update ev set v = v * 2 where id % 7 = 0;
delete from ev where id % 11 = 0;
create index ev_v on ev (v);
insert into ev select g, -g, repeat('y', 100) from generate_series(20001, 26000) g;
update ev set pad = 'short' where id % 13 = 0;
