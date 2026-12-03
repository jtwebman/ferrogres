-- P1-135: index conditions from pattern matches (like_support.c
-- match_pattern_prefix): LIKE / regex / starts_with / ^@ on btree,
-- text_pattern_ops and SP-GiST text indexes.
create table lk (id int4, t text, b bpchar(8), n name, y bytea) with (autovacuum_enabled = off);
insert into lk select g, md5(g::text), left(md5(g::text), 8), md5(g::text), decode(md5(g::text), 'hex')
  from generate_series(1, 3000) g;
create index lk_t on lk (t);
create index lk_tp on lk (t text_pattern_ops);
create index lk_b on lk (b);
create index lk_n on lk (n);
create index lk_y on lk (y);
set enable_seqscan = off;
explain (costs off) select id from lk where t like 'abc%';
select id from lk where t like 'abc%' order by id;
explain (costs off) select id from lk where t like 'abc%' and id > 10;
explain (costs off) select id from lk where t like 'c4ca4238a0b923820dcc509a6f75849b';
select id from lk where t like 'c4ca4238a0b923820dcc509a6f75849b';
explain (costs off) select id from lk where t like '%abc';
explain (costs off) select id from lk where t ilike '12a%';
explain (costs off) select id from lk where t ~ '^ab+c';
select count(*) from lk where t ~ '^ab+c';
explain (costs off) select id from lk where t ~ '^abc$';
explain (costs off) select id from lk where starts_with(t, 'ab');
select count(*) from lk where starts_with(t, 'ab');
explain (costs off) select id from lk where t ^@ 'ab';
explain (costs off) select id from lk where b like 'ab%';
select count(*) from lk where b like 'ab%';
explain (costs off) select id from lk where n like 'ab%';
select count(*) from lk where n like 'ab%';
explain (costs off) select id from lk where y like '\x41%'::bytea;
explain (costs off) select id from lk where t like 'ab\%%';
explain (costs off) select id from lk where t like 'a~%';
set enable_indexscan = off;
explain (costs off) select id from lk where t like 'abc%';
select count(*) from lk where t like 'abc%';
reset enable_indexscan;
drop index lk_tp;
explain (costs off) select id from lk where t like 'abc%';
create index lk_sp on lk using spgist (t);
drop index lk_t;
explain (costs off) select id from lk where t like 'abc%';
explain (costs off) select count(*) from lk where starts_with(t, 'ab');
select count(*) from lk where starts_with(t, 'ab');
explain (costs off) select count(*) from lk where t ^@ 'ab';
