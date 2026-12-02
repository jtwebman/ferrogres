-- ON CONFLICT through auto-updatable views (P1-106) and Describe of EXECUTE.
CREATE TABLE base_tbl (a int PRIMARY KEY, b text DEFAULT 'Unspecified');
INSERT INTO base_tbl VALUES (3, 'Row 3');
CREATE VIEW rw_view15 AS SELECT a, upper(b) FROM base_tbl;
INSERT INTO rw_view15 (a) VALUES (3) ON CONFLICT DO NOTHING; -- succeeds
SELECT * FROM rw_view15;
INSERT INTO rw_view15 (a) VALUES (3) ON CONFLICT (a) DO NOTHING; -- succeeds
SELECT * FROM rw_view15;
INSERT INTO rw_view15 (a) VALUES (3) ON CONFLICT (a) DO UPDATE set a = excluded.a; -- succeeds
SELECT * FROM rw_view15;
INSERT INTO rw_view15 (a) VALUES (3) ON CONFLICT (a) DO UPDATE set upper = 'blarg'; -- fails
SELECT * FROM rw_view15;
INSERT INTO rw_view15 (a) VALUES (3)
  ON CONFLICT (a) DO UPDATE SET a = excluded.a WHERE excluded.upper = 'UNSPECIFIED'
  RETURNING old, new;
INSERT INTO rw_view15 (a) VALUES (3)
  ON CONFLICT (a) DO SELECT WHERE excluded.upper = 'UNSPECIFIED' RETURNING old, new;

SELECT * FROM rw_view15;
DROP VIEW rw_view15;
DROP TABLE base_tbl;
-- INSERT .. ON CONFLICT through nested views: an inner security barrier
-- view's quals are checked before an outer view's, as they are in a scan,
-- so the outer view's quals are never evaluated against a row the inner
-- view hides, only against a row it shows
CREATE TABLE uv_upsert_hide_tab (id int PRIMARY KEY, secret int, vis boolean);
INSERT INTO uv_upsert_hide_tab VALUES (1, 111, false), (2, 333, true);
CREATE FUNCTION uv_upsert_hide_leak(x int) RETURNS boolean
  LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'leaked %', x; END $$;

CREATE VIEW uv_upsert_leak_inner WITH (security_barrier) AS
  SELECT * FROM uv_upsert_hide_tab WHERE vis;
CREATE VIEW uv_upsert_leak_outer WITH (security_barrier) AS
  SELECT * FROM uv_upsert_leak_inner WHERE uv_upsert_hide_leak(secret);

INSERT INTO uv_upsert_leak_outer VALUES (1, 0, true)
  ON CONFLICT (id) DO UPDATE SET secret = 0 RETURNING *;   -- fails on inner view
INSERT INTO uv_upsert_leak_outer VALUES (2, 0, true)
  ON CONFLICT (id) DO UPDATE SET secret = 0 RETURNING *;   -- outer quals do run

-- The same holds for a plain outer view
CREATE VIEW uv_upsert_leak_plain_outer AS
  SELECT * FROM uv_upsert_leak_inner WHERE uv_upsert_hide_leak(secret);

INSERT INTO uv_upsert_leak_plain_outer VALUES (1, 0, true)
  ON CONFLICT (id) DO UPDATE SET secret = 0 RETURNING *;   -- fails on inner view
INSERT INTO uv_upsert_leak_plain_outer VALUES (2, 0, true)
  ON CONFLICT (id) DO UPDATE SET secret = 0 RETURNING *;   -- outer quals do run

DROP VIEW uv_upsert_leak_plain_outer, uv_upsert_leak_outer, uv_upsert_leak_inner;
DROP FUNCTION uv_upsert_hide_leak(int);
DROP TABLE uv_upsert_hide_tab;

-- security barrier view on top of table with rules
-- Check INSERT .. ON CONFLICT DO SELECT/UPDATE works correctly when the view's
-- columns are named and ordered differently than the underlying table's.
create table uv_iocu_tab (a text unique, b float);
insert into uv_iocu_tab values ('xyxyxy', 0);
create view uv_iocu_view as
   select b, b+1 as c, a, '2.0'::text as two from uv_iocu_tab;

insert into uv_iocu_view (a, b) values ('xyxyxy', 1)
   on conflict (a) do update set b = uv_iocu_view.b;
select * from uv_iocu_tab;
insert into uv_iocu_view (a, b) values ('xyxyxy', 1)
   on conflict (a) do update set b = excluded.b;
select * from uv_iocu_tab;
insert into uv_iocu_view (a, b) values ('xyxyxy', 1)
   on conflict (a) do select where uv_iocu_view.c = 2 and excluded.c = 2 returning *;

-- OK to access view columns that are not present in underlying base
-- relation in the ON CONFLICT portion of the query
insert into uv_iocu_view (a, b) values ('xyxyxy', 3)
   on conflict (a) do update set b = cast(excluded.two as float);
