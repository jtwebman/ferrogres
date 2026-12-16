-- scalararraysel with a non-constant array: 10 elements, each estimated by
-- the operator's restriction function against a dummy non-constant rightop
-- (var_eq_non_const: 1/ndistinct here, not DEFAULT_EQ_SEL).
create table sps (k int, v int) with (autovacuum_enabled = off);
insert into sps select g % 100, g from generate_series(1, 10000) g;
analyze sps;
explain select * from sps where k = any ((select array_agg(i) from generate_series(1, 100, 15) i)::int[]);
explain select * from sps where k <> all ((select array_agg(i) from generate_series(1, 100, 15) i)::int[]);
explain select * from sps where k < any ((select array_agg(i) from generate_series(1, 100, 15) i)::int[]);
explain select * from sps where k = any (array[v, v + 1]);
