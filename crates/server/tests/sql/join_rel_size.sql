-- P5-39: a join node's rows and width are its join relation's
-- (createplan.c copy_generic_path_info), not recomputed from the chosen
-- inputs: the foreign key's selectivity (costsize.c
-- get_foreign_key_join_selectivity) shows in hash and merge joins, and the
-- width counts only the columns needed above the join
-- (relnode.c build_joinrel_tlist). TPC-H Q9's part / partsupp / lineitem.
create table jp (a int primary key, pad text) with (autovacuum_enabled = off);
create table jc (id int, c int references jp, x numeric, y text) with (autovacuum_enabled = off);
insert into jp select g, repeat('p', 30) from generate_series(1, 1000) g;
insert into jc select g, 1 + g % 900, g * 1.5, repeat('y', 20) from generate_series(1, 10000) g;
-- more distinct values than the referenced table has rows: eqjoinsel's
-- 1/nd would undercount the join
alter table jc alter c set (n_distinct = 2000);
create table jd (c int, z int) with (autovacuum_enabled = off);
insert into jd select g, g % 7 from generate_series(1, 1000) g;
analyze jp, jc, jd;
explain select * from jc, jp where c = a;
set enable_hashjoin = off;
explain select jc.id from jc, jp where c = a;
reset enable_hashjoin;
explain select jc.id, jc.x from jc join jp on c = a where jp.pad like '%q%';
-- jd.c is only read by the outer join's clause: the Hash under the upper
-- join is jp.a and jd.z wide
explain select jc.id, jc.x, jd.z from jc join (jp left join jd on jd.c = jp.a) on jc.c = jp.a;
select count(*), sum(jd.z) from jc join jp on c = a join jd on jd.c = jp.a;
