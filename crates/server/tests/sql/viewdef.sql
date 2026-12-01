-- P1-73 slice 2 (ruleutils): pg_get_viewdef, pg_get_ruledef, pg_views and
-- psql's \d+ on views, run through psql on stock and ferrogres: identical
-- output. User views first, then every system view.
create table t (a int primary key, b text, c numeric, d timestamp, e int[], f boolean, g date);
create table u (x int, y text, z int);
create view w1 as select * from t, u;
create view w2 as select t.a, u.x, t.a + u.x as s, t.a * (u.x + 1) as p, (t.a + u.x) * 2 as q, -(t.a) as neg from t, u;
create view w4 as select t.*, u.y as uy from t join u on t.a = u.x;
create view w5 as select a, b from t where a in (1, 2, 3) and b not in ('x', 'y') and (a > 1 or b = 'q') and not f;
create view w7 as select s.a, s.b2 from (select a, b || 'x' as b2 from t) as s(a, b2) where s.a > 0;
create view w8 as select a, sum(a) over (order by a desc nulls first), rank() over (partition by b order by a) from t;
create view w9 as with recursive r(n) as (select 1 union all select n + 1 from r where n < 5) select n from r;
create view w10 as select a from t where a > all (select x from u) or a = (select min(x) from u);
create view w11 as select a, b from t order by a + 1, b desc nulls last;
create view w12 as select a, g + 1 as g1, d - interval '1 hour' as dh, g::timestamptz as gt, c::numeric as cn, 1 - 2 as m, -5 as neg5, 'a' || 'b' as ab, 2 ^ 3 as pw, a % 3 as md, a / 2 as dv from t;
create view w13 as select a from t where exists (select 1 from u where u.x = t.a and u.y like 'a%') and a is not null;
create view w14 as select count(*) as n, count(a) as ca, avg(a) as av, min(b) as mb, bool_and(f) as ba, array_agg(a order by a) as aa from t;
create view w15 as select coalesce(a, 0) + coalesce(z, 0) as s from t full join u on t.a = u.x;
create view w16 as select a from t right join u on t.a = u.x where u.z is null;
create view w17 as select upper(b) as ub, length(b) as lb, left(b, 2) as l2, b like 'a%' as lk, b ~ '^a' as re, b ilike '%x' as il from t;
create view w18 as select generate_series as g from generate_series(1, 5);
create view w19 as select a, b from t where a between 1 and 10 and a not between 3 and 4 and b is distinct from 'x' and f is true and f is not unknown;
create view w20 as select case a when 1 then 'one' when 2 then 'two' else 'many' end as c, case when f then 1 end as d from t;
create view w21 as select ordinality, v from unnest(array[10,20]) with ordinality as x(v, ordinality);
create view w22 as select a from t union select x from u order by 1 limit 5;
create view w23 as select a from t intersect select x from u;
create view w24 as select a from t union all select x from u union all select z from u;
create view w25 as select a, b from t group by a, b having a > 1 and count(*) < 3 order by 1, 2;
create view w26 as select distinct a from t;
create view w27 as select a from t offset 3;
create view w28 as select u.y, count(*) from u group by u.y order by count(*) desc;
create view w29 as select length(y) as ly from u group by length(y);
create view w30 as select a::text || b as ab, e[2] as e2, e[1:2] as es, array_length(e, 1) as al, array[a, 1] as arr, a = any (e) as an from t;
create view "W Quoted" as select a as "Col One", b as "select" from t;
create view w31 as select (select count(*) from u) as n;
create view w32 as select 1 as one, 'x'::text as x, now()::date as nd, current_timestamp as ct, current_user as cu, session_user as su, localtime as lt;
create view v1 as select * from t;
create view v2 as select a, b as bee, c * 2 as c2 from t where a > 3 and b like 'x%' order by a desc limit 10 offset 2;
create view v3 as select t.a, u.y, u.z from t join u on t.a = u.x;
create view v4 as select b, count(*) as n, sum(a) filter (where a > 1) as s, max(c) from t group by b having count(*) > 1 order by n desc, b;
create view v5 as select a, row_number() over (partition by b order by a), sum(a) over w from t window w as (order by a rows between 1 preceding and current row);
create view v6 as select a from t union all select x from u union select z from u;
create view v7 as with c as (select a, b from t) select c.a, c.b from c where c.a in (select x from u) and exists (select 1 from u where u.x = c.a);
create view v8 as select (select max(z) from u where u.x = t.a) as m, a = any (array[1,2,3]) as anyx, a not in (select x from u) as nin from t;
create view v9 as select distinct on (b) b, a from t order by b, a;
create view v10 as select extract(year from d) as yr, substring(b from 2 for 3) as sb, trim(both 'x' from b) as tb, d at time zone 'UTC' as tz, current_date as cd, position('a' in b) as pos, overlay(b placing 'x' from 2) as ov from t;
create view v11 as select * from (values (1, 'a'), (2, 'b')) as v(n, s);
create view v12 as select g, g * 2 as g2 from generate_series(1, 3) g;
create view v13 as select a, case when a > 1 then 'big' when a < 0 then 'neg' else 'small' end as k, coalesce(b, 'z') as bz, nullif(a, 3) as ni, e[1] as e1, a::text as at, c::int as ci from t;
create view v15 as select t.a as ta, t2.a as ta2 from t, t t2 where t.a < t2.a;
create view v16 (p, q) as select a, b from t;
create view v17 as select a, b from t order by 2 using ~<~, 1;
create view v18 as select * from only t;
create view v19 as select count(distinct b), string_agg(b, ',' order by b desc) from t;
create view v20 as select lower(b) as l, a + 1 as a1, -a as na, not (a > 1) as nt, a between 1 and 5 as bt, b is null as bn, b is not distinct from 'x' as nd from t;
alter table t rename column b to bb;
create schema s1; create view s1.sv as select a from public.t;
create view v21 as select 'x' as s, 1.5 as n, true as b, null::int as ni, 'a b'::varchar as vc, array[1,2] as arr, interval '1 day' as iv, 1 as one;
select c.relname, pg_get_viewdef(c.oid), pg_get_viewdef(c.oid, true) from pg_class c where relkind='v' and relnamespace='public'::regnamespace order by 1;
select pg_get_viewdef('v2'::regclass, 30), pg_get_viewdef('v3', true), pg_get_viewdef('v4');
select pg_get_viewdef('s1.sv'::regclass);
set search_path = s1; select pg_get_viewdef('public.v1'::regclass), pg_get_viewdef('sv');
reset search_path;
select pg_get_viewdef('pg_class'::regclass), pg_get_viewdef(0), pg_get_viewdef(null::oid);
select pg_get_ruledef(oid), pg_get_ruledef(oid, true) from pg_rewrite where ev_class = 'v7'::regclass;
\d+ v4
\d+ v7
\d+ v10
\d+ s1.sv
\d+ pg_roles
\d+ pg_stat_activity
\d+ information_schema.columns
select schemaname, viewname, definition from pg_views order by 1, 2;
select c.oid::regclass, pg_get_viewdef(c.oid, true), pg_get_viewdef(c.oid, 70) from pg_class c where relkind = 'v' and relnamespace in ('pg_catalog'::regnamespace, 'information_schema'::regnamespace) order by 1;
select pg_get_ruledef(r.oid) from pg_rewrite r where ev_type = '1' order by r.oid;
