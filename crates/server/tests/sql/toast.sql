-- TOAST writes (P2-6): big values compressed and stored out of line,
-- rewritten and deleted, and a view whose rule is too big for a page.
create table big (id int, a text, b text);
insert into big values (1, repeat('abcdefghij', 1000), 'one');
insert into big values (2, repeat('0123456789', 5000), 'two');
insert into big values (3, repeat('xy', 1100), repeat('q', 300));
insert into big select g, md5(g::text) || repeat(md5((g * 7)::text), 400), 'many' from generate_series(10, 40) g;
select id, length(a), left(a, 12), right(a, 12), b from big where id < 4 order by id;
select count(*), sum(length(a)) from big;
select id, md5(a) from big where id in (1, 2, 10, 25) order by id;
update big set a = repeat('z', 20000) where id = 1;
update big set b = 'changed' where id = 2;
select id, length(a), left(a, 4), b from big where id < 4 order by id;
delete from big where id between 10 and 30;
select count(*), sum(length(a)) from big;
create table st (id int, a text storage external, b text storage main compression lz4, c text compression pglz);
insert into st values (50, repeat('e', 9000), repeat('m', 10000), repeat('abcd', 3000));
insert into st values (51, 'small', 'small', repeat('xyzzy', 5000));
select id, length(a), length(b), length(c), left(c, 8) from st order by id;
update st set c = repeat('k', 4000) where id = 51;
select id, length(c) from st order by id;
delete from st where id = 50;
select count(*) from st;
drop table st;
-- the stored form (P1-191): pg_column_compression / pg_column_size /
-- pg_column_toast_chunk_id per storage, inline, compressed and external
create table sf (id int, p text, e text, m text, x text compression pglz, l text compression lz4);
alter table sf alter p set storage plain, alter e set storage external, alter m set storage main;
insert into sf values (1, 'tiny', 'tiny', 'tiny', 'tiny', 'tiny');
insert into sf values (2, repeat('p', 3000), repeat('e', 3000), null, repeat('x', 1500), repeat('l', 1500));
insert into sf values (3, null, null, repeat('m', 6000), repeat('x', 6000), repeat('l', 6000));
insert into sf select 4, null, repeat('e', 30000), repeat('m', 30000), string_agg(md5(g::text), ''), repeat('l', 300000) from generate_series(1, 300) g;
insert into sf select 5, null, null, null, repeat('x', 300000), string_agg(md5(g::text), '') from generate_series(1, 300) g;
select id, pg_column_compression(p) p, pg_column_compression(e) e, pg_column_compression(m) m, pg_column_compression(x) x, pg_column_compression(l) l from sf order by id;
select id, pg_column_size(p) p, pg_column_size(e) e, pg_column_size(m) m, pg_column_size(x) x, pg_column_size(l) l from sf order by id;
select id, pg_column_toast_chunk_id(e) is not null e, pg_column_toast_chunk_id(m) is not null m, pg_column_toast_chunk_id(x) is not null x from sf order by id;
select pg_column_size(x || '') s, pg_column_compression(x || '') c1, pg_column_compression(coalesce(x, '')) c2, pg_column_size(coalesce(x, '')) s2 from sf where id = 3;
select id, pg_column_compression(m) from (select id, m from sf order by id offset 0) s where m is not null order by id;
drop table sf;
delete from big;
select count(*) from big;
create table wide (x1 int, x2 int, x3 int, x4 int, x5 int, x6 int, x7 int, x8 int, x9 int, x10 int, x11 int, x12 int, x13 int, x14 int, x15 int, x16 int, x17 int, x18 int, x19 int, x20 int, x21 int, x22 int, x23 int, x24 int, x25 int, x26 int, x27 int, x28 int, x29 int, x30 int);
create view bigv as select x1 + 1 as c1, x2 + 1 as c2, x3 + 1 as c3, x4 + 1 as c4, x5 + 1 as c5, x6 + 1 as c6, x7 + 1 as c7, x8 + 1 as c8, x9 + 1 as c9, x10 + 1 as c10, x11 + 1 as c11, x12 + 1 as c12, x13 + 1 as c13, x14 + 1 as c14, x15 + 1 as c15, x16 + 1 as c16, x17 + 1 as c17, x18 + 1 as c18, x19 + 1 as c19, x20 + 1 as c20, x21 + 1 as c21, x22 + 1 as c22, x23 + 1 as c23, x24 + 1 as c24, x25 + 1 as c25, x26 + 1 as c26, x27 + 1 as c27, x28 + 1 as c28, x29 + 1 as c29, x30 + 1 as c30 from wide union all select x1 + 2 as c1, x2 + 2 as c2, x3 + 2 as c3, x4 + 2 as c4, x5 + 2 as c5, x6 + 2 as c6, x7 + 2 as c7, x8 + 2 as c8, x9 + 2 as c9, x10 + 2 as c10, x11 + 2 as c11, x12 + 2 as c12, x13 + 2 as c13, x14 + 2 as c14, x15 + 2 as c15, x16 + 2 as c16, x17 + 2 as c17, x18 + 2 as c18, x19 + 2 as c19, x20 + 2 as c20, x21 + 2 as c21, x22 + 2 as c22, x23 + 2 as c23, x24 + 2 as c24, x25 + 2 as c25, x26 + 2 as c26, x27 + 2 as c27, x28 + 2 as c28, x29 + 2 as c29, x30 + 2 as c30 from wide union all select x1 + 3 as c1, x2 + 3 as c2, x3 + 3 as c3, x4 + 3 as c4, x5 + 3 as c5, x6 + 3 as c6, x7 + 3 as c7, x8 + 3 as c8, x9 + 3 as c9, x10 + 3 as c10, x11 + 3 as c11, x12 + 3 as c12, x13 + 3 as c13, x14 + 3 as c14, x15 + 3 as c15, x16 + 3 as c16, x17 + 3 as c17, x18 + 3 as c18, x19 + 3 as c19, x20 + 3 as c20, x21 + 3 as c21, x22 + 3 as c22, x23 + 3 as c23, x24 + 3 as c24, x25 + 3 as c25, x26 + 3 as c26, x27 + 3 as c27, x28 + 3 as c28, x29 + 3 as c29, x30 + 3 as c30 from wide;
select length(pg_get_viewdef('bigv'::regclass)) > 8000;
insert into wide values (1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30);
select c1, c30 from bigv order by 1;
drop view bigv;
drop table wide;
drop table big;
