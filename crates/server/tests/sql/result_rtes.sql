-- P1-268: FROM-less subqueries, single-row VALUES and constant functions
-- in FROM become RESULT entries; remove_useless_result_rtes drops them
-- where joining their one row changes nothing.
create table rr (f1 int, f2 text);
insert into rr select g, 'x' || g from generate_series(-2, 5) g;
create table rt (unique1 int primary key, stringu1 text);
insert into rt select g, case when g % 3 = 0 then 'bob' else 'al' || g end
  from generate_series(0, 99) g;
analyze rr;
analyze rt;
-- a left join to one on true goes; with a qual it stays, the qual reading
-- its columns directly
explain (costs off) select * from rr left join (select 1 as x) s on true;
explain (verbose, costs off) select * from rr left join (select 1 as x) s on f1 = x;
select * from rr left join (select 1 as x) s on f1 = x order by f1;
explain (verbose, costs off) select * from rr left join (select 1 as x) s on f1 > 0;
-- one on the preserved side reads nothing
explain (verbose, costs off) select f1 from (select 1 as x) s left join rr on true;
explain (verbose, costs off)
  select f1 from (select 1 as x, 2 as y) s left join rr on f1 = y;
-- its PlaceHolderVars move to what stays; a lateral reader keeps it
explain (verbose, costs off)
select * from
  (select 1 as x) ss1 left join (select 2 as y) ss2 on (true),
  lateral (select ss2.y as z limit 1) ss3;
select * from
  (select 1 as x) ss1 left join (select 2 as y) ss2 on (true),
  lateral (select ss2.y as z limit 1) ss3;
-- after outer-join reduction it is under an inner join
explain (verbose, costs off)
with viewer as (select 'bob' as id)
select count(*) from rt left join viewer on true where rt.stringu1 = viewer.id;
with viewer as (select 'bob' as id)
select count(*) from rt left join viewer on true where rt.stringu1 = viewer.id;
explain (verbose, costs off)
with ctetable as not materialized (select 1 as f1)
select * from ctetable c1
where f1 in (select c3.f1 from ctetable c2 full join ctetable c3 on true);
with ctetable as not materialized (select 1 as f1)
select * from ctetable c1
where f1 in (select c3.f1 from ctetable c2 full join ctetable c3 on true);
-- a WHERE of one goes up to the join; the empty side is a gated Result
explain (verbose, costs off)
select * from (values (1),(2)) v(x)
  left join (select q from (select 7 as q from (select where false) ss1) ss2
             left join (select 8 as z) ss3 on true) ss4 on true;
select * from (values (1),(2)) v(x)
  left join (select q from (select 7 as q from (select where false) ss1) ss2
             left join (select 8 as z) ss3 on true) ss4 on true;
explain (verbose, costs off)
select * from (select 0 as val0) as ss0
  left join (select 1 as val) as ss1 on true
  left join lateral (select ss1.val as val_filtered where false) as ss2 on true;
select * from (select 0 as val0) as ss0
  left join (select 1 as val) as ss1 on true
  left join lateral (select ss1.val as val_filtered where false) as ss2 on true;
-- nested ones, PlaceHolderVars inside PlaceHolderVars
SELECT * FROM
( SELECT 1 as key1 ) sub1
LEFT JOIN
( SELECT sub3.key3, sub4.value2, COALESCE(sub4.value2, 66) as value3 FROM
    ( SELECT 1 as key3 ) sub3
    LEFT JOIN
    ( SELECT sub5.key5, COALESCE(sub6.value1, 1) as value2 FROM
        ( SELECT 1 as key5 ) sub5
        LEFT JOIN
        ( SELECT 2 as key6, 42 as value1 ) sub6
        ON sub5.key5 = sub6.key6
    ) sub4
    ON sub4.key5 = sub3.key3
) sub2
ON sub1.key1 = sub2.key3;
-- a constant function anywhere in the join tree
create function f_imm(i integer) returns integer as
$$ begin return i; end; $$ language plpgsql immutable;
explain (costs off)
select unique1 from rt, lateral f_imm(1) x where x in (select 17);
explain (costs off) select unique1, x from rt join f_imm(1) x on unique1 = x;
explain (costs off) select unique1, x from rt left join f_imm(1) x on unique1 = x;
explain (costs off) select unique1, x from rt right join f_imm(1) x on unique1 = x;
explain (costs off) select unique1, x from rt full join f_imm(1) x on unique1 = x;
select unique1, x from rt right join f_imm(1) x on unique1 = x;
select count(*), count(x) from rt left join f_imm(1) x on unique1 = x;
-- a single-row VALUES on the preserved side, then an inner join
select s.* from (values (1)) as v(z)
  left join (select 123 as c, f1 as x from rr) s on true
where s.x = 3;
-- grouping sets keep them (every read a PlaceHolderVar)
select x, count(*) from (values (1)) v(x), rr group by rollup (x) order by x;
