# pgbench baseline — stock Postgres 19.0

Machine: Apple M4 Max, 14 cores, 36 GB. Stock server from `scripts/stock-server.sh`
(default config, Unix socket). Scale 100. Script: `scripts/bench-pgbench.sh [port] [host] [secs]`.

**Provisional:** 3-second runs while three agents were compiling. The real baseline
is 60-second runs on an idle machine (P0-6).

| mode | clients | tps | avg latency ms |
|---|---|---|---|
| tpcb | 1 | 3450 | 0.290 |
| tpcb | 8 | 10137 | 0.789 |
| tpcb | 32 | 19581 | 1.634 |
| select-only | 1 | 31425 | 0.032 |
| select-only | 8 | 151312 | 0.053 |
| select-only | 32 | 200134 | 0.160 |

## ours vs stock (2026-12-14)

Same machine, both release builds, same config: stock initdb data dirs with the default
`postgresql.conf` (`shared_buffers` 128MB, `fsync` on, `synchronous_commit` on,
`wal_sync_method` open_datasync, `max_connections` 100, data checksums on). Stock:
`scripts/stock-server.sh start 54391`; ours: `cargo build --release -p server` then
`scripts/ferro-server.sh start 54392`. Scale 100 (`pgbench -i -s 100`: stock 9.2 s, ours
18.6 s). 30-second runs, `-c N -j N`, Unix socket, alternating stock/ours, each pair twice
(select-only a third time, warm); the table has the best run of each. Load average is the
1-minute value before/after the run: another agent was running TAP tests, so the machine
was busy (load 7-43 on 14 cores) and stock's own runs vary up to 2-4x (tpcb c=1 1186 vs
2137; select-only c=1 8293 / 41665 / 19257). Treat ratios as ±2x; the gaps below are larger.

| mode | clients | stock tps | ours tps | ours/stock | load (stock run, ours run) |
|---|---|---|---|---|---|
| tpcb | 1 | 2137 | 846 | 0.40 | 14.8, 19.5 |
| tpcb | 8 | 10953 | 2406 | 0.22 | 15.9, 8.8 |
| tpcb | 32 | 22963 | 2646 | 0.12 | 7.4, 30.5 |
| select-only | 1 | 41665 | 3756 | 0.09 | 22.1, 12.3 |
| select-only | 8 | 177376 | 42348 | 0.24 | 8.5, 10.7 |
| select-only | 32 | 200416 | 71188 | 0.36 | 10.9, 32.4 |

Ours tpcb is flat from 8 to 32 clients (2.4k → 2.6k): writers serialize. Ours select-only
c=1 rose run by run (687 → 2070 → 3756, and 8543 during a profile): the first reads after
tpcb set hint bits and prune pages, which logs WAL, and our read-only commits then fsync it
(stock does not wait for WAL at a commit without an xid).

### Profiles (`sample <pid>`, ours, share of the session threads' samples)

- **tpcb c=1:** 49% in the commit's WAL flush: `open()` of the WAL segment 26% (P5-2),
  `pwrite` 19%, `fdatasync` 3.5%. Parse/plan 17%, execution 13%.
- **tpcb c=32:** 73% waiting on mutexes. WAL mutex (`Buffers::with_wal`, held across the
  write and fsync) 26%: `Buffers::log` 15%, `flush_wal` 5%, `Cluster::log` 5%. Transaction
  state mutex (`Transam`) 39%: `snapshot_for` 20%, `reset_xmin` 11%, `set_in_commit` 5%,
  `assign_xid` 3%; `assign_xid` holds it while taking the WAL mutex (`begin_writing`, CLOG
  page records), so every snapshot waits behind a commit's fsync (P5-6, P5-7).
- **select-only c=32:** 91% waiting on mutexes (sampling 40 threads exaggerates this):
  `Transam` in `finish_xact` (`forget_xmin`) 52%; WAL mutex 39% (eviction `flush_wal` 14%,
  hint-bit FPI `save_for_hint` 13%, `Buffers::log` 8%, read-only commit flush 4%; plus
  `wal_open()` takes it on every commit) (P5-6, P5-7).
- **select-only c=1:** 85% busy (15% waiting for the client). Parse/analyze/plan 39% for a
  one-row PK lookup; GUC reads by name (`Guc::lookup` binary search + `memcmp`) 12%;
  `clientenc::Conv::new` → `encoding_by_name` per query 6%; `CatalogSnapshot::tablespace_page_costs`
  scanning `pg_tablespace` per query 6%; `Cluster::locator` re-reading `pg_filenode.map`
  from disk (`RelMap::read`) 4.6%; `prune_opt` copying the heap page into a fresh 8 KB box
  per fetched row 4.5%; buffer misses (`pread`) 7.5% (P5-8, P5-9, P5-13).

## Linux (Docker on M4 Mac, arm64) 2026-12-15

`scripts/linux-check.sh bench` (`scripts/linux-bench.sh`): both servers in the same container
(Ubuntu 26.04, linux/arm64, `--cpus 6`, Docker VM on the Mac; data dirs on the container's own
filesystem), stock initdb data dirs with the default config, scale 100, 30-second runs, Unix
socket, alternating stock/ours, two rounds, best run of each; ours is a release build. **Absolute
numbers are a VM on a shared Mac** (fsync goes to the VM's virtual disk, other work was running):
read the ratios, not the tps.

| mode | clients | stock tps | ours tps | ours/stock |
|---|---|---|---|---|
| tpcb | 1 | 1507 | 1213 | 0.80 |
| tpcb | 8 | 6544 | 3186 | 0.49 |
| select-only | 8 | 257220 | 75813 | 0.29 |

Compared with the macOS ratios above (tpcb c=1 0.40, c=8 0.22, select-only c=8 0.24, a busy
machine, ±2x): the commit path is relatively cheaper on Linux (tpcb c=1 0.80: no `open()` of
the WAL segment on every commit, `fdatasync` instead of F_FULLFSYNC-class costs), select-only is
about the same (0.29), and tpcb c=8 is still limited by the writer serialization (P5-6/P5-7).
