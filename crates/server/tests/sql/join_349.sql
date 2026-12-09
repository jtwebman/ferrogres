-- P1-349: join leftovers.
create table j9_tk (thousand int, twothousand int, tenthous int);
insert into j9_tk select g % 1000, g % 2000, g from generate_series(0, 9999) g;
create index j9_tk_th on j9_tk (thousand, tenthous);
analyze j9_tk;

-- a merge key's useful direction is the ORDER BY's for its class
-- (pathkeys.c right_merge_direction): a backward index scan feeds the
-- eager Partial GroupAggregate
set enable_hashjoin = 0;
set enable_nestloop = 0;
set enable_hashagg = 0;
explain (costs off)
select x.thousand, x.twothousand, count(*)
from j9_tk x inner join j9_tk y on x.thousand = y.thousand
group by x.thousand, x.twothousand
order by x.thousand desc, x.twothousand;
select x.thousand, x.twothousand, count(*)
from j9_tk x inner join j9_tk y on x.thousand = y.thousand
group by x.thousand, x.twothousand
order by x.thousand desc, x.twothousand limit 3;
reset enable_hashagg;
reset enable_nestloop;
reset enable_hashjoin;
