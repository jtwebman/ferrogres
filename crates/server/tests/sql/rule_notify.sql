-- P1-187: rule actions that are utility statements (NOTIFY), stored form,
-- deparse, firing with LISTEN in the same session, and COPY's refusal.
create table rn_t(f1 int, f2 text);
listen rn_ch;
create rule r_del as on delete to rn_t do notify rn_ch;
create rule r_ins as on insert to rn_t do also notify rn_ch, 'it''s ins';
create rule r_upd as on update to rn_t do instead notify "Mixed Case", 'upd';
select rulename, ev_type, is_instead, ev_qual, ev_action from pg_rewrite
  where ev_class = 'rn_t'::regclass order by rulename;
select pg_get_ruledef(oid), pg_get_ruledef(oid, true) from pg_rewrite
  where ev_class = 'rn_t'::regclass order by rulename;
select definition from pg_rules where tablename = 'rn_t' order by rulename;
insert into rn_t values (1, 'a'), (2, 'b');
select * from rn_t;
update rn_t set f2 = 'c';
select * from rn_t;
delete from rn_t where f1 = 1;
select * from rn_t;
-- conditional rules cannot have a utility action
create rule r_bad as on insert to rn_t where new.f1 > 1 do notify rn_ch;
-- the channel name is checked when the rule fires
create rule r_empty as on insert to rn_t do also notify "";
insert into rn_t values (3, 'c');
drop rule r_empty on rn_t;
-- COPY (query) cannot be a utility command
create table rn_c(f1 int);
create rule r_copy as on insert to rn_c do instead notify rn_ch;
copy (insert into rn_c values (1) returning f1) to stdout;
drop rule r_copy on rn_c;
-- a rule's SELECT sends its rows
create table rn_s(f1 int);
create rule r_sel as on update to rn_s do instead select 'rule' as x, old.f1;
insert into rn_s values (7);
update rn_s set f1 = 8;
create or replace rule r_sel as on update to rn_s do instead select * from rn_s for update of old;
create or replace rule r_sel as on update to rn_s do instead select * from rn_s for update of rn_s;
drop table rn_t, rn_c, rn_s;
