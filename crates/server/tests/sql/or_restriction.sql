-- P5-12b: a join OR clause whose every arm restricts a table gives that
-- table the OR of them as a scan qual (extract_restriction_or_clauses);
-- the join clause's selectivity is divided by each such restriction's
-- (consider_new_or_clause's norm_selec), so joins keep their rows
-- estimate (TPC-H Q7's nation pair: hash joins, not nested loops).
create table orn (k int primary key, name text) with (autovacuum_enabled = off);
insert into orn select g, 'n' || g from generate_series(1, 25) g;
create table orc (id int primary key, nk int) with (autovacuum_enabled = off);
insert into orc select g, g % 25 + 1 from generate_series(1, 15000) g;
create index on orc (nk);
create table ors (id int primary key, nk int) with (autovacuum_enabled = off);
insert into ors select g, g % 25 + 1 from generate_series(1, 1000) g;
create table oro (id int, cid int, sid int) with (autovacuum_enabled = off);
insert into oro select g, g % 15000 + 1, g % 997 + 1 from generate_series(1, 30000) g;
create index on oro (cid);
analyze orn, orc, ors, oro;
-- (with costs: the join's rows, 2 not 1; the bigger plan without costs:
-- our join widths count the columns their own clauses read, and our join
-- rows come from the inputs chosen, not from the first pair joined)
explain select * from orn n1, orn n2
  where (n1.name = 'n3' and n2.name = 'n7') or (n1.name = 'n7' and n2.name = 'n3');
explain (costs off) select n1.name, n2.name, count(*)
  from orn n1, orn n2, orc, ors, oro
  where oro.cid = orc.id and oro.sid = ors.id and orc.nk = n2.k and ors.nk = n1.k
    and ((n1.name = 'n3' and n2.name = 'n7') or (n1.name = 'n7' and n2.name = 'n3'))
  group by 1, 2 order by 1, 2;
select n1.name, n2.name, count(*)
  from orn n1, orn n2, orc, ors, oro
  where oro.cid = orc.id and oro.sid = ors.id and orc.nk = n2.k and ors.nk = n1.k
    and ((n1.name = 'n3' and n2.name = 'n7') or (n1.name = 'n7' and n2.name = 'n3'))
  group by 1, 2 order by 1, 2;
