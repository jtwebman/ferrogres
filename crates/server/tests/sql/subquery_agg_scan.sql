-- P5-39: a grouping over an aggregating subquery (TPC-H Q13). The Subquery
-- Scan reading only some of the subquery's columns is removed (its parent
-- takes a physical target list), but cost_subqueryscan charged a tuple's
-- cost for it (allpaths.c set_subquery_pathlist trivial_pathtarget), with
-- that target's width; the parent's Group Key names the aggregate bare.
create table sqa (a int, b int) with (autovacuum_enabled = off);
insert into sqa select g % 1000, g from generate_series(1, 10000) g;
analyze sqa;
explain verbose select c, count(*) from (select a, count(b) c from sqa group by a) s group by c;
explain select c, count(*) from (select a, count(b) c from sqa group by a) s group by c order by 2 desc;
explain select c, a, count(*) from (select a, count(b) c from sqa group by a) s group by c, a;
explain select a, c, count(*) from (select a, count(b) c from sqa group by a) s group by c, a;
explain select c, count(*) from (select a, count(b) c from sqa group by a) s where c > 3 group by c;
explain select l, count(*) from (select distinct lower(b::text) l, a from sqa) s group by l;
explain select c from (select a, count(b) c from sqa group by a) s order by c;
explain select x.c, count(*) from (select a, count(b) c from sqa group by a) x join sqa on sqa.a = x.c group by x.c;
select c, count(*) from (select a, count(b) c from sqa group by a) s group by c order by 1;
