-- P9-31e: a table's whole-row value keeps the stored values of its dropped
-- columns (ExecEvalWholeRowVar copies the tuple, detoasted) until a
-- rewrite; output skips them.
create table wd (id int primary key, a text, b text, c int);
alter table wd alter column b set storage external;
insert into wd values (1, 'one', repeat('x', 3000), 10), (2, 'two', repeat('y', 20), 20), (3, 'three', null, 30);
create table wd2 (id int, d text);
insert into wd2 values (1, 'd1'), (2, 'd2');
alter table wd drop column b;
select id, pg_column_size(wd) from wd order by id;
select id, pg_column_size(t) from wd t where id > 1 order by id;
select wd, wd::text, row_to_json(wd), to_jsonb(wd) from wd order by id;
select pg_column_size(wd), wd2 from wd join wd2 using (id) order by wd.id;
select pg_column_size(wd), wd2::text from wd left join wd2 using (id) order by wd.id;
select wd = wd, wd = row(1, 'one', 10)::wd from wd order by id;
select id, (select pg_column_size(w) from wd w where w.id = wd.id) from wd order by id;
select id, pg_column_size(wd) from wd order by wd;
select count(*), max(pg_column_size(wd)) from (select wd from wd group by wd) s;
explain (verbose, costs off) select pg_column_size(wd) from wd where id = 1;
explain (verbose, costs off) select wd, wd2 from wd join wd2 using (id);
create function wd_size(r wd) returns int language sql as 'select pg_column_size(r)';
select id, wd_size(wd) from wd order by id;
-- a new row has NULL there
insert into wd values (4, 'four', 40);
select id, pg_column_size(wd) from wd order by id;
-- a rewrite drops the values
vacuum full wd;
select id, pg_column_size(wd) from wd order by id;
drop function wd_size;
drop table wd, wd2;
-- RETURNING, joins and outer joins
create table we (id int, a text, b text);
alter table we alter column b set storage external;
insert into we values (1, 'one', repeat('z', 3000));
alter table we drop column b;
select pg_column_size(we) from we;
update we set a = 'one' returning pg_column_size(we), pg_column_size(old), pg_column_size(new);
select pg_column_size(we) from we, generate_series(1, 2) g order by g;
select g, pg_column_size(we) from generate_series(1, 2) g left join we on g = 1 order by g;
delete from we returning pg_column_size(we);
drop table we;
-- ON CONFLICT DO UPDATE and MERGE write NULL there too
create table wf (id int primary key, a text, b text);
alter table wf alter column b set storage external;
insert into wf values (1, 'one', repeat('q', 3000)), (2, 'two', repeat('r', 3000));
alter table wf drop column b;
insert into wf values (1, 'x') on conflict (id) do update set a = 'uno';
merge into wf using (values (2)) v(id) on wf.id = v.id when matched then update set a = 'dos';
set enable_seqscan = off;
select id, a, pg_column_size(wf) from wf where id in (1, 2) order by id;
reset enable_seqscan;
drop table wf;
-- P9-31f: inline-compressed values stay compressed in a whole row unless
-- the row has an out-of-line value (toast_flatten_tuple_to_datum)
create table wc (id int, a text, b text);
insert into wc values (1, repeat('abc', 1000), 'x'), (2, 'short', 'y');
create table wc2 (id int, a text, b text);
alter table wc2 alter column b set storage external;
insert into wc2 values (1, repeat('abc', 1000), repeat('z', 3000));
select id, pg_column_size(a), pg_column_size(wc), pg_column_size(row(a, b)) from wc order by id;
select pg_column_size(wc2), pg_column_size(row(a)) from wc2;
select length(wc::text), (wc).a = repeat('abc', 1000) from wc order by id;
select pg_column_size(s) from (select wc from wc order by id) s;
-- trigger OLD/NEW: OLD keeps dropped columns' stored values, compressed
-- values stay compressed
create table wt (id int, a text, d text, b text);
insert into wt values (1, repeat('abc', 1000), 'dropme', 'x');
alter table wt drop column d;
create function wt_trig() returns trigger language plpgsql as $$
begin
  if tg_op <> 'INSERT' then
    raise notice 'old % %', pg_column_size(old), length(old::text);
  end if;
  if tg_op <> 'DELETE' then
    raise notice 'new % %', pg_column_size(new), length(new::text);
  end if;
  return coalesce(new, old);
end $$;
create trigger wt_b before insert or update or delete on wt for each row execute function wt_trig();
create trigger wt_a after insert or update or delete on wt for each row execute function wt_trig();
update wt set b = 'y';
insert into wt values (2, repeat('def', 1000), 'z');
delete from wt;
drop table wt, wc, wc2;
drop function wt_trig;
-- dropped columns through outer refs, inheritance parents
create table wo (id int, d text, a int);
insert into wo values (1, 'dropped', 1);
alter table wo drop column d;
select (select pg_column_size(wo) from (values (1)) v(x) where x = wo.id) from wo;
select (select pg_column_size(o) from (values (1)) v(x) where x = o.id) from wo o;
create table wp (id int, d text, a int);
create table wpc () inherits (wp);
insert into wp values (1, 'dropped', 1);
insert into wpc values (2, 'dropped2', 2);
alter table wp drop column d;
-- (sorted: the sort stores the rows, short varlena headers in both)
select pg_column_size(x) from (select wp as x from wp order by id offset 0) s;
explain (verbose, costs off) select id, pg_column_size(wp) from wp order by id;
select id, pg_column_size(wpc) from wpc order by id;
create table wqp (id int, d text, a int);
create table wqc (x int, id int, d text, a int);
alter table wqc inherit wqp;
insert into wqc values (0, 2, 'dropped2', 2);
alter table wqp drop column d;
select pg_column_size(x), x from (select wqp as x from wqp order by id offset 0) s;
drop table wqp cascade;
drop table wo, wp cascade;
