-- P1-391: pg_stat_autovacuum_scores / pg_stat_get_autovacuum_scores; every statement matches stock.
create table avs_dead (a int, b text) with (autovacuum_enabled = false);
insert into avs_dead select g, 'x' from generate_series(1, 1000) g;
delete from avs_dead where a <= 400;
create table avs_ins (a int) with (autovacuum_enabled = false);
insert into avs_ins select generate_series(1, 5000);
create table avs_idle (a int) with (autovacuum_enabled = false, autovacuum_vacuum_insert_threshold = -1);
insert into avs_idle select generate_series(1, 10);
create temp table avs_temp (a int);
select pg_sleep(2.5);
select pg_stat_clear_snapshot();
select relname, schemaname, round(score::numeric, 2) score, round(xid_score::numeric, 6) xid_score, mxid_score,
       round(vacuum_score::numeric, 2) vacuum_score, round(vacuum_insert_score::numeric, 2) vacuum_insert_score,
       round(analyze_score::numeric, 2) analyze_score, do_vacuum, do_analyze, for_wraparound
  from pg_stat_autovacuum_scores where relname like 'avs%' order by relname;
select count(*) > 0 as has_toast, bool_and(analyze_score = 0) from pg_stat_autovacuum_scores where relname like 'pg_toast%';
select count(*) from pg_stat_get_autovacuum_scores() where oid = 'avs_temp'::regclass;
select relname from pg_stat_autovacuum_scores where relname like 'pg_class' or relname = 'pg_statistic';
