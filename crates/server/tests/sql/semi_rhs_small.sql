-- P5-39: a semi or anti join's RHS of parallel-safe tables too small for
-- partial paths is parallel safe (allpaths.c set_rel_consider_parallel
-- looks at safety, not size): the join of a partial LHS gets partial
-- paths (TPC-H Q16's NOT IN).
create table sab (k int not null, g int, pad text) with (autovacuum_enabled = off);
create table sas (k int not null, c text) with (autovacuum_enabled = off);
insert into sab select g, g % 300, repeat('p', 200) from generate_series(1, 40000) g;
insert into sas select g * 7, case when g % 3 = 0 then 'bad' else 'ok' end from generate_series(1, 300) g;
vacuum analyze sab, sas;
set parallel_setup_cost = 10;
set parallel_tuple_cost = 0.001;
explain select g, count(*) from sab where k not in (select k from sas where c = 'bad') group by g order by g;
explain select count(*) from sab where k not in (select k from sas where c = 'bad');
explain select count(*) from sab where exists (select from sas where sas.k = sab.k and c = 'bad');
select count(*), sum(g) from sab where k not in (select k from sas where c = 'bad');
