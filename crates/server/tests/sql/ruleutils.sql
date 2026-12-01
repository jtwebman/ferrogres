-- P1-73 (ruleutils): pg_get_expr, pg_get_indexdef, pg_get_constraintdef and
-- psql's \d, run through psql on stock and ferrogres: identical output.
create table t (
  a int primary key,
  b text not null default 'x',
  c int default 5 + 1,
  d text unique,
  e numeric default 1.5,
  f varchar(20) default 'abc'::varchar,
  g int[] default array[1, 2],
  h timestamp default current_timestamp,
  i boolean default (not true),
  j text default (('a' || 'b') collate "C"),
  k int default abs(-1),
  check (a > 0),
  constraint cc check (b <> 'z' and c < 100 or c is null),
  constraint cc2 check (c is distinct from 7 and (c in (1, 2, 3) or c between 10 and 20)),
  constraint cc3 check (case when c > 1 then true when c < 0 then false else null end),
  constraint cc4 check (coalesce(c, 0) + a * 2 - (a - c) > greatest(a, c, 3)),
  constraint cc5 check (not (b like 'q%') and b is not null and (c > 0) is true),
  constraint cc6 check (g[1] = any (array[1, 2, 3]) and lower(b) ~~ '%x' and (e)::int > -1)
);
create table u (x int, y text, z int, unique nulls not distinct (x, y) include (z));
create index t_expr on t (lower(b), (c * 2), (a + c) desc nulls first);
create index t_part on t (c) where a > 10 and b is not null;
create unique index t_coll on t (b collate "C" desc, d text_pattern_ops);
create index t_fn on t (abs(c), (a is null), (c::text));
create index t_inc on t (a) include (c, d) where c > 5 or c < -5;
create index t_c2 on t ((b collate "C"), (d || 'x') collate "C");
alter table t add constraint cc7 check (b collate "C" > 'a' and b collate "POSIX" < 'z');
create sequence sq;
create sequence sq2 as int start 5 increment 2 minvalue 3 maxvalue 100 cycle cache 4;
alter table t add constraint ni check (a < 100) no inherit;
\d t
\d u
\d t_expr
\d t_part
\d t_coll
\d t_fn
\d t_inc
\d t_pkey
\d t_c2
\d sq
\d sq2
select pg_get_indexdef(indexrelid), pg_get_indexdef(indexrelid, 1, true), pg_get_indexdef(indexrelid, 0, false) from pg_index where indrelid = 't'::regclass order by 1;
select pg_get_indexdef(indexrelid, 2, false) from pg_index where indexrelid = 't_expr'::regclass;
select conname, pg_get_constraintdef(oid), pg_get_constraintdef(oid, true) from pg_constraint where conrelid in ('t'::regclass, 'u'::regclass) order by 1;
select adnum, pg_get_expr(adbin, adrelid), pg_get_expr(adbin, adrelid, true) from pg_attrdef where adrelid = 't'::regclass order by 1;
select pg_get_expr(adbin, 0) from pg_attrdef where adrelid = 't'::regclass and adnum = 1;
select pg_get_expr(indpred, indrelid, true) from pg_index where indexrelid = 't_part'::regclass;
select pg_get_indexdef(0), pg_get_constraintdef(0), pg_get_expr(null, 0);
select 'a' collate "C" < 'b' collate "C";
select 'abc' collate "C" = 'ABC';
select 1 collate "C";
