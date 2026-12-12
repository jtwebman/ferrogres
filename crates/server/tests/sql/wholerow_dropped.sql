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
