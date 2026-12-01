-- P1-20: arrays. Literals and errors, ARRAY[], subscripts and slices,
-- casts, ANY/ALL, operators and functions, array_agg, unnest, VARIADIC,
-- and int[]/text[]/numeric[] columns written by INSERT/UPDATE and read
-- back. Compared with stock statement by statement. `/* folded */`:
-- stock raises the error while folding constants, before RowDescription
-- (P1-25).

-- literals
select '{1,2,3}'::int[], '{1,NULL,3}'::int4[], '{}'::text[], '{{a,b},{c,d}}'::text[];
select '[0:2]={1,2,3}'::int[], '[2]={1,7}'::int[], '[-2147483648:-2147483647]={1,2}'::int[];
select '{"a b", "c\"d", null, "NULL", ""}'::text[], '{null,n\ull,"null"}'::text[];
select '{ ab\c , "ab\"c" }'::text[], '{ { "," } , { 3 } }'::text[];
select '{{},{}}'::text[], '{{{1,2,3,4},{2,3,4,5}},{{3,4,5,6},{4,5,6,7}}}'::text[];
select '{1.50,2,-0.0001}'::numeric[], '{t,f}'::bool[], '{1e3,-1.5}'::float8[];
select '{abc,de}'::char(3)[], '{abcdef}'::varchar(3)[], '{"a b"}'::name[];
-- malformed literals
select '{1,2'::int[];
select '{1,zed}'::int[];
select '{{1,{2}},{2,3}}'::text[];
select E'{{1,2},\\{2,3}}'::text[];
select '{"a"b}'::text[];
select '{a"b"}'::text[];
select '{"a""b"}'::text[];
select '{{"1 2" x},{3}}'::text[];
select '{{"1 2"} x,{3}}'::text[];
select '{}}'::text[];
select '{ }}'::text[];
select '}{'::text[];
select '{foo{}}'::text[];
select '{"foo"{}}'::text[];
select '{foo,,bar}'::text[];
select '{{1},{{2}}}'::text[];
select '{{{1}},{2}}'::text[];
select '{{},{{}}}'::text[];
select '{{{}},{}}'::text[];
select '{{1},{}}'::text[];
select '{{},{1}}'::text[];
select '[1:0]={}'::int[];
select '[2147483646:2147483647]={1,2}'::int[];
select '[1:-1]={}'::int[];
select '[2]={1}'::int[];
select '[1:]={1}'::int[];
select '[:1]={1}'::int[];
select '{{1,},{1},}'::text[];
select '{1,}'::text[];
select '[21474836488:21474836489]={1,2}'::int[];
select '[-2147483649:-2147483648]={1,2}'::int[];
select '{{{{{{{1}}}}}}}'::int[];
select pg_input_is_valid('{1,2,3}', 'integer[]'), pg_input_is_valid('{1,2', 'integer[]');
select * from pg_input_error_info('{1,zed}', 'integer[]');

-- ARRAY[]
select ARRAY[1,2,3], ARRAY['a','b'], ARRAY[1.5, 2], ARRAY[[1,2],[3,4]], ARRAY[1,NULL,3];
select ARRAY[[[[[['hello'],['world']]]]]], ARRAY[ARRAY['hello'],ARRAY['world']];
select array[]::int[], array[[1]]::text[], array[1, 2.5, '3'];
select array[];
select array[1, 'x'];
select array[array[1,2], array[3]] /* folded */;
select array[array[1,2], null] /* folded */;
select array[null::int[], null::int[]], array['{1}'::int[], '{}'] /* folded */;
select array[[[[[[[1]]]]]]] /* folded */;
select pg_typeof(array[1,2]), pg_typeof(array[[1.5]]), pg_typeof(array['a'::varchar]);
select array[]::oidvector;

