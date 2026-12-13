-- P1-396: cursors plan for cursor_tuple_fraction of their rows
-- (CURSOR_OPT_FAST_PLAN): DECLARE, EXPLAIN DECLARE, PL/pgSQL cursors.
-- ctf1 is stored in descending id order: a hash join returns 10000
-- first, a merge join over the primary keys 1.
create table ctf1 (id int primary key, v int);
create table ctf2 (id int primary key, w int);
insert into ctf1 select g, g from generate_series(10000, 1, -1) g;
insert into ctf2 select g, g % 7 from generate_series(1, 10000) g;
analyze ctf1, ctf2;
explain (costs off) select * from ctf1 join ctf2 using (id);
explain declare c cursor for select * from ctf1 join ctf2 using (id);
explain (costs off) declare c scroll cursor for select * from ctf1 join ctf2 using (id);
explain (costs off) declare c cursor with hold for select * from ctf1 join ctf2 using (id) where w = 3;
explain (costs off) declare c cursor for select * from ctf1 join ctf2 using (id) order by v;
explain (costs off) declare c cursor for select * from ctf1 where v > 5000 order by id;
explain (costs off) declare c cursor for select * from ctf1 join ctf2 using (id) limit 50;
set cursor_tuple_fraction = 1.0;
explain declare c cursor for select * from ctf1 join ctf2 using (id);
set cursor_tuple_fraction = 0.01;
explain declare c cursor for select * from ctf1 join ctf2 using (id);
explain (costs off) declare c cursor for select * from ctf1 where v > 5000 order by id;
set cursor_tuple_fraction = 0;
explain declare c cursor for select * from ctf1 join ctf2 using (id);
reset cursor_tuple_fraction;
begin;
declare c cursor for select * from ctf1 join ctf2 using (id);
fetch 2 from c;
set local cursor_tuple_fraction = 1;
declare d cursor for select * from ctf1 join ctf2 using (id);
fetch 2 from d;
commit;
-- PL/pgSQL: bound cursors, OPEN FOR, OPEN FOR EXECUTE and cursor FOR
-- loops are fast-start; a FOR loop over a query is not
create function ctf_bound() returns int language plpgsql as $$
declare c cursor for select ctf1.v from ctf1 join ctf2 using (id); r int;
begin open c; fetch c into r; close c; return r; end $$;
create function ctf_open() returns int language plpgsql as $$
declare c refcursor; r int;
begin open c for select ctf1.v from ctf1 join ctf2 using (id); fetch c into r; close c; return r; end $$;
create function ctf_dyn() returns int language plpgsql as $$
declare c refcursor; r int;
begin open c for execute 'select ctf1.v from ctf1 join ctf2 using (id)'; fetch c into r; close c; return r; end $$;
create function ctf_forc() returns int language plpgsql as $$
declare c cursor for select ctf1.v from ctf1 join ctf2 using (id);
begin for r in c loop return r.v; end loop; end $$;
create function ctf_fors() returns int language plpgsql as $$
declare r record;
begin for r in select ctf1.v from ctf1 join ctf2 using (id) loop return r.v; end loop; end $$;
select ctf_bound(), ctf_open(), ctf_dyn(), ctf_forc(), ctf_fors();
set cursor_tuple_fraction = 1;
select ctf_open(), ctf_dyn();
reset cursor_tuple_fraction;
drop function ctf_bound, ctf_open, ctf_dyn, ctf_forc, ctf_fors;
drop table ctf1, ctf2;
