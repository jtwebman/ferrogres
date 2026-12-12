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
