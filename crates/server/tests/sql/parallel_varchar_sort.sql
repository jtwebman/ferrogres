-- P5-4 (TPC-H Q16): a Sort under a Gather Merge on a varchar column, at the
-- scan and at a join: the comparison is the text opclass's (em_datatype),
-- not looked up for varchar (no "USING <" either).
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
set min_parallel_table_scan_size = 0;
create table vs (k int, v varchar(25));
insert into vs select i, 'type' || (i % 37) from generate_series(1, 20000) i;
create table vw (k int, w int);
insert into vw select i, i % 7 from generate_series(1, 20000) i;
analyze vs, vw;
explain (costs off, verbose)
select v, count(distinct k) from vs group by v order by v;
select v, count(distinct k) from vs group by v order by v;
explain (costs off, verbose)
select v, count(distinct w) from vs join vw using (k) group by v order by v;
select v, count(distinct w) from vs join vw using (k) group by v order by v;
drop table vs, vw;
