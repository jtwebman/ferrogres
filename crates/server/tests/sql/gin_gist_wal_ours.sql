-- P2-3b: a small GIN and GiST workload for gin_gist_wal_recovery's
-- ferrogres-crashes direction: we log every changed index page as a
-- full-page image, so gin_gist_wal.sql would write hundreds of MB of WAL.
-- Same tables as gin_gist_wal.sql (gin_gist_wal_check.sql reads both).
create table g (id int, a int[], t tsvector) with (autovacuum_enabled = off);
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(1, 3000) i;
create index g_a on g using gin (a) with (fastupdate = off);
create index g_t on g using gin (t) with (fastupdate = on, gin_pending_list_limit = 64);
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(3001, 3500) i;
delete from g where id % 3 = 0 or id between 1000 and 2000;
vacuum g;
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(20001, 20100) i;
create table p (id int, pt point, b box) with (autovacuum_enabled = off);
insert into p select i, point(i % 100, i / 100), box(point(i % 100, i / 100), point(i % 100 + 1, i / 100 + 1)) from generate_series(1, 3000) i;
create index p_pt on p using gist (pt);
create index p_b on p using gist (b);
insert into p select i, point(i % 100 + 0.5, i / 100), box(point(i % 100, i / 100), point(i % 100 + 2, i / 100 + 2)) from generate_series(3001, 3500) i;
delete from p where id between 1000 and 2500 or id % 7 = 0;
vacuum p;
insert into p select i, point(i % 100 + 0.75, i / 100), box(point(i % 100, i / 100), point(i % 100 + 3, i / 100 + 3)) from generate_series(1000, 1100) i;
