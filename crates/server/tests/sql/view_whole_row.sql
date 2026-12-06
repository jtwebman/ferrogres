-- P1-261: a whole-row reference in a view or rule is stored as a whole-row
-- Var and expanded to the relation's columns when the rule is used, so a
-- column added later shows up (alter_table at_view_1 / at_view_2).
create table at_base_table(id int, stuff text);
insert into at_base_table values (23, 'skidoo');
create view at_view_1 as select * from at_base_table bt;
create view at_view_2 as select *, to_json(v1) as j from at_view_1 v1;
select pg_get_viewdef('at_view_2');
explain (verbose, costs off) select * from at_view_2;
select * from at_view_2;
create or replace view at_view_1 as select *, 2+2 as more from at_base_table bt;
select pg_get_viewdef('at_view_2');
explain (verbose, costs off) select * from at_view_2;
select * from at_view_2;
create view at_view_3 as select v1 from at_view_1 v1;
select pg_get_viewdef('at_view_3');
select * from at_view_3;
drop view at_view_3, at_view_2;
drop view at_view_1;
drop table at_base_table;

-- a whole row nulled by an outer join
create table wr_a(a int, b text);
create table wr_b(c int, d text);
insert into wr_a values (1, 'x');
create view wr_v as select wr_a.a, wr_b from wr_a left join wr_b on false;
select *, wr_b is null as isnull from wr_v;
select pg_get_viewdef('wr_v');

-- rules, materialized views, dropped and added columns, renames
create table wr_t(a int, b text, z int);
alter table wr_t drop column z;
insert into wr_t values (1, 'x');
create table wr_log(r text);
create rule wr_r as on insert to wr_t do also insert into wr_log values (row_to_json(new)::text);
create view wr_tv as select a, row_to_json(wr_t) k, wr_t from wr_t;
create materialized view wr_m as select row_to_json(wr_t) j from wr_t;
create view wr_tv2 as select x, x.* from wr_t x where x is not null;
alter table wr_t add column c int default 7;
insert into wr_t values (2, 'y');
select * from wr_log;
select * from wr_tv order by a;
refresh materialized view wr_m;
select * from wr_m order by j::text;
select pg_get_viewdef('wr_tv');
explain (verbose, costs off) select * from wr_tv;
select pg_get_viewdef('wr_tv2');
select * from wr_tv2 order by a;
select pg_get_ruledef(oid) from pg_rewrite where rulename = 'wr_r';
alter table wr_t rename a to aa;
explain (verbose, costs off) select * from wr_tv;
select * from wr_tv order by 1;
drop materialized view wr_m;
drop view wr_tv, wr_tv2, wr_v;
drop table wr_t, wr_log, wr_a, wr_b;
