-- a partition's whole-row Var converted to the parent's row type
create table np159_p (a int, b int) partition by list ((np159_p));
create table np159_p1 partition of np159_p for values in ('(1,2)');
explain (costs off) select * from np159_p where np159_p = '(1,2)'::np159_p;
\d+ np159_p1
drop table np159_p;

-- JSON_VALUE / JSON_QUERY in a CHECK: no extra parentheses
create table np159_j (js text, i int, check (json_value(js::jsonb, '$.a' returning int) > i));
\d np159_j
-- datetime jsonpath methods are mutable: not allowed in an index
create table np159_jm (js jsonb);
create index on np159_jm (json_query(js, '$.a[0]'));
create index on np159_jm (json_query(js, '$.time()'));
create index on np159_jm (json_query(js, '$.a ? (@.timestamp() < $.datetime("HH:MI"))'));
create index on np159_jm (json_query(js, '$.a ? (@.date() < $.datetime("HH:MI TZH"))'));
drop table np159_jm, np159_j;

-- a cursor can't be closed while it is being set up
create table np159_c (a int) partition by range (a);
create table np159_c1 partition of np159_c for values from (0) to (10);
create table np159_c2 partition of np159_c for values from (10) to (20);
insert into np159_c select generate_series(0, 19);
create function np159_run(stmt text, late bool) returns int language plpgsql volatile as
$$ begin
  if not late or exists (select 1 from pg_cursors where name in ('c', '')) then
    execute stmt;
  end if;
  return 1;
end $$;
create function np159_stab(stmt text, late bool) returns int language sql stable as
$$ select np159_run(stmt, late) $$;
begin;
do $$
declare r refcursor := 'c';
begin
  open r for select * from np159_c where a < np159_stab('close c', true) + 5;
end $$;
rollback;
begin;
do $$
declare r refcursor := 'c';
begin
  open r for select * from np159_c where a < np159_stab('close c', false) + 5;
end $$;
rollback;
begin;
do $$
declare r refcursor := 'c';
  x int;
begin
  open r for select * from np159_c where a < np159_stab('close all', false) + 5;
  fetch r into x;
  raise notice 'fetched %', x;
end $$;
rollback;
drop table np159_c cascade;
drop function np159_run(text, bool);
drop function np159_stab(text, bool);
