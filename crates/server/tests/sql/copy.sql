-- COPY (P1-40, P1-64): text/csv/binary/json FROM/TO, options, errors with CONTEXT,
-- FREEZE, ENCODING, partitions. Runs in both protocols. Left out: views.
create table t (a int, b text, c float8 default 1.5);
copy t (a,b) from stdin;
1	foo
2	\N
3	ba\tr
\.
copy t to stdout;
copy t to stdout csv header;
copy t from stdin;
x	y	1
\.
copy t from stdin;
1	2
\.
copy t from stdin;
1	2	3	4
\.
copy t from stdin csv;
7,"he said ""hi""
there",4
\.
copy t (a) from stdin with (on_error ignore, log_verbosity verbose);
10
zz
11
\.
copy t from stdin with (delimiter '|', null 'NULL', default 'DEF');
12|NULL|DEF
\.
copy t from stdin csv header match;
a,b,c
13,x,3
\.
copy t from stdin csv header match;
a,b
13,x
\.
copy t from stdin where a > 100;
5	x	1
500	y	2
\.
copy t from stdin with (format csv, force_null (b), force_not_null (b));
1,"",2
\.
select * from t order by a, b;
copy t from '/nonexistent/x';
copy t from stdin with (format foo);
copy t from stdin with (delimiter 'ab');
copy t to stdout with (header 2);
copy nosuch from stdin;
copy t (zz) from stdin;
copy t (a, a) from stdin;
copy (select 1 as x, 'a,b' as y) to stdout csv;
copy (select 1 as x, 'a,b' as y) to stdout csv header;
copy (insert into t values (99,'ins',1) returning a, b) to stdout;
copy t from stdin;
1	2	3
\N
\.
create table n (a int not null, c int);
copy n from stdin;
\N	1
\.
copy n from stdin;
1	x
\.
copy n from stdin;
z	x
\.
copy n (a) from stdin;
1
2
\.
select * from n;
copy n to '/tmp/ferrogres_copy_test.out';
truncate n;
copy n from '/tmp/ferrogres_copy_test.out';
select * from n;
copy n to program 'cat';
copy n (a,c) to stdout with (format csv, header, delimiter ';', null 'N/A');
copy n from stdin with (on_error set_null, log_verbosity verbose);
\N	1
5	zz
\.
copy n from stdin with (on_error ignore, reject_limit 1);
1	a
2	b
\.
copy n from stdin with (on_error ignore, reject_limit 1);
1	a
\.
select * from n;
copy n from stdin;
1	2
\.
copy n from stdin;
1	2
abc\.
\.
copy n from stdin csv;
1,2
"3,4
\.
copy n from stdin;
1	2
3	4\
\.
copy n from stdin;
1\t2	3
\.
copy n from program 'echo 41; echo 42' ;
copy n(a) from program 'echo 41; echo 42; exit 3' ;
select * from n order by 1;
copy n from stdin with (header 2);
a	c
skip
8	8
\.
copy n to stdout (header 1);
copy n to '/tmp';
copy n from '/tmp';
copy n to 'rel.txt';
-- BINARY
create table bn (a int, t text, f float8, ts timestamptz, arr int[], n numeric, bo bool, d date, u uuid, b bytea);
insert into bn values (1, 'one', 1.5, '2020-01-02 03:04:05+00', '{1,2,NULL}', 12.50, true, '2020-03-04', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '\xdeadbeef');
insert into bn values (null, null, null, null, null, null, null, null, null, null);
copy bn to stdout (format binary);
copy bn to stdout binary;
copy (select 1, 'x') to stdout (format binary);
copy (select 1 where false) to stdout (format binary);
copy bn to '/tmp/ferrogres_copy_bin.out' (format binary);
create table bn2 (like bn);
copy bn2 from '/tmp/ferrogres_copy_bin.out' (format binary);
select * from bn2 order by a;
copy bn2 (a, t) from '/tmp/ferrogres_copy_bin.out' (format binary);
copy bn2 from stdin (format binary);
\.
copy bn from stdin (format binary, delimiter ',');
\.
copy bn from stdin (format binary, header);
\.
copy bn from stdin (format binary, on_error ignore);
\.
create table bn3 (a int);
copy bn3 from program 'printf x' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\001\0\0\0\0\0\0"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\002\0\0\0\0\0\0"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\005"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\010\0\0\0\0"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\377\377x"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\002"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001\0\0\0\004\0\0\0\007\377\377"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001\377\377\377\375"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001\0\0\0\005\0\0\0\007\0\377\377"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001\0\0\0\004\0\0\0\007\377\377"' (format binary);
copy bn3 from program 'printf "PGCOPY\n\377\r\n\0\0\0\0\0\0\0\0\0\001\0\0\0\004\0\0\0\007"' (format binary);
select * from bn3;
-- streaming COPY TO: rows before the error are sent
copy (select 10 / (x - 3) from generate_series(1, 5) x) to stdout;
-- FREEZE
create table vt (a text);
begin;
create table vt2 (a text);
copy vt2 from stdin csv freeze;
a
b
\.
select * from vt2;
commit;
copy vt from stdin csv freeze;
a
\.
begin;
truncate vt;
copy vt from stdin csv freeze;
x
y
\.
select * from vt;
commit;
begin;
truncate vt;
savepoint s1;
copy vt from stdin csv freeze;
m
\.
commit;
begin;
insert into vt values ('z');
savepoint s1;
truncate vt;
rollback to savepoint s1;
copy vt from stdin csv freeze;
d3
\.
commit;
begin;
savepoint s1;
create table vt3 (a text);
release savepoint s1;
copy vt3 from stdin csv freeze;
r
\.
select * from vt3;
commit;
create table vp (a int) partition by range (a);
create table vp1 partition of vp for values from (0) to (10);
begin;
truncate vp1;
copy vp1 from stdin freeze;
1
\.
copy vp from stdin freeze;
1
\.
commit;
select * from vp;
copy vp from stdin;
2
\.
copy vp to stdout;
select * from vp1;
copy vp1 to stdout;
-- ENCODING
create table en (a text);
copy en from program 'printf "caf\351\n"' (encoding 'latin1');
copy en from program 'printf "caf\303\251\n"' (encoding 'utf8');
copy en from program 'printf "\344\n"' (encoding 'iso-8859-1');
copy en from stdin (encoding 'nonesuch');
\.
copy en from stdin (encoding 'latin1', encoding 'utf8');
\.
select a, length(a) from en order by 1;
copy en to program 'od -c' (encoding 'latin1');
copy en to stdout (encoding 'utf8');
copy en to program 'od -c' (encoding 'sql_ascii');
copy (select 'a' || chr(8364)) to program 'od -c' (encoding 'latin1');
-- partitioned targets, defaults, constraints, triggers
create table pp (a int, b text default 'dflt', c int check (c > 0)) partition by list (a);
create table pp1 partition of pp for values in (1);
create table pp2 partition of pp for values in (2, 3);
create table pp3 (like pp);
alter table pp attach partition pp3 default;
copy pp (a, c) from stdin;
1	5
2	6
3	7
9	8
\.
copy pp from stdin;
1	x	0
\.
copy pp from stdin;
\N	x	1
\.
select tableoid::regclass, * from pp order by a;
copy pp to stdout;
copy pp1 from stdin;
2	x	1
\.
create function pp_trig() returns trigger language plpgsql as $$ begin new.b := 'trig'; return new; end $$;
create trigger pp_t before insert on pp2 for each row execute function pp_trig();
copy pp from stdin;
3	y	4
1	z	4
\.
select tableoid::regclass, * from pp order by a, b;
copy (select * from pp where a = 3) to stdout (format binary);
-- JSON output of arrays, composites, timestamps
create type jc as (x int, y text);
create table js (a int[], b jc, c timestamptz, d timestamp, e date, f numeric, g bool, h jsonb, i text[], j interval, k float8, l bytea);
insert into js values ('{1,2,NULL}', '(1,"a b")', '2020-01-02 03:04:05+00', '2020-01-02 03:04:05', '2020-01-02', 1.50, true, '{"a": [1, 2]}', '{"x y","z\"q"}', '1 day', 'NaN', '\xdead');
insert into js values (null, null, null, null, null, null, null, null, null, null, 1.5e300, null);
copy js to stdout (format json);
copy js to stdout (format json, force_array);
copy (select row(1, 'x')::jc as r, array[row(1,'y')::jc] as ra, now() > now() - interval '1 day' as t) to stdout (format json);
