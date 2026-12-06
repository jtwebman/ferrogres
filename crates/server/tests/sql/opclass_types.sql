-- P1-128: btree and hash operator classes of record, range, enum and array
-- types: indexes, ORDER BY, comparisons, partitioning.
create type rt as (a int, b text);
create type col as enum ('red', 'green', 'blue');
alter type col add value 'amber' before 'red';
alter type col add value 'pink' after 'green';

create table t (id int, r rt, g int4range, c col, ia int[], ra rt[], ca col[], ta text[]);
insert into t values
 (1, row(3, 'c'), '[5,9)', 'blue', '{3,1}', array[row(1, 'x')::rt], '{blue,red}', '{b,a}'),
 (2, row(1, 'z'), '[1,3)', 'red', '{1}', array[row(1, 'a')::rt, row(2, null)::rt], '{amber}', '{a}'),
 (3, row(1, 'a'), '(,4]', 'amber', '{1,2}', array[]::rt[], '{pink,green}', '{}'),
 (4, row(2, null), 'empty', 'pink', '{}', array[row(0, 'q')::rt], '{green}', '{a,b}'),
 (5, null, null, null, null, null, null, null),
 (6, row(1, null), '[1,3]', 'green', '{1,null}', array[null::rt], '{red,red}', '{a,null}'),
 (7, row(null, 'a'), '[7,)', 'amber', '{2}', array[row(1, 'x')::rt], '{blue}', '{b}');
create index t_r on t (r);
create index t_g on t (g);
create index t_c on t (c);
create index t_ia on t (ia);
create index t_ra on t (ra);
create index t_ca on t (ca);
create index t_ri on t (r record_image_ops);
create index t_rd on t (r desc nulls first, c desc);

select id from t order by r, id;
select id from t order by g, id;
select id from t order by c, id;
select id from t order by ia, id;
select id from t order by ra, id;
select id from t order by ca, id;
select id from t order by c desc, id;

set enable_seqscan = off;
set enable_bitmapscan = off;
select id from t where r = row(1, 'a')::rt order by id;
select id from t where r < row(2, 'a')::rt order by r, id;
select id from t where r >= row(1, 'z')::rt order by r, id;
select id from t where g = '[1,3)' order by id;
select id from t where g > '[1,3)' order by g, id;
select id from t where c = 'amber' order by id;
select id from t where c > 'red' order by c, id;
select id from t where c <= 'green' order by c, id;
select id from t where c in ('pink', 'blue') order by c, id;
select id from t where ia = '{1,2}' order by id;
select id from t where ia > '{1}' order by ia, id;
select id from t where ra = array[row(1, 'x')::rt] order by id;
select id from t where ca < '{green}' order by ca, id;
select id from t where ca = '{red,red}' order by id;
reset enable_seqscan;
reset enable_bitmapscan;

-- comparison operators
select row(1, 'a')::rt < row(1, 'b')::rt, row(1, null)::rt = row(1, null)::rt,
  row(1, null)::rt < row(1, 1)::rt;
select row(1, 'a')::rt *< row(1, 'b')::rt, row(1, 'a')::rt *= row(1, 'a')::rt;
select '{blue,red}'::col[] < '{red}', '{red}'::col[] = '{red}', 'amber'::col < 'red';
select array[row(1, 'a')::rt] < array[row(1, 'b')::rt], array[row(1, 'a')::rt] = array[row(1, 'a')::rt];
select array_position(array['red', 'amber']::col[], 'amber');
select array_position(array[row(1, 1), row(2, 2)], row(2, 2));
select array_positions(array[row(1, 1), row(1, 1)], row(1, 1));
select array_position(array['[1,3)', '[2,4)']::int4range[], '[2,4)');
select array_remove(array['red', 'amber', 'red']::col[], 'red');
select array_replace(array['red', 'amber']::col[], 'red', 'blue');
select array_sort(array['red', 'amber', 'blue', 'pink']::col[]);
select array_sort(array['[3,4)', '[1,2)', 'empty']::int4range[]);
select array_sort(array[row(2, 'a'), row(1, 'b')]);
select '{"(0,1)","(0,2)"}'::tid[] = '{"(0,1)","(0,2)"}'::tid[], '{"(0,1)"}'::tid[] < '{"(0,2)"}'::tid[];
select array_position('{"(0,1)","(0,2)"}'::tid[], '(0,2)'::tid);
select max(c), min(c) from t;
select distinct c from t order by c;
select c, count(*) from t group by c order by c;
select count(*) from t a join t b on a.c = b.c;
select count(*) from t a join t b on a.r = b.r;
select count(*) from t a join t b on a.g = b.g;

-- errors
select r < row(1, 2, 3) from t where id = 1;
select row(1, 'a') < row(1, 2);
select array_position(array['(1,1)'::point], '(1,1)'::point);

-- unique and primary key on such types
create table u (c col, g int4range, r rt, primary key (c, g, r));
insert into u values ('red', '[1,2)', row(1, 'a')), ('red', '[1,2)', row(1, 'b')), ('amber', '[1,2)', row(1, 'a'));
insert into u values ('red', '[1,2)', row(1, 'a'));
select * from u order by c, g, r;