-- subscripts and slices
select ('{1,2,3}'::int[])[2], ('{1,2,3}'::int[])[5], ('{{1,2},{3,4}}'::int[])[2][1];
select ('{1,2,3,4,5}'::int[])[2:3], ('{1,2,3,4,5}'::int[])[:2], ('{1,2,3,4,5}'::int[])[4:];
select ('{{1,2,3},{4,5,6},{7,8,9}}'::int[])[1:2][2];
select ('[0:2][0:2]={{1,2,3},{4,5,6},{7,8,9}}'::int[])[1:2][2];
select ('{}'::int[])[1][2][3][4][5][6][7];
select ('{{{1},{2},{3}},{{4},{5},{6}}}'::int[])[1][NULL][1];
select ('{{{1},{2},{3}},{{4},{5},{6}}}'::int[])[1][NULL:1][1];
select ('{1,2,3}'::int[])['2'], ('{1,2,3}'::int[])[1.7];
select ('{1,2,3}'::int[])['x'];
select ('{1,2,3}'::int[])[true];
select (now())[1];
select 1[1];
select (array[1,2])[*];
select ('1 2'::int2vector)[1], ('1 2'::int2vector)[0:1], '1 2'::oidvector;

-- casts
select ARRAY[1,2,3]::text[]::int[]::float8[], pg_typeof(ARRAY[1,2,3]::text[]::int[]::float8[]);
select ARRAY[['a','bc'],['def','hijk']]::text[]::varchar[], CAST(ARRAY[[[[[['a','bb','ccc']]]]]] as text[]);
select NULL::text[]::int[], array['abcdef']::varchar(3)[], array[1]::int2[]::numeric[]::text[];
select array['1','x']::int[];
select array[[1]]::text, '{1}'::text::int[], '{1,2}'::int[]::int2vector;

-- ANY / ALL
select 33 = any ('{1,2,3}'), 33 = any ('{1,2,33}'), 33 = all ('{1,2,33}'), 33 >= all ('{1,2,33}');
select null::int >= all ('{1,2,33}'), null::int >= all ('{}'), null::int >= any ('{}');
select 33.4 = any (array[1,2,3]), 33.4 > all (array[1,2,3]);
select 33 * any ('{1,2,3}');
select 33 * any (44);
select 33 = any (null::int[]), null::int = any ('{1,2,3}'), 33 = any ('{1,null,3}'), 33 = any ('{1,null,33}');
select 33 = all (null::int[]), null::int = all ('{1,2,3}'), 33 = all ('{1,null,3}'), 33 = all ('{33,null,33}');
select 'foo' like any (array['%a', '%o']), 'foo' like all (array['f%', '%b']), 'foo' not like any (array['%a', '%b']);
select 1 = any(array[[1,2],[3,4]]), array[1,2] = any(array[array[1,2]]);

-- operators
select '{1,2}'::int[] = '{1,2}', '{1,2}'::int[] < '{1,3}', '{1,2}'::int[] <> '{1,2,3}', '{1}'::int[] >= '{1}';
select '{1,2}'::int[] @> '{1}', '{1,2}'::int[] && '{3}', '{1}'::int[] <@ '{1,2}', '{NULL}'::int[] <@ '{NULL}';
select NOT ARRAY[1.1,1.2,1.3] = ARRAY[1.1,1.2,1.3], array['a'::text] = array['a'::name];
select ARRAY[1,2] || 3, 0 || ARRAY[1,2], ARRAY[1,2] || ARRAY[3,4], ARRAY[[1,2],[3,4]] || ARRAY[5,6];
select ARRAY[[['hello','world']]] || ARRAY[[['happy','birthday']]], ARRAY[0,0] || ARRAY[1,1] || ARRAY[2,2];
select 0 || ARRAY[1,2] || 3, ARRAY[1.1] || ARRAY[2,3,4], array['a'] || 'b';
select array[1] || 'x';
select greatest(array[1,2], array[1,3]), least('{1}'::int[], '{0,9}'), nullif(array[1], array[1]);
select hash_array('{1,2,3}'::int[]), hash_array('{a,NULL}'::text[]), btarraycmp('{1}'::int[], '{1,2}');

