# check-world baseline — stock Postgres 19.0

Machine: Apple M4 Max, 14 cores, 36 GB. macOS, meson release build (`scripts/build-upstream.sh`).
Run: `scripts/check-world.sh` (= `meson test`, all suites, 14 processes). Date: 2026-11-30.

| Result | meson tests |
|---|---|
| OK | 364 |
| SKIP | 35 |
| FAIL | 0 |

Wall time: 1630 s (27 min). Not a clean speed number: three agents were compiling Rust
at the same time. Rerun on an idle machine before using it as the speed target.
The main regression suite alone (`scripts/regress.sh`, 243 files) takes about 3 min.

No test fails on stock, so there is no known-bad list. A meson "test" is one suite run
(e.g. all 243 regression files are one entry) or one TAP file.

## Skipped (35)
Skipped because they need `PG_TEST_EXTRA` (ldap, ssl, kerberos, xid_wraparound, …) or
software we didn't install. We have to pass what stock passes here; turn these on later.

- authentication/005_sspi
- authentication/007_pre_auth
- ldap/001_auth
- ldap/002_bindpasswd
- ldap/003_ldap_connection_param_lookup
- ldap_password_func/001_mutated_bindpasswd
- libpq-oauth/001_oauth
- libpq/004_load_balance_dns
- libpq/005_negotiate_encryption
- oauth_validator/001_server
- oauth_validator/002_client
- recovery/035_standby_logical_decoding
- recovery/041_checkpoint_at_promote
- recovery/044_invalidate_inactive_slots
- recovery/046_checkpoint_logical_slot
- recovery/047_checkpoint_physical_slot
- recovery/050_redo_segment_missing
- recovery/057_snapshot_commit_race
- ssl/001_ssltests
- ssl/002_scram
- ssl/003_sslinfo
- ssl/004_sni
- test_autovacuum/001_parallel_autovacuum
- test_misc/005_timeouts
- test_misc/006_signal_autovacuum
- test_misc/007_catcache_inval
- test_misc/010_index_concurrently_upsert
- test_misc/011_lock_stats
- test_saslprep/001_saslprep_ranges
- test_slru/001_multixact
- worker_spi/002_worker_terminate
- xid_wraparound/001_emergency_vacuum
- xid_wraparound/002_limits
- xid_wraparound/003_wraparounds
- xid_wraparound/004_notify_freeze