-- partitioning
create table pl (c col, v int) partition by list (c);
create table pl1 partition of pl for values in ('amber', 'pink');
create table pl2 partition of pl for values in ('red');
create table pl3 partition of pl default;
insert into pl values ('amber', 1), ('red', 2), ('blue', 3), ('pink', 4), ('green', 5);
select tableoid::regclass, * from pl order by v;
select * from pl where c = 'red';
select * from pl where c in ('amber', 'blue') order by v;
explain (costs off) select * from pl where c = 'red';

create table pr (c col, v int) partition by range (c);
create table pr1 partition of pr for values from ('amber') to ('green');
create table pr2 partition of pr for values from ('green') to (maxvalue);
create table pr3 partition of pr for values from (minvalue) to ('amber');
insert into pr values ('amber', 1), ('red', 2), ('blue', 3), ('pink', 4), ('green', 5);
select tableoid::regclass, * from pr order by v;
select * from pr where c >= 'pink' order by v;
explain (costs off) select * from pr where c < 'green';

create table prr (g int4range, v int) partition by range (g);
create table prr1 partition of prr for values from ('[1,5)') to ('[10,20)');
create table prr2 partition of prr for values from ('[10,20)') to ('[30,40)');
insert into prr values ('[1,3)', 1), ('[7,9)', 2), ('[10,20)', 3), ('[11,12)', 4);
select tableoid::regclass, * from prr order by v;
insert into prr values ('[50,60)', 5);

create table prec (r rt, v int) partition by list (r);
create table prec1 partition of prec for values in (row(1, 'a'), row(2, 'b'));
create table prec2 partition of prec default;
insert into prec values (row(1, 'a'), 1), (row(2, 'b'), 2), (row(3, 'c'), 3);
select tableoid::regclass, * from prec order by v;
select * from prec where r = row(2, 'b')::rt;

create table pa (a text[], v int) partition by list (a);
create table pa1 partition of pa for values in ('{a,b}');
create table pa2 partition of pa for values in ('{}', '{c}');
insert into pa values ('{a,b}', 1), ('{}', 2), ('{c}', 3);
select tableoid::regclass, * from pa order by v;

create table ph (a text[], v int) partition by hash (a);
create table ph0 partition of ph for values with (modulus 2, remainder 0);
create table ph1 partition of ph for values with (modulus 2, remainder 1);
insert into ph values ('{a,b}', 1), ('{}', 2), ('{c}', 3), (null, 4), ('{x,null}', 5);
select tableoid::regclass, * from ph order by v;
select * from ph where a = '{c}';

create table pe (c col, v int) partition by hash (c);
create table pe0 partition of pe for values with (modulus 2, remainder 0);
create table pe1 partition of pe for values with (modulus 2, remainder 1);
insert into pe values ('amber', 1), ('red', 2), ('blue', 3), ('pink', 4), ('green', 5);
-- (enum OIDs differ between servers, so which partition differs too)
select count(*) from pe;
select count(*) from pe where c = 'amber';
select count(*) from pe where c = 'pink';
select (select count(*) from pe0) + (select count(*) from pe1);

create table prh (r rt, v int) partition by hash (r);
create table prh0 partition of prh for values with (modulus 2, remainder 0);
create table prh1 partition of prh for values with (modulus 2, remainder 1);
insert into prh values (row(1, 'a'), 1), (row(2, 'b'), 2), (row(3, null), 3);
select tableoid::regclass, * from prh order by v;

-- multiranges and user-defined range types
create table tm (id int, m int4multirange);
insert into tm values (1, '{[5,7)}'), (2, '{[1,3),[8,9)}'), (3, '{}'), (4, '{[1,3)}');
create index tm_m on tm (m);
select id from tm order by m, id;
select id from tm where m > '{[1,3)}' order by m, id;
create type myrange as range (subtype = float8);
create table tu (id int, r myrange);
insert into tu values (1, '[1.5,3)'), (2, '[0.5,9)'), (3, 'empty'), (4, '[1.5,2)');
create index tu_r on tu (r);
select id from tu order by r, id;
select id from tu where r >= '[1.5,2)' order by r, id;
select array_sort(array['[3.5,4)', '[1,2)']::myrange[]);

-- P1-309: a btree opclass whose comparison is a user SQL function (reversed
-- order): build, insert, unique check, index scans.
create function rev_cmp(int4, int4) returns int language sql as
$$ select case when $1 < $2 then 1 when $1 > $2 then -1 else 0 end $$;
create operator class int4_rev_ops for type int4 using btree as
  operator 1 > (int4, int4), operator 2 >= (int4, int4),
  operator 3 = (int4, int4), operator 4 <= (int4, int4),
  operator 5 < (int4, int4), function 1 rev_cmp(int4, int4);
create table rv (i int4);
insert into rv select generate_series(1, 50);
create unique index rv_i on rv (i int4_rev_ops);
insert into rv values (60), (0);
insert into rv values (7);
set enable_seqscan = off;
set enable_bitmapscan = off;
explain (costs off) select i from rv where i > 45;
select i from rv where i > 45;
select i from rv where i between 3 and 6;
select i from rv order by i desc limit 3;
reset enable_seqscan;
reset enable_bitmapscan;
