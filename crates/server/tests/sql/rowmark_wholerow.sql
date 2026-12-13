-- ROW_MARK_COPY whole rows of VALUES, functions and UNION ALL subqueries
-- in UPDATE/DELETE ... FROM/USING and SELECT ... FOR UPDATE: computed at
-- their scans (the Append members' ROW(...)), not above the join.
create table rw_t (a int, b text);
create table rw_u (f1 int);
create table rw_v (f1 int);
insert into rw_t values (1,'a'),(2,'b'),(4,'c');
insert into rw_u values (1),(2);
insert into rw_v values (1);
analyze rw_t, rw_u, rw_v;
explain (verbose, costs off) update rw_t set b = 'x' from (values (1), (2)) s(x) where a = s.x;
explain (verbose, costs off) update rw_t set b = 'x' from (select f1 from rw_u union all select f1+3 from rw_v) ss where a = ss.f1;
explain (verbose, costs off) delete from rw_t using (select f1 from rw_u group by f1) ss where a = ss.f1;
explain (verbose, costs off) delete from rw_t using (select f1 from rw_u) ss, rw_v where a = ss.f1 and rw_v.f1 = a;
explain (verbose, costs off) update rw_t set b = 'x' from generate_series(1,3) g where a = g;
explain (verbose, costs off) update rw_t set b = 'x' from (values (1), (2)) s(x) where a = s.x returning s;
explain (verbose, costs off) select s from rw_t, (values (1), (2)) s(x) where a = s.x;
explain (verbose, costs off) select ss from rw_t, (select f1 from rw_u union all select f1+3 from rw_v) ss where a = ss.f1;
explain (verbose, costs off) select rw_t.a from rw_t, (values (1), (2)) s(x) where a = s.x for update of rw_t;
explain (verbose, costs off) select rw_t.a from rw_t, (select f1 from rw_u union all select f1+3 from rw_v) ss where a = ss.f1 for update of rw_t;
explain (verbose, costs off) select rw_t.a from rw_t, generate_series(1,3) g where a = g for update of rw_t;
select rw_t.a, s from rw_t, (values (1), (2)) s(x) where a = s.x order by 1 for update of rw_t;
begin;
update rw_t set b = 'x' from (values (1), (2)) s(x) where a = s.x returning s, rw_t;
update rw_t set b = 'y' from (select f1 from rw_u union all select f1+3 from rw_v) ss where a = ss.f1 returning ss, rw_t;
delete from rw_t using generate_series(1,2) g where a = g returning g, rw_t;
rollback;
