-- P2-3b: what gin_gist_wal.sql or gin_gist_wal_ours.sql left, read through
-- the GIN and GiST indexes, then through seq scans (gin_gist_wal_recovery).
select count(*), sum(id) from g;
select count(*), sum(id) from p;
set enable_seqscan = off;
select count(*), sum(id) from g where a @> array[0];
select count(*), sum(id) from g where a @> array[7];
select count(*), sum(id) from g where a && array[21001, 4999, 15001];
select count(*), sum(id) from g where t @@ 'w7';
select count(*), sum(id) from g where t @@ 'x12345 | x21999 | x3';
select count(*), sum(id) from p where pt <@ box(point(10, 10), point(40, 150));
select count(*), sum(id) from p where b && box(point(0, 0), point(30, 60));
select id, pt from p order by pt <-> point(50.1, 100.2), id limit 5;
set enable_indexscan = off;
set enable_bitmapscan = off;
set enable_seqscan = on;
select count(*), sum(id) from g where a @> array[0];
select count(*), sum(id) from g where a @> array[7];
select count(*), sum(id) from g where a && array[21001, 4999, 15001];
select count(*), sum(id) from g where t @@ 'w7';
select count(*), sum(id) from g where t @@ 'x12345 | x21999 | x3';
select count(*), sum(id) from p where pt <@ box(point(10, 10), point(40, 150));
select count(*), sum(id) from p where b && box(point(0, 0), point(30, 60));
select id, pt from p order by pt <-> point(50.1, 100.2), id limit 5;
