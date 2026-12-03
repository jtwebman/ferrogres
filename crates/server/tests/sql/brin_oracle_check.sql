-- P4-5 brin_index_files: scans of sql/brin_oracle.sql's indexes.
set enable_seqscan = off;
select count(*) from bo where id = 17;
select count(*) from bo where id between -10 and 5;
select count(*) from bo where id > 3300;
select count(*) from bo where id is null;
select count(*) from bo where t = 'w000420';
select count(*) from bo where t > 'x';
select count(*) from bo where b && box '(1,1),(2,2)';
select count(*) from bo where b @> box '(-3,-3),(3,3)';
select count(*) from bo where ip << inet '10.0.4.0/24';
select count(*) from bo where ip >>= inet '192.168.4.4';
select count(*) from bo where r @> 1500;
select count(*) from bo where r is null;
select count(*) from bo where pad = repeat('q', 400);
select count(*) from bo where pad > repeat('p', 420);
select count(*) from bo where t = 'w000421' and id = 421;
select count(*) from bo where t = 'v3300';
select count(*) from bo where ip = inet '10.0.4.4';
select count(*) from bo where id between 100 and 130 and ip > inet '10.0.0.100';
select count(*) from bo where ip = inet '192.168.0.0/16';
explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from bo where t = 'w000421';
explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from bo where id between 100 and 130 and ip > inet '10.0.0.100';
select count(*) from bw where a = 9999;
select count(*) from bw where a between 1300 and 1400;
explain (analyze, costs off, timing off, summary off, buffers off)
  select count(*) from bw where a between 1300 and 1400;