-- functions
select array_append(array[42], 6), array_prepend(6, array[42]), array_append(null::int[], 1);
select array_append(array[1], 2.5), array_cat(array[1], array[1.5]);
select array_cat(ARRAY[1,2], ARRAY[3,4]), array_cat(ARRAY[1,2], ARRAY[[3,4],[5,6]]), array_cat(ARRAY[[3,4],[5,6]], ARRAY[1,2]);
select array_cat('{1}'::int[], '{{1}}'::int[][]), array_cat('{{1,2}}'::int[], '{{1}}') /* folded */;
select array_append('{{1}}'::int[], 2) /* folded */;
select array_append(array['a'], 1);
select array_ndims('{{1}}'::int[]), array_dims('[3:4][1:1]={{1},{2}}'::int[]), array_ndims('{}'::int[]);
select array_length(array[[1,2,3], [4,5,6]], 2), array_length(array[1], 3), array_lower('[3:4]={1,2}'::int[], 1), array_upper('[3:4]={1,2}'::int[], 1);
select cardinality(NULL::int[]), cardinality('{}'::int[]), cardinality('{{1,2},{3,4},{5,6}}'::int[]);
select array_position(ARRAY[5,3,4,2,1], 4), array_position(ARRAY['sun','mon',NULL], NULL), array_position(array[1,2,3,2], 2, 3);
select array_position(ARRAY[[1,2],[3,4]], 3) /* folded */;
select array_position(array[1], 1, null) /* folded */;
select array_positions(ARRAY[1,2,3,4,1,2,3,4], 4), array_positions(ARRAY[1,NULL,NULL], NULL), array_positions(NULL, 10);
select array_remove(array[1,2,2,3], 2), array_remove(array[1,NULL,NULL,3], NULL), array_remove(array['X','X'], 'X') = '{}';
select array_remove('{{1,2,2},{1,4,3}}', 2) /* folded */;
select array_replace(array[1,2,5,4],5,3), array_replace(array[1,2,NULL,4,NULL],NULL,5), array_replace(array[1,NULL,3],NULL,NULL);
select array_to_string(array[1,2,3,4,NULL,6], ','), array_to_string(array[1,2,3,4,NULL,6], ',', '*'), array_to_string(array[1], NULL);
select string_to_array('1|2|3|', '|'), string_to_array('1||2|3||', '||'), string_to_array('abc', ''), string_to_array('abc', NULL);
select string_to_array('', '|'), string_to_array('1,2,3,4,*,6', ',', '*'), string_to_array(NULL, '|') IS NULL;
select array_fill(7, array[3,3], array[2,2]), array_fill('juhu'::text, array[3,3]), array_fill(null::int, array[2]);
select a, a = '{}' as is_eq, array_dims(a) from (select array_fill(42, array[0]) as a) ss;
select array_fill(1, null, array[2,2]) /* folded */;
select array_fill(1, array[2,2], '{}') /* folded */;
select array_fill(1, array[3,3], array[1,1,1]) /* folded */;
select array_fill(1, array[1,2,null]) /* folded */;
select array_fill(1, array[[1,2],[3,4]]) /* folded */;
select trim_array('{1,2,3,4,5,6}'::bigint[], 2), trim_array('[10:16]={1,2,3,4,5,6,7}'::int[], 2);
select trim_array(ARRAY[1, 2, 3], 10) /* folded */;
select array_reverse('{{1,2},{3,4},{5,6},{7,8}}'::int[]), array_reverse('{1,2,3,NULL,4,5,6}'::int[]);
select array_sort('{1,3,5,2,4,6}'::int[]), array_sort('{1.1,3.3,null,2.2}'::float8[], true), array_sort('{b,a,null}'::text[], false, true);
select array_sort(ARRAY[[2,4],[2,1],[6,5]]), array_sort('[10:12][20:21]={{1,2},{10,20},{3,4}}'::int[]);
select array_dims(array_shuffle('[-1:2][2:3]={{1,2},{3,NULL},{5,6},{7,8}}'::int[])), array_sample('{1,2,3,4,5,6}'::int[], 3) <@ '{1,2,3,4,5,6}';
select array_sample('{1,2,3}'::int[], 7);
select generate_subscripts('{4,5,6}'::int[], 1), generate_subscripts('[0:1]={1,2}'::int[], 1, true);
select array_length(1, 1);
select array_fill(1.5, array[2]), array_fill('x', array[2]);
select unnest(1);

