-- P9-52b: ALTER TABLE skips validation scans that existing constraints make
-- needless, and says so at DEBUG1 (test_misc/001_constraint_validation).
create table atacc1 (test_a int, test_b int);
insert into atacc1 values (1, 2);
set client_min_messages = debug1;
alter table atacc1 alter test_a set not null;
alter table atacc1 alter test_a drop not null;
reset client_min_messages;
alter table atacc1 add constraint atacc1_constr_a_valid check (test_a is not null);
set client_min_messages = debug1;
alter table atacc1 alter test_a set not null;
alter table atacc1 alter test_a drop not null;
alter table atacc1 alter test_b set not null, alter test_a set not null;
reset client_min_messages;

create table lp (a int, b char) partition by list (a);
create table lp34 (like lp, constraint check_a check (a in (3)));
set client_min_messages = debug1;
alter table lp attach partition lp34 for values in (3, 4);
reset client_min_messages;
alter table lp detach partition lp34;
alter table lp34 alter a set not null;
set client_min_messages = debug1;
alter table lp attach partition lp34 for values in (3, 4);
reset client_min_messages;
create table lpdef (like lp, constraint check_a check (a in (5, 6)));
set client_min_messages = debug1;
alter table lp attach partition lpdef default;
create table lp5566 partition of lp for values in (55, 66);
reset client_min_messages;
create table lp5 (like lp, constraint check_a check (a is not null and a = 5));
set client_min_messages = debug1;
alter table lp attach partition lp5 for values in (5);
reset client_min_messages;
create table lp7 (like lp);
insert into lp7 values (7, 'x');
set client_min_messages = debug1;
alter table lp attach partition lp7 for values in (7);
reset client_min_messages;