select * from uv_iocu_tab;

explain (costs off)
insert into uv_iocu_view (a, b) values ('xyxyxy', 3)
   on conflict (a) do update set b = excluded.b where excluded.c > 0;

insert into uv_iocu_view (a, b) values ('xyxyxy', 3)
   on conflict (a) do update set b = excluded.b where excluded.c > 0;
select * from uv_iocu_tab;

drop view uv_iocu_view;
drop table uv_iocu_tab;

-- INSERT .. ON CONFLICT DO SELECT/UPDATE must not read or modify an existing
-- row that is not visible through the view, security barrier or not
create table uv_upsert_hide_tab (id int primary key, secret int, vis boolean);
insert into uv_upsert_hide_tab values (1, 111, false), (2, 222, true);
create view uv_upsert_barrier with (security_barrier) as
  select * from uv_upsert_hide_tab where vis;
create function uv_upsert_hide_leak(x int) returns boolean
  language plpgsql as $$ begin raise exception 'leaked %', x; end $$;

-- The conflict action's WHERE clause must not see the hidden row, whether
-- it would be true (secret = 111) or false for it
insert into uv_upsert_barrier values (1, 0, true)
  on conflict (id) do select where uv_upsert_barrier.secret = 111 returning *;  -- fails
insert into uv_upsert_barrier values (1, 0, true)
  on conflict (id) do select where uv_upsert_barrier.secret = 999 returning *;  -- fails
insert into uv_upsert_barrier values (1, 0, true)
  on conflict (id) do update set secret = 0
  where uv_upsert_hide_leak(uv_upsert_barrier.secret);         -- fails

