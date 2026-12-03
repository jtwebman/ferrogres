-- P1-168: anycompatiblerange family, defaults of polymorphic parameters,
-- cstring literals, I/O functions of pseudo-types, array_larger on rows.
create function pr_f(x anycompatiblerange, y anycompatible, z anycompatible) returns anycompatiblearray as $$
  select array[lower(x), upper(x), y, z]
$$ language sql;
select pr_f(int4range(42, 49), 11, 2::smallint) as i, pr_f(float8range(4.5, 7.8), 7.8, 11::real) as n;
select pr_f(int4range(42, 49), 11, 4.5) as fail;
drop function pr_f(anycompatiblerange, anycompatible, anycompatible);
create function pr_f(x anycompatiblemultirange, y anycompatible, z anycompatible) returns anycompatiblearray as $$
  select array[lower(x), upper(x), y, z]
$$ language sql;
select pr_f(multirange(int4range(42, 49)), 11, 2::smallint) as i;
select pr_f(multirange(int4range(42, 49)), 11, 4.5) as fail;
select pr_f(null, 1, 2);
drop function pr_f(anycompatiblemultirange, anycompatible, anycompatible);
create function pr_f(anycompatiblerange) returns anycompatiblemultirange as 'select multirange($1);' language sql;
select pr_f(int4range(1,10));
select pr_f(null);
drop function pr_f(anycompatiblerange);
create function pr_f(anycompatiblemultirange) returns anycompatiblerange as 'select range_merge($1);' language sql;
select pr_f(int4multirange(int4range(1,10), int4range(20,30)));
select pr_f(null);
drop function pr_f(anycompatiblemultirange);
create function pr_f(x anycompatiblerange, y anycompatiblearray) returns anycompatiblerange as 'select x' language sql;
select pr_f(int4range(42, 49), array[11]) as i, pr_f(float8range(4.5, 7.8), array[7]) as n;
drop function pr_f(anycompatiblerange, anycompatiblearray);
-- unknown defaults of polymorphic parameters
create function pr_d(a anyelement, b anyelement = null, flag bool = true) returns anyelement as $$
  select case when $3 then $1 else $2 end
$$ language sql;
select pr_d(a := 'a'::text, flag := true);
select pr_d(a := 'a'::text, flag := false);
select pr_d(a =>-1);
select pr_d(1);
drop function pr_d(anyelement, anyelement, bool);
select array_in('{1,2,3}','int4'::regtype,-1);
select * from array_in('{1,2,3}','int4'::regtype,-1);
select anyrange_in('[10,20)','int4range'::regtype,-1);
select textin('abc'), textout('abc'::text);
select array_larger(array[row(1,2),row(3,4)], array[row(5,6),row(7,8)]);
select array_smaller(array[row(1,2),row(3,4)], array[row(5,6),row(7,8)]);