-- unnest and array_agg
select unnest(array[1,2,3]), unnest(array[1,2,3,null,4]::text[]);
select * from unnest(array[1,2,3]);
select * from unnest(array[1,2,3], array['a','b']) as u(x, y);
select * from unnest(array[1,2], array['a','b']) with ordinality;
select * from unnest(array[1,2], array['a','b']) as u(x int, y text);
select u from unnest('{{1,2},{3,4}}'::int[]) u;
select abs(unnest(array[1,2,null,-3])), unnest('11 22 33'::int2vector);
select array_agg(x order by x desc) from (values (3),(1),(2)) v(x);
select array_agg(x), array_agg(x) filter (where x > 2) from (values (3),(null),(2)) v(x);
select array_agg(x) from (values (1)) v(x) where false;
select g, array_agg(x) from (values (1,'a'),(1,'b'),(2,'c')) v(g,x) group by g order by g;
select array_agg(ar) from (values ('{1,2}'::int[]), ('{3,4}'::int[])) v(ar);
select array_agg(distinct ar order by ar desc) from (select array[i / 2] from generate_series(1,10) a(i)) b(ar);
select array_agg(ar) from (select array_agg(array[i, i+1, i-1]) from generate_series(1,2) a(i)) b(ar);
select array_agg(array[i, nullif(i, 3), i+1]) from generate_series(1,4) g(i);
select array_agg('{}'::int[]) from generate_series(1,2);
select array_agg(null::int[]) from generate_series(1,2);
select array_agg(ar) from (values ('{1,2}'::int[]), ('{3}'::int[])) v(ar);
select max(a), min(a) from (values ('{1,2}'::int[]), ('{3}'::int[]), ('{1,2,3}')) v(a);
select a from (values ('{3}'::int[]), ('{1,2}'::int[]), ('{}'), (null), ('{1,null}')) v(a) order by a;
select a, count(*) from (values ('{3}'::int[]), ('{3}'::int[]), ('{1}')) v(a) group by a order by 1;

-- VARIADIC
select concat(variadic array['a','b',null,'c']), concat(variadic null::text[]), concat_ws('-', variadic array[1,2,3]);
select format('%s and %s', variadic array['x','y']), num_nulls(variadic array[1,null,null]), num_nulls(variadic null::int[]);
select concat(variadic 1);

-- tables
create table arr (id int, i int[], t text[], n numeric[]);
insert into arr values (1, '{1,2,3}', '{a,b}', '{1.5,-2}');
insert into arr values (2, array[[1,2],[3,4]], array['x y', null, ''], array[0.001, null]);
insert into arr values (3, '[0:1]={7,8}', '{}', '{}'), (4, null, null, null);
insert into arr (id, i[2:3], t[1]) values (5, '{20,30}', 'one');
insert into arr (id, i[1], i[3]) values (6, 10, 30);
insert into arr (id, i[1]) values (7, now());
insert into arr (id, i[1]) values (7, default);
insert into arr (id, i, i[1]) values (7, '{1}', 1);
select * from arr order by id;
select id, i[1], t[2], n[1:1], i[1:1][2] from arr order by id;
update arr set i[1] = 100, t[3] = 'three' where id = 1 returning *;
update arr set i[4] = 4, i[0] = 0 where id = 1 returning i;
update arr set i[1:1][1:2] = '{{10,20}}' where id = 2 returning i;
update arr set i[1] = 1 where id = 2;
update arr set i[5] = 5, n = n || 9.5::numeric where id = 3 returning i, n;
update arr set i[2] = 2, t[1:2] = '{p,q}' where id = 4 returning i, t;
update arr set i[NULL] = 1 where id = 1;
update arr set i[1:NULL] = '{1}' where id = 1;
update arr set i[:] = '{1}' where id = 4;
update arr set t[1] = 1 where id = 1;
update arr set t = array_append(t, 'z'), n = array_prepend(0, n) where id <= 2;
select * from arr order by id;
select id from arr where 2 = any(i) or 'z' = all(t) order by id;
select id, cardinality(i), array_ndims(i), array_to_string(t, ',', '?') from arr order by id;
select array_agg(id order by id), array_agg(i order by id) from arr where id in (1, 3);
delete from arr where i @> '{30}' returning id;
select * from arr order by id;
create type unct as (a int, b text);
select * from unnest(array[row(1,'x')::unct, row(2,'y')::unct, null]);
select unnest(array[row(1,'x')::unct, row(2,'y')::unct]);
select * from unnest(array[row(1,'x')::unct]) with ordinality;
select (unnest(array[row(1,'x')::unct])).b;
drop type unct;
