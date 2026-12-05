select count(*), sum(v), sum(length(pad)) from ev;
select pg_relation_size('ev') / 8192 as heap_blocks;
select ctid, id, v, length(pad) from ev where id in (1, 3, 21, 7777, 19999, 25999) order by id;
set enable_seqscan = off;
set enable_bitmapscan = off;
select count(*), sum(v) from ev where id between 100 and 15000;
select count(*), min(v) from ev where v < 0;
