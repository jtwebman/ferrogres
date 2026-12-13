-- Sublinks inside a pulled-up sublink's WHERE become semi/anti joins
-- (pull_up_sublinks_qual_recurse on the new join's quals), and a subquery
-- scan's physical target list shows its subquery's resjunk columns.
create table sn_a (c1 int, c2 int);
create table sn_b (c1 int, c2 int);
create table sn_c (c1 int, c2 int);
insert into sn_a select g, g % 7 from generate_series(1, 50) g;
insert into sn_b select g, g % 5 from generate_series(1, 50) g;
insert into sn_c select g, g % 3 from generate_series(1, 20) g;
analyze sn_a, sn_b, sn_c;
explain (verbose, costs off) select * from sn_a up where exists (select c1 from sn_b where exists (select 1 from sn_c where sn_c.c2 = sn_b.c2) and c1 = up.c1) and up.c1 > 10 order by up.c1 limit 10;
select * from sn_a up where exists (select c1 from sn_b where exists (select 1 from sn_c where sn_c.c2 = sn_b.c2) and c1 = up.c1) and up.c1 > 10 order by up.c1 limit 10;
explain (verbose, costs off) select * from sn_a up where exists (select 1 from sn_b where not exists (select 1 from sn_c where sn_c.c1 = sn_b.c1) and sn_b.c1 = up.c1);
select count(*) from sn_a up where exists (select 1 from sn_b where not exists (select 1 from sn_c where sn_c.c1 = sn_b.c1) and sn_b.c1 = up.c1);
explain (verbose, costs off) select * from sn_a up where exists (select 1 from sn_b where exists (select 1 from sn_c where sn_c.c2 = up.c2) and sn_b.c1 = up.c1);
select count(*) from sn_a up where exists (select 1 from sn_b where exists (select 1 from sn_c where sn_c.c2 = up.c2) and sn_b.c1 = up.c1);
set enable_hashagg to false;
explain (verbose, costs off) select c2, s from sn_a, lateral (select sum(sn_b.c1 + sn_a.c1) s from sn_b group by sn_b.c2) q where sn_a.c2 * 2 = q.s order by 1;
select c2, s from sn_a, lateral (select sum(sn_b.c1 + sn_a.c1) s from sn_b group by sn_b.c2) q where sn_a.c2 * 200 = q.s order by 1, 2;
reset enable_hashagg;
