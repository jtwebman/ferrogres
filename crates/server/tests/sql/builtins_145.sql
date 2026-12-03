-- P1-182: built-ins that were "not implemented yet"
select pg_char_to_encoding('UTF8'), pg_char_to_encoding('latin1'), pg_char_to_encoding('nope');
select pg_tablespace_location(0), pg_tablespace_location(1663), pg_tablespace_location(1664);
select pg_tablespace_location(1234567);
select pg_settings_get_flags('work_mem'), pg_settings_get_flags('nope'), pg_settings_get_flags(NULL);
select pg_settings_get_flags('enable_seqscan'), pg_settings_get_flags('debug_print_parse');
select count(*) > 20 as ok from pg_config;
select count(*) > 0 as ok, count(*) filter (where error is not null) = 0 as no_err from pg_hba_file_rules;
select count(*) >= 0 as ok from pg_ident_file_mappings;
select count(*) >= 0 as ok from pg_file_settings;
select count(*) >= 0 as ok from pg_prepared_xacts;
select type, count(*) > 0 as ok from pg_wait_events
  where type <> 'InjectionPoint' group by type order by type collate "C";
select oldest_multixact is null as null_result from pg_get_multixact_stats();
select pg_replication_origin_create('regress_' || repeat('a', 505));
select count(*) >= 0 as ok from pg_aios;
select count(*) >= 0 as ok from pg_shmem_allocations;
-- timestamp / timestamptz / date cross-type comparisons, scalar and ANY
set timezone = 'UTC';
select '2000-01-01'::timestamp = '2000-01-01 00:00 UTC'::timestamptz as eq,
       '2000-01-01'::timestamp < '2000-01-02 00:00 UTC'::timestamptz as lt,
       '2000-01-02 00:00 UTC'::timestamptz >= '2000-01-01'::timestamp as ge,
       '2000-01-01'::date < '2000-01-02 00:00 UTC'::timestamptz as dlt,
       '2000-01-02 00:00 UTC'::timestamptz > '2000-01-01'::date as tgd;
select '2000-01-01'::timestamp = any (array['2000-01-01 00:00 UTC'::timestamptz, '2010-01-01 UTC']) as any_eq,
       '2000-01-01'::timestamp < all (array['2000-01-01 00:00 UTC'::timestamptz, '2010-01-01 UTC']) as all_lt,
       '2000-01-01'::timestamptz = any (array['2000-01-01'::timestamp]) as any_tz,
       '2000-01-01'::date = any (array['2000-01-01 00:00 UTC'::timestamptz]) as any_date;
select timestamp_cmp_timestamptz('2000-01-01', '2000-01-02 00:00 UTC'),
       timestamptz_cmp_timestamp('2000-01-02 00:00 UTC', '2000-01-01'),
       timestamp_eq_timestamptz('2000-01-01', '2000-01-01 00:00 UTC');
-- record_send
select record_send(row(1, 'a'::text, null));
