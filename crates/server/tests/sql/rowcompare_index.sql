-- P1-197: row comparisons as btree index conditions (indxpath.c
-- match_rowcompare_to_indexcol / expand_indexqual_rowcompare): plans and
-- results equal to a seq scan's, with NULLs, DESC and mixed-direction
-- index columns, truncated rows and cross-type operators.
create table rc (a int, b int, c int, d text);
insert into rc select x % 7, x % 11, x, 'v' || (x % 5) from generate_series(1, 400) x;
insert into rc values (null, 1, 1000, 'n'), (3, null, 1001, 'n'), (3, 4, null, 'n'), (null, null, null, null);
create index rc_ab on rc (a, b);
create index rc_adbc on rc (a, b desc, c);
create index rc_c on rc (c);
analyze rc;

-- reference: seq scan results
set enable_indexscan = off;
set enable_bitmapscan = off;
set enable_indexonlyscan = off;
select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (a, b) > (3, 4);
select count(*), sum(c) from rc where (a, b) < (3, 4);
select count(*), sum(c) from rc where (a, b) <= (3, 4);
select count(*), sum(c) from rc where (a, b, c) < (3, 4, 200);
select count(*), sum(c) from rc where (a, b, c) > (3, 4, 200);
select count(*), sum(c) from rc where (a, b) >= (3, null);
select count(*), sum(c) from rc where (a, b) > (null, 4);
select count(*), sum(c) from rc where (3, 4) < (a, b);
select count(*), sum(c) from rc where (a, c) >= (2, 100);
select count(*), sum(c) from rc where (a, b) >= (3::int8, 4::int8);
select count(*), sum(c) from rc where (a, d) > (3, 'v2');
select count(*), sum(c) from rc where (b, a) > (4, 3);
reset enable_indexscan;
reset enable_bitmapscan;
reset enable_indexonlyscan;

-- index scans
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (a, b) >= (3, 4);
explain (costs off) select count(*), sum(c) from rc where (a, b) > (3, 4);
select count(*), sum(c) from rc where (a, b) > (3, 4);
explain (costs off) select count(*), sum(c) from rc where (a, b) < (3, 4);
select count(*), sum(c) from rc where (a, b) < (3, 4);
select count(*), sum(c) from rc where (a, b) <= (3, 4);
explain (costs off) select count(*), sum(c) from rc where (a, b, c) < (3, 4, 200);
select count(*), sum(c) from rc where (a, b, c) < (3, 4, 200);
select count(*), sum(c) from rc where (a, b, c) > (3, 4, 200);
explain (costs off) select count(*), sum(c) from rc where (a, b) >= (3, null);
select count(*), sum(c) from rc where (a, b) >= (3, null);
explain (costs off) select count(*), sum(c) from rc where (a, b) > (null, 4);
select count(*), sum(c) from rc where (a, b) > (null, 4);
explain (costs off) select count(*), sum(c) from rc where (3, 4) < (a, b);
select count(*), sum(c) from rc where (3, 4) < (a, b);
explain (costs off) select count(*), sum(c) from rc where (a, c) >= (2, 100);
select count(*), sum(c) from rc where (a, c) >= (2, 100);
explain (costs off) select count(*), sum(c) from rc where (a, b) >= (3::int8, 4::int8);
select count(*), sum(c) from rc where (a, b) >= (3::int8, 4::int8);
explain (costs off) select count(*), sum(c) from rc where (a, d) > (3, 'v2');
select count(*), sum(c) from rc where (a, d) > (3, 'v2');
explain (costs off) select count(*), sum(c) from rc where (b, a) > (4, 3);
select count(*), sum(c) from rc where (b, a) > (4, 3);
-- ordered, forward and backward
explain (costs off) select a, b, c from rc where (a, b) > (5, 8) order by a, b limit 5;
select a, b, c from rc where (a, b) > (5, 8) order by a, b, c limit 5;
explain (costs off) select a, b from rc where (a, b) < (1, 3) order by a desc, b desc limit 5;
select a, b from rc where (a, b) < (1, 3) order by a desc, b desc limit 5;
select a, b from rc where (a, b) < (1, 3) order by a desc nulls last, b desc nulls last;
-- index only
explain (costs off) select a, b from rc where (a, b) between (2, 9) and (3, 1);
select a, b from rc where (a, b) >= (2, 9) and (a, b) <= (3, 1) order by 1, 2;

-- bitmap scans
set enable_indexscan = off;
reset enable_bitmapscan;
explain (costs off) select count(*), sum(c) from rc where (a, b, c) < (3, 4, 200);
select count(*), sum(c) from rc where (a, b, c) < (3, 4, 200);
explain (costs off) select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (3, 4) < (a, b);
select count(*), sum(c) from rc where (a, b) >= (3, null);
select count(*), sum(c) from rc where (a, c) >= (2, 100);
reset enable_indexscan;

-- DESC and mixed-direction indexes
drop index rc_ab;
set enable_bitmapscan = off;
explain (costs off) select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (a, b) >= (3, 4);
select count(*), sum(c) from rc where (a, b) < (3, 4);
select count(*), sum(c) from rc where (a, b, c) > (3, 4, 200);
select count(*), sum(c) from rc where (a, b, c) <= (3, 4, 200);
create index rc_desc on rc (a desc, b desc);
drop index rc_adbc;
explain (costs off) select count(*), sum(c) from rc where (a, b) > (3, 4);
select count(*), sum(c) from rc where (a, b) > (3, 4);
select count(*), sum(c) from rc where (a, b) <= (3, 4);
select a, b from rc where (a, b) <= (0, 3) order by a desc, b desc;
create index rc_nf on rc (a nulls first, b nulls first);
drop index rc_desc;
select a, b from rc where (a, b) < (0, 3) order by a nulls first, b nulls first;
select count(*), sum(c) from rc where (a, b) > (3, 4);
reset enable_bitmapscan;

-- a parameterized row comparison (generic plan)
prepare q(int, int) as select count(*), sum(c) from rc where (a, b) > ($1, $2);
execute q(3, 4);
execute q(3, null);
deallocate q;
reset enable_seqscan;
drop table rc;
