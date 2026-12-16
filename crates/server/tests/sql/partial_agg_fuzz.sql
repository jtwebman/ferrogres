-- P5-12b: the partially grouped rel's partial paths go through
-- add_partial_path: a Partial GroupAggregate over sorted input fuzzily as
-- cheap in total as the Partial HashAggregate drops it (better pathkeys),
-- so no Gather Merge of a sorted Partial HashAggregate (TPC-H Q12, Q4).
create table pf1 (id int, k text, v int) with (autovacuum_enabled = off);
insert into pf1 select g, 'k' || (g % 7), g % 1000 from generate_series(1, 200000) g;
create table pf2 (id int primary key, w int) with (autovacuum_enabled = off);
insert into pf2 select g, g % 3 from generate_series(1, 200000) g;
alter table pf1 alter v set statistics 1000;
analyze pf1, pf2;
set parallel_setup_cost = 0;
set parallel_tuple_cost = 0;
explain (costs off) select k, count(*) from pf1 where v < 1 group by k order by k;
select k, count(*) from pf1 where v < 1 group by k order by k;
explain (costs off) select k, sum(w) from pf1 join pf2 using (id) where v < 1 group by k order by k;
select k, sum(w) from pf1 join pf2 using (id) where v < 1 group by k order by k;
explain (costs off) select k, count(*) from pf1 where v < 100 group by k order by k;
