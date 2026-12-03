-- P1-155 item 4: rule actions with ON CONFLICT
CREATE TABLE hats (hat_name char(10) primary key, hat_color char(10));
CREATE TABLE hat_data (hat_name char(10), hat_color char(10));
create unique index hat_data_unique_idx
  on hat_data (hat_name COLLATE "C" bpchar_pattern_ops);
CREATE RULE hat_nosert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name COLLATE "C" bpchar_pattern_ops) WHERE hat_color = 'green'
        DO NOTHING
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
DROP RULE hat_nosert ON hats;
CREATE RULE hat_nosert_all AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT DO NOTHING RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
DROP RULE hat_nosert_all ON hats;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
CREATE RULE hat_upsert AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name COLLATE "C" bpchar_pattern_ops)
        DO UPDATE SET hat_name = hat_data.hat_name, hat_color = excluded.hat_color
        WHERE excluded.hat_color <> 'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'black') RETURNING *;
INSERT INTO hats VALUES ('h7', 'white') RETURNING *;
INSERT INTO hats VALUES ('h7', 'forbidden') RETURNING *;
explain (costs off) INSERT INTO hats VALUES ('h8', 'forbidden') RETURNING *;
WITH data(hat_name, hat_color) AS MATERIALIZED (
    VALUES ('h8', 'green'), ('h9', 'blue'), ('h7', 'forbidden'))
INSERT INTO hats SELECT * FROM data RETURNING *;
SELECT * FROM hat_data ORDER BY hat_name;
DROP RULE hat_upsert ON hats;
CREATE RULE hat_confsel AS ON INSERT TO hats
    DO INSTEAD
    INSERT INTO hat_data VALUES (NEW.hat_name, NEW.hat_color)
        ON CONFLICT (hat_name) DO SELECT FOR UPDATE
        WHERE excluded.hat_color <> 'forbidden' AND hat_data.* != excluded.*
        RETURNING *;
SELECT definition FROM pg_rules WHERE tablename = 'hats' ORDER BY rulename;
INSERT INTO hats VALUES ('h7', 'blue');
INSERT INTO hats VALUES ('h7', 'blue') RETURNING *;
INSERT INTO hats VALUES ('h7', 'forbidden') RETURNING *;
DROP RULE hat_confsel ON hats;
DROP TABLE hats, hat_data;
create table wr (a int, b int);
create view wrv as select * from wr x where x.* <> x.*;
select pg_get_viewdef('wrv');
create rule wrr as on insert to wr do instead insert into wr select 1,2 where wr.* <> wr.* ;
select definition from pg_rules where tablename='wr';
drop view wrv;
drop table wr cascade;
-- item 1: VACUUM (ONLY_DATABASE_STATS)
vacuum (only_database_stats);
create table vdrop (a int);
vacuum;
drop table vdrop;
-- item 2: DROP INDEX / REINDEX of an index in use
create table iu (a int primary key, b int);
insert into iu select i, i from generate_series(1, 5) i;
begin;
declare c cursor for select * from iu where a > 0 order by a;
fetch 1 from c;
drop index iu_pkey;
reindex index iu_pkey;
create index iu_b on iu (b);
alter table iu add column z int;
commit;
reindex index concurrently iu_pkey;
drop table iu;
-- item 3: ON CONFLICT DO UPDATE in a CTE, outer UPDATE of the same rows
create table oc (k int unique, v text);
insert into oc values (1, 'a'), (2, 'b');
with t as (
    insert into oc values (1, 'x'), (3, 'y')
    on conflict (k) do update set v = oc.v || '!' returning *)
update oc set v = v || '?' from t where oc.k = t.k;
select * from oc order by k;
with t as (
    update oc set v = 'u' where k < 3 returning *)
insert into oc select k, 'n' from t on conflict (k) do update set v = oc.v || '+';
select * from oc order by k;
drop table oc;
-- item 5: BEFORE-trigger self-modification messages
create temp table parent (aid int not null primary key, val1 text, bcnt int not null default 0);
create temp table child (bid int not null primary key, aid int not null, val1 text);
create function parent_upd_func() returns trigger language plpgsql as
$$ begin
  if old.val1 <> new.val1 then
    delete from child where child.aid = new.aid and child.val1 = new.val1;
  end if;
  return new;
end; $$;
create trigger parent_upd_trig before update on parent
  for each row execute procedure parent_upd_func();
create function parent_del_func() returns trigger language plpgsql as
$$ begin delete from child where aid = old.aid; return old; end; $$;
create trigger parent_del_trig before delete on parent
  for each row execute procedure parent_del_func();
create function child_ins_func() returns trigger language plpgsql as
$$ begin update parent set bcnt = bcnt + 1 where aid = new.aid; return new; end; $$;
create trigger child_ins_trig after insert on child
  for each row execute procedure child_ins_func();
create function child_del_func() returns trigger language plpgsql as
$$ begin update parent set bcnt = bcnt - 1 where aid = old.aid; return old; end; $$;
create trigger child_del_trig after delete on child
  for each row execute procedure child_del_func();
insert into parent values (1, 'a', 0);
insert into child values (10, 1, 'b');
update parent set val1 = 'b' where aid = 1;
merge into parent p using (values (1)) as v(id) on p.aid = v.id
  when matched then update set val1 = 'b';
delete from parent where aid = 1;
merge into parent p using (values (1)) as v(id) on p.aid = v.id
  when matched then delete;
select * from parent; select * from child;
drop table parent, child;
create temp table self_ref_trigger (id int primary key, parent int references self_ref_trigger, data text, nchildren int not null default 0);
create function self_ref_trigger_ins_func() returns trigger language plpgsql as
$$ begin
  if new.parent is not null then
    update self_ref_trigger set nchildren = nchildren + 1 where id = new.parent;
  end if;
  return new;
end; $$;
create trigger self_ref_trigger_ins_trig before insert on self_ref_trigger
  for each row execute procedure self_ref_trigger_ins_func();
create function self_ref_trigger_del_func() returns trigger language plpgsql as
$$ begin
  if old.parent is not null then
    update self_ref_trigger set nchildren = nchildren - 1 where id = old.parent;
  end if;
  return old;
end; $$;
create trigger self_ref_trigger_del_trig before delete on self_ref_trigger
  for each row execute procedure self_ref_trigger_del_func();
insert into self_ref_trigger values (1, null, 'root');
insert into self_ref_trigger values (2, 1, 'root child A');
insert into self_ref_trigger values (3, 1, 'root child B');
update self_ref_trigger set data = 'root!' where id = 1;
delete from self_ref_trigger;
select * from self_ref_trigger order by id;
drop table self_ref_trigger;
-- item 5: ALTER TRIGGER RENAME cascades to partitions
create table grandparent (id int, primary key (id)) partition by range (id);
create table middle partition of grandparent for values from (1) to (10) partition by range (id);
create table chi partition of middle for values from (1) to (5);
create function f () returns trigger as $$ begin return new; end; $$ language plpgsql;
create trigger a after insert on grandparent for each row execute procedure f();
alter trigger a on grandparent rename to b;
select tgrelid::regclass, tgname from pg_trigger
  where tgrelid in (select relid from pg_partition_tree('grandparent')) order by tgname, tgrelid::regclass::text COLLATE "C";
alter trigger b on middle rename to c;
create trigger c after insert on middle for each row execute procedure f();
alter trigger b on grandparent rename to c;
drop table grandparent;
drop function f();
