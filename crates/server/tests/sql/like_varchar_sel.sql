-- P5-12b: a LIKE on a varchar column (relabeled to text) is estimated
-- from the column's histogram and MCVs like on a text column
-- (selfuncs.c patternsel reads examine_variable's exposed type): TPC-H
-- Q9's p_name LIKE '%green%', Q2's p_type LIKE '%BRASS'.
create table lv (id int, name varchar(40), kind varchar(25), tag text) with (autovacuum_enabled = off);
insert into lv select g,
  (array['red', 'green', 'blue', 'ivory', 'khaki', 'linen', 'navy', 'peach'])[1 + g % 8] || ' '
    || (array['frosted', 'dim', 'pale', 'smoke', 'puff'])[1 + g % 5] || ' ' || g,
  (array['STANDARD', 'SMALL', 'LARGE'])[1 + g % 3] || ' ' || (array['TIN', 'BRASS', 'COPPER', 'NICKEL'])[1 + g % 4],
  'x' || g
  from generate_series(1, 20000) g;
analyze lv;
explain select * from lv where name like '%green%';
explain select * from lv where name like 'navy%';
explain select * from lv where name not like '%pale%';
explain select * from lv where kind like '%BRASS';
explain select * from lv where kind::text ~ 'TIN$';
explain select * from lv where tag like '%12%';
select count(*) from lv where name like '%green%' and kind like '%BRASS';
