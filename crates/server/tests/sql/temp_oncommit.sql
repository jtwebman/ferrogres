-- P1-207: ON COMMIT DELETE ROWS / DROP on partitioned and inherited temp
-- tables, through commit, rollback and savepoints.

-- partitioned DELETE ROWS: partitions emptied, parent has no storage
begin;
create temp table pt (a int) partition by list (a) on commit delete rows;
create temp table pt1 partition of pt for values in (1) on commit delete rows;
create temp table pt2 partition of pt for values in (2) on commit preserve rows;
insert into pt values (1), (2);
commit;
select * from pt order by a;
insert into pt values (1);
commit;
select * from pt order by a;
-- a later transaction's rows go too
insert into pt values (1);
select * from pt order by a;
select * from pt order by a;
drop table pt;

-- DROP on a partitioned parent takes its partitions, whatever theirs
begin;
create temp table pd (a int) partition by list (a) on commit drop;
create temp table pd1 partition of pd for values in (1) on commit delete rows;
create temp table pd2 partition of pd for values in (2) on commit drop;
insert into pd values (1), (2);
commit;
select relname from pg_class where relname ~ '^pd' order by relname;

-- DROP on a partition only
begin;
create temp table pp (a int) partition by list (a) on commit delete rows;
create temp table pp1 partition of pp for values in (1) on commit preserve rows;
create temp table pp2 partition of pp for values in (2) on commit drop;
insert into pp values (1), (2);
commit;
select * from pp order by a;
select relname from pg_class where relname ~ '^pp' order by relname;
drop table pp;

-- inheritance: DROP on the parent takes the child (cascade, quietly)
begin;
create temp table ih (a int) on commit drop;
create temp table ih1 () inherits (ih) on commit delete rows;
insert into ih1 values (1);
commit;
select relname from pg_class where relname ~ '^ih' order by relname;

-- inheritance: DROP on the child, DELETE ROWS on the parent
begin;
create temp table ic (a int) on commit delete rows;
create temp table ic1 () inherits (ic) on commit drop;
insert into ic values (1);
insert into ic1 values (2);
commit;
select * from ic;
select relname from pg_class where relname ~ '^ic' order by relname;
drop table ic;

-- rollback: the tables never existed, nothing to do at the next commit
begin;
create temp table rb (a int) partition by list (a) on commit drop;
create temp table rb1 partition of rb for values in (1) on commit delete rows;
insert into rb values (1);
rollback;
select relname from pg_class where relname ~ '^rb' order by relname;
begin;
select 1;
commit;

-- savepoints: rolled back creation is forgotten, released one acts
begin;
create temp table sp (a int) partition by list (a) on commit delete rows;
savepoint s1;
create temp table sp1 partition of sp for values in (1) on commit delete rows;
insert into sp values (1);
rollback to s1;
create temp table sp2 partition of sp for values in (2) on commit delete rows;
savepoint s2;
insert into sp values (2);
release s2;
commit;
select * from sp;
select relname from pg_class where relname ~ '^sp' order by relname;
begin;
savepoint s3;
create temp table spd (a int) on commit drop;
release s3;
commit;
select relname from pg_class where relname = 'spd';
drop table sp;

-- a failed transaction keeps the rows of a DELETE ROWS table
create temp table keep (a int) on commit delete rows;
begin;
insert into keep values (1);
select 1/0;
commit;
select * from keep;

-- ON COMMIT and foreign keys
begin;
create temp table fk1 (a int primary key) on commit delete rows;
create temp table fk2 (a int references fk1) on commit preserve rows;
commit;
begin;
create temp table fk3 (a int primary key) on commit delete rows;
create temp table fk4 (a int references fk3) on commit delete rows;
insert into fk3 values (1);
insert into fk4 values (1);
commit;
select * from fk4;

-- function-style calls skip pg_temp, as functions do
create domain pg_temp.nonempty as text check (value <> '');
select nonempty('');
select pg_temp.nonempty('x');

-- PREPARE TRANSACTION after temp objects
begin;
select * from keep;
prepare transaction 'p1';
begin;
create function pg_temp.f() returns int as 'select 1' language sql;
prepare transaction 'p2';
create function pg_temp.f() returns int as 'select 1' language sql;
begin;
drop function pg_temp.f();
prepare transaction 'p3';
begin;
lock keep;
prepare transaction 'p4';
begin;
select 1;
prepare transaction 'p5';