-- Nor may the row be written outright
insert into uv_upsert_barrier values (1, 0, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails
select * from uv_upsert_hide_tab order by id;

-- DO NOTHING neither reads nor modifies the row, so it is unaffected
insert into uv_upsert_barrier values (1, 0, true) on conflict (id) do nothing;

-- The conflict action can still update and return a row that is visible
-- through the view
insert into uv_upsert_barrier values (2, 0, true)
  on conflict (id) do update set secret = 333 returning *;
insert into uv_upsert_barrier values (2, 0, true)
  on conflict (id) do select returning *;

-- Turning a visible row into one the view hides is allowed, as it is for
-- UPDATE
insert into uv_upsert_barrier values (2, 0, true)
  on conflict (id) do update set vis = false returning *;
select * from uv_upsert_hide_tab order by id;
update uv_upsert_hide_tab set vis = true where id = 2;

-- The same through a plain view
create view uv_upsert_plain as
  select * from uv_upsert_hide_tab where vis;
insert into uv_upsert_plain values (1, 0, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails

-- and through a view with a CHECK OPTION, even for a DO UPDATE that would
-- make the hidden row visible: the CHECK OPTION concerns the new row, the
-- conflict check the existing one
create view uv_upsert_checkopt as
  select * from uv_upsert_hide_tab where vis with check option;
insert into uv_upsert_checkopt values (1, 0, true)
  on conflict (id) do update set vis = true returning *;   -- fails
select * from uv_upsert_hide_tab order by id;

-- and through a view whose WHERE clause contains a sublink, though the
-- INSERT itself contains none
create table uv_upsert_vis_ids (id int primary key);
insert into uv_upsert_vis_ids values (2);
create view uv_upsert_sublink as
  select * from uv_upsert_hide_tab
  where id in (select id from uv_upsert_vis_ids);

insert into uv_upsert_sublink values (1, 0, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails
insert into uv_upsert_sublink values (2, 0, true)
  on conflict (id) do update set secret = 444 returning *; -- ok

drop view uv_upsert_sublink,
          uv_upsert_checkopt,
          uv_upsert_plain,
          uv_upsert_barrier;
drop function uv_upsert_hide_leak(int);
drop table uv_upsert_hide_tab, uv_upsert_vis_ids;

-- INSERT .. ON CONFLICT through nested views: the conflicting row must be
-- visible through every one of them, security barrier or not, whichever
-- level hides it
create table uv_upsert_hide_tab (id int primary key, secret int, vis boolean);
insert into uv_upsert_hide_tab values (1, 111, false), (2, 333, true);
create view uv_upsert_barrier with (security_barrier) as
  select * from uv_upsert_hide_tab where vis;

create view uv_upsert_plain_over_barrier as select * from uv_upsert_barrier where secret > 0;
insert into uv_upsert_plain_over_barrier values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on inner view

create view uv_upsert_plain_shows as
  select * from uv_upsert_hide_tab where secret > 0;
create view uv_upsert_barrier_over_plain with (security_barrier) as
  select * from uv_upsert_plain_shows where vis;
insert into uv_upsert_barrier_over_plain values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on outer view

-- The same when the inner view is plain, when the outer view has no quals
-- of its own or a LOCAL check option, and across three levels
create view uv_upsert_plain_hides as
  select * from uv_upsert_hide_tab where vis;

create view uv_upsert_barrier_over_hides with (security_barrier) as
  select * from uv_upsert_plain_hides where secret > 0;
insert into uv_upsert_barrier_over_hides values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on inner view
insert into uv_upsert_barrier_over_hides values (2, 1, true)
  on conflict (id) do update set secret = 444 returning *; -- ok

create view uv_upsert_barrier_noquals_over_hides with (security_barrier) as
  select * from uv_upsert_plain_hides;
insert into uv_upsert_barrier_noquals_over_hides values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on inner view

create view uv_upsert_wco_over_hides as
  select * from uv_upsert_plain_hides where secret > 0 with local check option;
insert into uv_upsert_wco_over_hides values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on inner view

create view uv_upsert_mid as
  select * from uv_upsert_plain_hides where secret > 0;
create view uv_upsert_barrier_over_mid with (security_barrier) as
  select * from uv_upsert_mid;
insert into uv_upsert_barrier_over_mid values (1, 1, true)
  on conflict (id) do update set secret = 0 returning *;   -- fails on innermost view

select * from uv_upsert_hide_tab order by id;

drop view uv_upsert_barrier_over_mid,
          uv_upsert_mid,
          uv_upsert_wco_over_hides,
          uv_upsert_barrier_noquals_over_hides,
          uv_upsert_barrier_over_hides,
          uv_upsert_plain_hides,
          uv_upsert_barrier_over_plain,
          uv_upsert_plain_shows,
          uv_upsert_plain_over_barrier,
          uv_upsert_barrier;
drop table uv_upsert_hide_tab;

-- A CASCADED CHECK OPTION must still reach the inner view's quals when the
-- outer view also gets a conflict check
create table uv_upsert_casc_tab (id int primary key, a int, b int);
insert into uv_upsert_casc_tab values (1, 1, 1);
create view uv_upsert_casc_inner as select * from uv_upsert_casc_tab where a > 0;
create view uv_upsert_casc_outer as
  select * from uv_upsert_casc_inner where b > 0 with cascaded check option;

insert into uv_upsert_casc_outer values (1, 5, 5)
  on conflict (id) do update set a = -1;  -- fails on inner view's check option
select * from uv_upsert_casc_tab;

-- and the conflict check applies to the inner view too
insert into uv_upsert_casc_tab values (3, -1, 1);
insert into uv_upsert_casc_outer values (3, 1, 1)
  on conflict (id) do update set a = 1 returning *;  -- fails on inner view

drop view uv_upsert_casc_outer, uv_upsert_casc_inner;
drop table uv_upsert_casc_tab;

-- Test whole-row references to the view
create table uv_iocu_tab (a int unique, b text);
create view uv_iocu_view as
    select b as bb, a as aa, uv_iocu_tab::text as cc from uv_iocu_tab;

insert into uv_iocu_view (aa,bb) values (1,'x');
insert into uv_iocu_view (aa,bb) values (1,'y')
   on conflict (aa) do update set bb = 'Rejected: '||excluded.*
   where excluded.aa > 0
   and excluded.bb != ''
   and excluded.cc is not null;
select * from uv_iocu_view;
insert into uv_iocu_view (aa,bb) values (1,'Rejected: (y,1,"(1,y)")')
   on conflict (aa) do select where uv_iocu_view.* = excluded.* returning *;

-- Test omitting a column of the base relation
delete from uv_iocu_view;
insert into uv_iocu_view (aa,bb) values (1,'x');
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do update set bb = 'Rejected: '||excluded.*;
select * from uv_iocu_view;

alter table uv_iocu_tab alter column b set default 'table default';
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do update set bb = 'Rejected: '||excluded.*;
select * from uv_iocu_view;
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do select returning *;

alter view uv_iocu_view alter column bb set default 'view default';
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do update set bb = 'Rejected: '||excluded.*;
select * from uv_iocu_view;
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do select returning *;

-- Should fail to update non-updatable columns
insert into uv_iocu_view (aa) values (1)
   on conflict (aa) do update set cc = 'XXX';

drop view uv_iocu_view;

-- Describe of EXECUTE: the prepared statement's row type, or none
PREPARE pe_sel(int) AS SELECT $1 AS x, 'a'::text AS y;
EXECUTE pe_sel(1);
PREPARE pe_ins AS INSERT INTO uv_iocu_tab VALUES (7, 'z') RETURNING a, b;
EXECUTE pe_ins;
PREPARE pe_del AS DELETE FROM uv_iocu_tab;
EXECUTE pe_del;
DEALLOCATE pe_sel;
DEALLOCATE pe_ins;
DEALLOCATE pe_del;
