-- WAL records of a DML workload, record for record (P2-81): resource
-- manager, record type, block references (relations by name), whether a
-- block has a full-page image, description; xids, LSNs, OIDs and times
-- masked.
create extension pg_walinspect;
create function blkrefs(s text) returns text language plpgsql as $$
declare r text[];
begin
  if s is null then return ''; end if;
  for r in select regexp_matches(s, 'rel (\d+)/(\d+)/(\d+)', 'g') loop
    s := replace(s, 'rel ' || r[1] || '/' || r[2] || '/' || r[3], 'rel ' || coalesce(
      pg_filenode_relation(case when r[1]::oid = 1663 then 0 else r[1]::oid end, r[3]::oid)::text, '?'));
  end loop;
  return s;
end $$;
select pg_current_wal_lsn() as l0 \gset
-- (no TOAST tables: their creation differs, see BACKLOG P2-81b)
create table t (a int primary key, b int, c int) with (autovacuum_enabled = off);
create index t_c on t (c);
insert into t select g, g, g from generate_series(1, 20) g;
create table m (a int, b int) with (autovacuum_enabled = off);
-- the catalog rows' hint bits set now, by both servers' scans (ours read
-- the catalogs differently: P2-81b)
select count(*) > 0 from pg_class;
select count(*) > 0 from pg_attribute;
select count(*) > 0 from pg_index;
select count(*) > 0 from t;
checkpoint;
select pg_current_wal_lsn() as l1 \gset
update t set b = -1 where a = 1;
update t set a = 100 where a = 2;
update t set c = -3 where a = 3;
delete from t where a = 4;
begin;
select a from t where a = 5 for update;
select a from t where a = 6 for share;
select a from t where a = 7 for key share;
commit;
begin;
insert into t values (200, 200, 200);
rollback;
begin;
insert into t values (201, 201, 201);
savepoint s;
insert into t values (202, 202, 202);
rollback to s;
update t set b = 0 where a = 201;
commit;
copy m from stdin;
1	1
2	2
3	3
\.
insert into m select g, g from generate_series(1, 700) g;
vacuum (truncate false) t;
vacuum (truncate false) m;
checkpoint;
update t set b = -8 where a = 8;
insert into m values (0, 0);
select pg_current_wal_lsn() as l2 \gset
select resource_manager, record_type, blkrefs(block_ref) as blocks, fpi_length > 0 as fpi,
       regexp_replace(regexp_replace(regexp_replace(description,
         '\d{4}-\d\d-\d\d \d\d:\d\d:\d\d(\.\d+)?[-+]\d\d(:\d\d)?', 'TS', 'g'),
         '(xmax|snapshotConflictHorizon|nextXid|latestCompletedXid|oldestRunningXid|xid|oid|redo|subxacts)(:? )[0-9A-F/:]+', '\1\2X', 'g'),
         -- ponytail: no invalidation messages in our WAL yet (P2-81b)
         '(; relcache init file inval.*)?; inval msgs:.*$', '') as description
  from (select *, lag(record_type) over (order by start_lsn) as prev
          from pg_get_wal_records_info(:'l1', :'l2')) r
 -- (Standby INVALIDATIONS: P2-81b; a bgwriter's RUNNING_XACTS comes at
 -- any time)
 where not (resource_manager = 'Standby' and (record_type = 'INVALIDATIONS'
            or (record_type = 'RUNNING_XACTS' and prev is distinct from 'CHECKPOINT_REDO')))
 order by start_lsn;
-- Standby LOCK records (P2-81c): where a relation's AccessExclusiveLock is
-- first taken, and the transactions' end records (DDL's other records
-- differ: P2-81b)
create table d1 (a int) with (autovacuum_enabled = off);
create table d2 (a int) with (autovacuum_enabled = off);
create table d3 (a int) with (autovacuum_enabled = off);
create table d4 (a int) with (autovacuum_enabled = off);
insert into d4 select generate_series(1, 1000);
select pg_current_wal_lsn() as l3 \gset
begin;
lock table d1 in access exclusive mode;
lock table d1 in access exclusive mode;
lock table d2 in share mode;
commit;
truncate d2;
alter table d3 alter column a type bigint;
delete from d4 where a > 10;
vacuum d4;
begin;
savepoint s;
lock table d4;
rollback to s;
lock table d4;
commit;
begin;
drop table d2;
rollback;
drop table d1;
select pg_current_wal_lsn() as l4 \gset
select resource_manager, record_type,
       case when record_type = 'LOCK' then
         (select string_agg(coalesce((select relname from pg_class where oid = m[1]::oid), '?'), ' ')
            from regexp_matches(description, 'rel (\d+)', 'g') m) end as locks
  from pg_get_wal_records_info(:'l3', :'l4')
 where resource_manager in ('Standby', 'Transaction')
   and record_type not in ('RUNNING_XACTS', 'INVALIDATIONS')
 order by start_lsn;
-- first touches: blocks first referenced after a checkpoint's redo point
-- without a full-page image, by record type (stock: only records that
-- initialize the page)
select '-- imageless first touches';
with redo as (
  select start_lsn as redo from pg_get_wal_records_info(:'l0', :'l2')
   where resource_manager = 'XLOG' and record_type in ('CHECKPOINT_REDO', 'CHECKPOINT_SHUTDOWN')
), b as (
  select *, (select count(*) from redo where redo <= start_lsn) as epoch
    from pg_get_wal_block_info(:'l0', :'l2', false)
), n as (
  select *, row_number() over (partition by epoch, reltablespace, reldatabase, relfilenode,
                                            relforknumber, relblocknumber
                               order by start_lsn, block_id) as n
    from b
)
select distinct resource_manager, record_type, relforknumber, block_id
  from n where n = 1 and block_fpi_length = 0 and epoch > 0 order by 1, 2, 3, 4;
