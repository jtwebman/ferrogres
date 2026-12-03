-- enum: unsafe new value in a literal reports a position
create type np138_e as enum ('a');
begin;
alter type np138_e add value 'b';
select 'b'::np138_e;
rollback;
drop type np138_e;

-- COPY (DML RETURNING): rows go out before the AFTER trigger's notice
create table np138_t (id serial, t text);
create function np138_trig() returns trigger as $$
begin raise notice '% % %', tg_when, tg_op, new.id; return new; end $$ language plpgsql;
create trigger np138_a after insert on np138_t for each row execute procedure np138_trig();
copy (insert into np138_t (t) values ('f') returning id) to stdout;
drop table np138_t;
drop function np138_trig();

-- NullTest over a composite not marked argisrow deparses as DISTINCT FROM
create type np138_ty as (a int, b int);
create table np138_p (a int, b int) partition by list ((row(a, b)::np138_ty));
create table np138_p1 partition of np138_p for values in ('(1,2)');
\d+ np138_p1
drop table np138_p;

-- ranges over a composite subtype and range_agg over user-defined ranges
create type np138_two as (a int, b int);
create type np138_two_range as range (subtype = np138_two);
select np138_two_range(row(1,2), row(3,4));
select range_agg(r) from (values (np138_two_range(row(1,2), row(3,4))), (np138_two_range(row(3,4), row(5,6)))) t(r);
create type np138_textrange as range (subtype = text);
select range_agg(r) from (values ('[a,c]'::np138_textrange), ('[b,f]'), ('[g,h)')) t(r);
select range_agg(m) from (values (multirange('[a,c]'::np138_textrange)), (multirange('[x,z]'::np138_textrange))) t(m);
drop type np138_two cascade;
drop type np138_textrange cascade;
