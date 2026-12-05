-- P1-242: create_view sweep (whole-row casts, LATERAL, CAST, join USING coercion,
-- restrict_nonsystem_relation_kind)

create table cvs_int8(q1 int8, q2 int8);
create type cvs_nested as (a cvs_int8);
create view cvs15 as select row(i.*::cvs_int8)::cvs_nested from cvs_int8 i;
select pg_get_viewdef('cvs15', true);
create view cvs16 as select * from cvs_int8 i, lateral(values(i.*::cvs_int8)) ss;
select pg_get_viewdef('cvs16', true);
create view cvs17 as select * from cvs_int8 i where i.* in (values(i.*::cvs_int8));
select pg_get_viewdef('cvs17', true);
create view cvs_lat as select ss.* from cvs_int8 i, lateral (select i.q1 as z) ss;
select pg_get_viewdef('cvs_lat', true);
create view cvs_fn as select * from cvs_int8 i, generate_series(1, i.q2) g;
select pg_get_viewdef('cvs_fn', true);
create view cvs_rec as
with cte as materialized (select r from (values(1,2),(3,4)) r)
select (cte.r).column2 as col_a from cte;
select pg_get_viewdef('cvs_rec', true);
create view cvs_cast as select * from cast(1+2 as int8) i8, cast('foo' is normalized as boolean) isn;
select pg_get_viewdef('cvs_cast', true);

create table cvs7a (x date, xx int, y int);
alter table cvs7a drop column xx;
create table cvs8a (x timestamptz, z int);
create view cvs_using as select * from cvs7a left join cvs8a using (x);
select pg_get_viewdef('cvs_using', true);

create view cvs_longv as
select * from cvs_int8 xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
union all
select * from cvs_int8 xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx;
explain (costs off) select * from cvs_longv;
