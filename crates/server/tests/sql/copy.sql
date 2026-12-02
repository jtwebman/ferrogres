-- COPY (P1-40): text/csv FROM/TO, options, errors with CONTEXT. Simple protocol only
-- (COPY in the extended protocol is not supported). Left out: BINARY, FREEZE, views.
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
copy bn from stdin (format binary, delimiter ',');
copy bn from stdin (format binary, header);
copy bn from stdin (format binary, on_error ignore);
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
