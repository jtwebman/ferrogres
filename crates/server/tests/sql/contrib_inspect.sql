create extension tcn;
create extension pgrowlocks;
create extension pg_freespacemap;
create extension pg_walinspect;

-- tcn: key columns in index order, quoting, NULL, the channel argument
create table tt (a int, "b""q" text, c int, primary key (c, a)) with (autovacuum_enabled = off);
create trigger tcn_t after insert or update or delete on tt
  for each row execute function triggered_change_notification('ch');
create table tt2 (k text primary key) with (autovacuum_enabled = off);
create trigger tcn_t after insert on tt2
  for each row execute function triggered_change_notification();
create table np (a int);
create trigger tcn_t after insert on np
  for each row execute function triggered_change_notification();
create trigger tcn_b before insert on tt2
  for each row execute function triggered_change_notification();
listen ch;
listen tcn;
select pg_current_wal_lsn() as l1 \gset
insert into tt values (1, 'x', 2);
update tt set "b""q" = 'y';
delete from tt;
insert into tt2 values ('it''s');
insert into np values (1);
drop trigger tcn_b on tt2;

-- pgrowlocks
create table rl (a int primary key, b int) with (autovacuum_enabled = off);
insert into rl values (1, 2), (3, 4);
select * from pgrowlocks('rl');
begin;
select a from rl where a = 1 for key share;
select locked_row, multi, modes, array_length(xids, 1), array_length(pids, 1) from pgrowlocks('rl');
savepoint s;
select a from rl where a = 1 for update;
select locked_row, multi, modes, array_length(xids, 1) from pgrowlocks('rl');
rollback;
begin;
update rl set b = 11 where a = 3;
select locked_row, multi, modes from pgrowlocks('rl');
update rl set a = 10 where a = 3;
select locked_row, multi, modes from pgrowlocks('rl');
rollback;
create view rlv as select * from rl;
select * from pgrowlocks('rlv');
create table rlp (a int) partition by list (a);
select * from pgrowlocks('rlp');
select * from pgrowlocks('nonexistent');

-- pg_freespacemap
create table fs (a int, b text) with (autovacuum_enabled = off);
insert into fs select g, repeat('x', 500) from generate_series(1, 100) g;
select blkno, avail from pg_freespace('fs') order by 1;
vacuum fs;
select blkno, avail from pg_freespace('fs') order by 1;
delete from fs where a > 50;
vacuum fs;
select blkno, avail from pg_freespace('fs') order by 1;
select pg_freespace('fs', 0), pg_freespace('fs', 1000);
select pg_freespace('fs', -1);
select pg_freespace('fs_a_idx', 0);
select pg_freespace('rlv', 0);

-- pg_walinspect (LSNs, xids and file numbers differ between the servers)
\set VERBOSITY terse
select pg_current_wal_lsn() as l2 \gset
select (l.l2 - l.l1) > 0 as moved from (select :'l2'::pg_lsn as l2, :'l1'::pg_lsn as l1) l;
select resource_manager, record_type, main_data_length, block_ref is not null as has_refs
  from pg_get_wal_records_info(:'l1', :'l2')
 where block_ref ~ ('rel \d+/\d+/(' || pg_relation_filenode('tt') || '|' || pg_relation_filenode('tt2')
                    || '|' || pg_relation_filenode('np') || ') fork') order by start_lsn;
select count(*) filter (where count > 0) > 0 as some, count(*) as rmgrs
  from pg_get_wal_stats(:'l1', :'l2', false);
select count(*) as heap_inserts from pg_get_wal_stats(:'l1', :'l2', true)
 where "resource_manager/record_type" = 'Heap/INSERT' and count >= 3;
select block_id, relforknumber, relblocknumber, record_type, block_data_length,
       block_data is not null as has_data
  from pg_get_wal_block_info(:'l1', :'l2')
 where resource_manager = 'Heap' and relfilenode in (pg_relation_filenode('tt'), pg_relation_filenode('tt2'), pg_relation_filenode('np')) order by start_lsn, block_id;
select i.resource_manager, i.record_type, i.start_lsn = r.start_lsn as same
  from (select min(start_lsn) as start_lsn from pg_get_wal_records_info(:'l1', :'l2')
         where resource_manager = 'Heap' and record_type = 'INSERT') r,
       pg_get_wal_record_info(r.start_lsn) i;
select * from pg_get_wal_record_info('0/0');
select * from pg_get_wal_records_info(:'l2', :'l1');
select * from pg_get_wal_stats('FFFFFFFF/FFFFFFFE', 'FFFFFFFF/FFFFFFFF');

-- pg_logicalinspect: file name validation and privileges
create extension pg_logicalinspect;
select pg_get_logical_snapshot_info('0-40796E18.foo');
select pg_get_logical_snapshot_info('0--40796E18.snap');
select pg_get_logical_snapshot_info('-1--40796E18.snap');
select pg_get_logical_snapshot_info('0/40796E18.foo.snap');
select pg_get_logical_snapshot_info('0/40796E18.snap');
select pg_get_logical_snapshot_info('');
select pg_get_logical_snapshot_info(NULL);
select pg_get_logical_snapshot_info('../snapshots');
select pg_get_logical_snapshot_info('../snapshots/0-40796E18.snap');
select pg_get_logical_snapshot_meta('0-40796E18.foo');
select pg_get_logical_snapshot_meta('0-40796E18.foo.snap');
select pg_get_logical_snapshot_meta('0/40796E18.snap');
select pg_get_logical_snapshot_meta('');
select pg_get_logical_snapshot_meta(NULL);
select pg_get_logical_snapshot_meta('../snapshots');
select has_function_privilege('pg_read_server_files', 'pg_get_logical_snapshot_info(text)', 'EXECUTE');
select has_function_privilege('public', 'pg_get_logical_snapshot_meta(text)', 'EXECUTE');
