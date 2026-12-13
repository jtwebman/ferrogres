-- P1-394: a volatile Var-free qual is not a pseudoconstant: it is checked
-- per row (Filter / Join Filter), not once in a One-Time Filter.
create table vq_t (a int, b text);
create table vq_u (a int, c int);
insert into vq_t select g, 'r' || g from generate_series(1, 10) g;
insert into vq_u select g, g * 10 from generate_series(1, 10) g;
analyze vq_t;
analyze vq_u;
create sequence vq_s;

-- single-table SELECT
explain (costs off) select * from vq_t where random() < 0.5;
explain (costs off) select * from vq_t where nextval('vq_s') <= 3;
select * from vq_t where nextval('vq_s') <= 3 order by a;
select currval('vq_s');
explain (costs off) select * from vq_t where a > 2 and random() > 2;
-- a stable / immutable Var-free qual stays a One-Time Filter
explain (costs off) select * from vq_t where now() is not null;
explain (costs off) select * from vq_t where 1 = 1 and random() < 2;

-- join SELECT
alter sequence vq_s restart;
explain (costs off) select * from vq_t t join vq_u u on t.a = u.a where nextval('vq_s') <= 4;
select t.a, u.c from vq_t t join vq_u u on t.a = u.a where nextval('vq_s') <= 4 order by 1;
select currval('vq_s');
explain (costs off) select * from vq_t t, vq_u u where t.a = u.a and random() > 0;
explain (costs off) select * from vq_t t left join vq_u u on t.a = u.a and random() > 0;
explain (costs off) select * from vq_t t left join vq_u u on t.a = u.a where random() > 0;
explain (costs off) select * from vq_t t, vq_u u where random() > 0;

-- UPDATE ... FROM
alter sequence vq_s restart;
explain (costs off) update vq_t set b = 'x' from vq_u u where vq_t.a = u.a and nextval('vq_s') <= 5;
update vq_t set b = 'x' from vq_u u where vq_t.a = u.a and nextval('vq_s') <= 5;
select count(*) from vq_t where b = 'x';
select currval('vq_s');
explain (costs off) update vq_t set b = 'y' where random() > 0;

-- DELETE ... USING
alter sequence vq_s restart;
explain (costs off) delete from vq_t using vq_u u where vq_t.a = u.a and random() > 0;
explain (costs off) delete from vq_t using vq_u u where vq_t.a = u.a and nextval('vq_s') <= 2;
delete from vq_t using vq_u u where vq_t.a = u.a and nextval('vq_s') <= 2;
select count(*) from vq_t;
select currval('vq_s');
explain (costs off) delete from vq_t where random() > 0;

-- subquery / CTE
explain (costs off) select * from vq_u where exists (select 1 from vq_t where random() > 0);
explain (costs off) select * from (select t.a from vq_t t, vq_u u where t.a = u.a and random() > 0) s, vq_u w where w.a = s.a;
explain (costs off) select * from vq_t t join vq_u u on t.a = u.a and random() > 0 join vq_u w on w.c = u.c;
explain (costs off) select * from vq_t t left join (vq_u u join vq_u w on u.c = w.c and random() > 0) on t.a = u.a;
explain (costs off) select * from vq_t t where exists (select 1 from vq_u u where u.a = t.a and random() > 0);
alter sequence vq_s restart;
select count(*) from (select t.a from vq_t t, vq_u u where t.a = u.a and nextval('vq_s') <= 3) s, vq_u w where w.a = s.a;
select currval('vq_s');

-- P1-395: a pulled-up subquery's / sublink's volatile qual keeps its
-- scope (its FromExpr): one table's is that scan's Filter
explain (costs off) select * from (select * from vq_t where random() > 0) s join vq_u u on s.a = u.a;
explain (costs off) select * from vq_u u join (select * from vq_t where random() > 0) s on s.a = u.a join vq_u w on w.c = u.c;
explain (costs off) select * from (select * from vq_t where random() > 0 and a > 1) s, vq_u u where s.a = u.a;
explain (costs off) select * from (select * from vq_t where random() > 0) s join vq_u u on s.a = u.a where now() is not null;
explain (costs off) select * from vq_u u where u.a in (select a from vq_t where random() > 0);
explain (costs off) select * from vq_u u where u.a in (select a from (select * from vq_t where random() > 0) s);
explain (costs off) select * from vq_u u where exists (select 1 from (select * from vq_t where random() > 0) s where s.a = u.a);
explain (costs off) select * from vq_u u where not exists (select 1 from (select * from vq_t where random() > 0) s where s.a = u.a);
-- (a volatile EXISTS WHERE stays a SubPlan)
explain (costs off) select * from vq_u u where exists (select 1 from vq_t t where t.a = u.a and random() > 0);
-- with an outer join the FromExpr goes (remove_useless_result_rtes)
explain (costs off) select * from (select * from vq_t where random() > 0) s left join vq_u u on s.a = u.a;
explain (costs off) select * from vq_u u left join (select * from vq_t where random() > 0) s on s.a = u.a;
explain (costs off) select * from (select * from vq_t where random() > 0) s, vq_u u left join vq_u w on u.a = w.a where s.a = u.a;
alter sequence vq_s restart;
select count(*) from (select * from vq_t where nextval('vq_s') > 0) s join vq_u u on s.a = u.a;
select currval('vq_s');
alter sequence vq_s restart;
select count(*) from vq_u u where u.a in (select a from vq_t where nextval('vq_s') > 0);
select currval('vq_s');
alter sequence vq_s restart;
select count(*) from vq_u u where exists (select 1 from (select * from vq_t where nextval('vq_s') > 0) s where s.a = u.a);
select currval('vq_s');
drop table vq_t, vq_u;
drop sequence vq_s;
