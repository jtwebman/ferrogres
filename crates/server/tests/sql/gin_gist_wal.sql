-- P2-3b: GIN and GiST writes that make stock log every record type
-- gin_redo and gist_redo replay (gin_gist_wal_recovery, after a checkpoint).
-- GIN: entry inserts and splits, a posting tree (key 0) with leaf inserts,
-- splits, vacuum and a page deletion; a fast-update pending list.
create table g (id int, a int[], t tsvector) with (autovacuum_enabled = off);
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(1, 2000) i;
create index g_a on g using gin (a) with (fastupdate = off);
create index g_t on g using gin (t) with (fastupdate = on, gin_pending_list_limit = 64);
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(2001, 20000) i;
delete from g where id % 3 = 0 or id between 5000 and 15000;
vacuum g;
insert into g select i, array[0, i % 100, i], to_tsvector('simple', 'w' || (i % 50) || ' x' || i) from generate_series(20001, 22000) i;
-- GiST: inserts and splits; index scans mark dead tuples that the next
-- inserts prune (DELETE); VACUUM deletes emptied leaves, and once
-- recyclable a second VACUUM hands them to inserts (PAGE_REUSE).
create table p (id int, pt point, b box) with (autovacuum_enabled = off);
insert into p select i, point(i % 100, i / 100), box(point(i % 100, i / 100), point(i % 100 + 1, i / 100 + 1)) from generate_series(1, 2000) i;
create index p_pt on p using gist (pt);
create index p_b on p using gist (b);
insert into p select i, point(i % 100, i / 100), box(point(i % 100, i / 100), point(i % 100 + 1, i / 100 + 1)) from generate_series(2001, 20000) i;
delete from p where id between 3000 and 15000 or id % 7 = 0;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*) from p where pt <@ box(point(0, 0), point(100, 200));
select count(*) from p where b && box(point(0, 0), point(100, 200));
reset enable_seqscan;
reset enable_bitmapscan;
insert into p select i, point(i % 100 + 0.25, i / 100), box(point(i % 100, i / 100), point(i % 100 + 1, i / 100 + 1)) from generate_series(1, 20000, 3) i where i < 3000 or i > 15000;
vacuum p;
insert into p select i, point(i % 100 + 0.5, i / 100), box(point(i % 100, i / 100), point(i % 100 + 2, i / 100 + 2)) from generate_series(20001, 21000) i;
vacuum p;
insert into p select i, point(i % 100 + 0.75, i / 100), box(point(i % 100, i / 100), point(i % 100 + 3, i / 100 + 3)) from generate_series(3000, 15000) i;
