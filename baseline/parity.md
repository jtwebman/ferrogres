# Parity with stock Postgres (P5-32)

Target: 1.0x stock, judged on Linux. Measured in the Linux arm64 container (`scripts/linux-check.sh bench`,
Ubuntu 26.04, `--cpus 6` of the Docker VM's 8 CPUs / 16 GB, data dirs on the container filesystem), stock and
ours side by side in the same container, stock initdb data dirs, default config, ours a release build
(`cargo build --release`, no LTO). Source: slice a main at 17d9b979, 2026-12-15/16; slice b (the tables below) main at dcb21175 (P5-49, own allocator), 2026-12-17.
**Load:** the Mac host was busy with another agent (load average 17-21 on 14 cores for all runs), and the VM
shares it, so only the ratios mean anything. Runs alternate stock/ours.
macOS column: the latest figure in BACKLOG done notes (busy machine, +-2x; older than the Linux column).

## P5-100 (2026-12-19, after P5-88c..P5-97)

Same method as P5-93: `scripts/linux-check.sh bench` (stock 54391, ours 54392 side by side, stock-initdb data dirs, default config, alternating
runs), arm64 Linux container (6 of the VM's 8 CPUs), ours `--release`, main at 5dd9f3de (P5-88c, P5-92a/b, P5-36g/h, P5-83, P5-94, P5-85, P5-97, P5-96
included). pgbench scale 100, 30 s, best of 3 rounds, **one `FERRO_BENCH_MODES` mode per run** (each run re-inits both bench databases, which ends
with pgbench's vacuum, so every select-only number is on a freshly vacuumed database); ddl best of 5; TPC-H two full runs (best of 3 each, table
takes the best of 6 per side); tpcb CPU by `baseline/p570/bench.sh 5 10 "1 8"` (its "base" = `build/ferro-base`, the P5-93 binary, so base vs branch
is P5-93 vs P5-100 inside one run); buckets by perf cpu-clock 499 Hz x 20 s (`linux-check.sh profile` ours, `profstock.sh` stock, `buckets.sh`);
Planning Time by the new `baseline/p570/plantime.sh`. One agent only, nothing else of ours running.

**Host conditions.** The Mac was quiet (fseventsd restarted the same day; `drops_pgadmin` and `redis` idle in Docker, nothing else).
Mac load average (1 min) at each step: TPC-H 3.5-4.8 (14:13-14:19, falling); pgbench modes 2.2-5.9 at start/end (14:19-14:50; container load per round:
tpcb c=1 1.5, c=8 4.3-4.7, c=32 8.5-13; select-only c=1 1.4-4.4, c=8 1.5-5.3, c=32 22-35 from pgbench's own threads); bench.sh 5.3 -> 4.0
(14:42-14:49, container load 13.8 in round 1 from the build, then 1.9-5.4); ddl 1.8-1.5 (14:50-14:53, again 15:19-15:21); Planning Time 1.3 (14:53);
profiles/buckets 1.5-2.5 (14:54-15:16). Docker VM: swap 0/3072 MiB, `pswpin`/`pswpout` 0 at the end (and no swap in use at the start), 10-12 GB buff/cache.
Load was lower than P5-93's (3-7). **A visible difference to P5-93: stock got faster in the VM.** Stock tpcb c=1 now runs 3900-4000 tps and 114 us/xact
(P5-93: 2200 tps, 168 us/xact; P5-32d 173), stock c=8 204 us (245), stock create/drop 0.067-0.069 s (0.103). Ours moved much less (c=1 185 -> 159-165 us,
c=8 unchanged, create/drop 0.093 -> 0.080-0.090). The likely cause is the VM's fsync/IO cost (stock's WAL write path is almost all syscalls), not our code:
so ratios of write-heavy benchmarks are not comparable with P5-93's; read-only and CPU-bound ones are.

### Headline (P5-100 against P5-93)

| benchmark | P5-100 | P5-93 |
|---|---|---|
| TPC-H serial total | **1.02** (9.49 s stock, 9.67 s ours; best of 6 per side) | 1.08 |
| TPC-H default total | **1.00** (5.18 s, 5.19 s) | 1.08 |
| tpcb c=1 tps / CPU (P5-70 method) | 0.81 / **1.39** (114 vs 159-172 us; same run: P5-93 binary 167-196 us) | 1.01 / 1.09 |
| tpcb c=8 tps / CPU (P5-70 method) | 0.97 (best 8662 vs 8516; noise) / **1.24** (204 vs 252-261 us; P5-93 binary 250-267) | 0.75 / 1.13-1.17 |
| tpcb c=32 tps | 0.82 (stock rounds 20872/14077/13921: noise) | 0.93 |
| tpcb CPU by linux-bench.sh c=1 / 8 / 32 | 1.61 / 1.29 / 1.14 | 1.36 / 1.29 / 1.19 |
| select-only c=1 tps / CPU per statement | 0.82 / **1.40** (25 vs 35 us) | 0.74 / 1.52 |
| select-only prepared c=1 tps / CPU | 0.92 / 1.21 | 0.89 / 1.23 |
| select-only c=8 tps / CPU | 0.74 / **1.47** (15 vs 22 us) | 0.72 / 1.47 |
| select-only c=32 tps / CPU | 0.92 / 1.15 | 0.84 / 1.23 |
| 100x create/drop | **1.16-1.34** (0.067-0.069 vs 0.080-0.090 s) | 0.90 |
| \copy SF1 lineitem, no index | 0.96-1.02 | 1.02 |
| \copy with btree on l_orderkey | **1.14-1.17** | 1.13 |

So: **TPC-H reached parity** (serial 1.08 -> 1.02, default 1.08 -> 1.00; Q18 default is the one parallel outlier, below). **Per-statement CPU moved a
little and the buckets did not**: select-only c=1 CPU 1.52 -> 1.40 and tps 0.74 -> 0.82 (ours 35 us/statement against 44; stock 25 against 29),
tpcb c=1 us/xact ours -14% (185 -> 159-165, same run as the P5-93 binary), but c=8 and select-only c=8 are unchanged. The tpcb CPU *ratio* got worse only because
stock got cheaper on this VM today (above). COPY with btree and create/drop did not move (create/drop is a 70-90 ms test; the 0.90 of P5-93 was stock being slower).

### TPC-H SF1 (md5 equal to stock for all 22 queries, 44/44; two full runs, best of 3 each)

Plus a 1-rep check of Q1, Q6, Q18 after the stock cluster was repaired (below): md5 equal. "93" = the P5-93 ratio.

| query | serial stock s | serial ours s | serial ratio | 93 | run1 / run2 | default stock s | default ours s | default ratio | 93 | run1 / run2 |
|---|---|---|---|---|---|---|---|---|---|---|
| Q1 | 2.063 | 2.013 | 0.98 | 1.11 | 0.99/0.97 | 0.748 | 0.740 | 0.99 | 1.10 | 0.99/1.00 |
| Q2 | 0.135 | 0.137 | 1.01 | 0.91 | 0.99/1.01 | 0.125 | 0.139 | 1.11 | 1.07 | 1.11/1.11 |
| Q3 | 0.349 | 0.364 | 1.04 | 1.11 | 1.03/1.04 | 0.162 | 0.158 | 0.98 | 0.95 | 0.98/0.98 |
| Q4 | 0.193 | 0.181 | 0.94 | 0.90 | 0.92/0.94 | 0.091 | 0.075 | 0.82 | 0.83 | 0.84/0.82 |
| Q5 | 0.570 | 0.569 | 1.00 | 0.97 | 1.01/0.99 | 0.225 | 0.242 | 1.08 | 1.20 | 1.07/1.08 |
| Q6 | 0.251 | 0.263 | 1.05 | 1.10 | 1.05/1.06 | 0.125 | 0.106 | 0.85 | 1.06 | 0.84/0.85 |
| Q7 | 0.621 | 0.639 | 1.03 | 1.04 | 1.04/1.03 | 0.274 | 0.295 | 1.08 | 1.20 | 1.06/1.08 |
| Q8 | 0.220 | 0.228 | 1.04 | 1.12 | 1.06/1.02 | 0.112 | 0.129 | 1.15 | 1.31 | 1.17/1.12 |
| Q9 | 1.005 | 1.018 | 1.01 | 1.05 | 1.01/1.01 | 0.651 | 0.461 | 0.71 | 0.78 | 0.70/0.71 |
| Q10 | 0.416 | 0.473 | 1.14 | 1.27 | 1.14/1.13 | 0.177 | 0.207 | 1.17 | 1.20 | 1.17/1.18 |
| Q11 | 0.038 | 0.043 | 1.13 | 1.18 | 1.13/1.13 | 0.039 | 0.049 | 1.26 | 1.29 | 1.28/1.26 |
| Q12 | 0.513 | 0.524 | 1.02 | 1.07 | 1.02/1.02 | 0.196 | 0.172 | 0.88 | 0.91 | 0.88/0.87 |
| Q13 | 0.410 | 0.437 | 1.07 | 1.07 | 1.07/1.07 | 0.247 | 0.282 | 1.14 | 1.19 | 1.14/1.15 |
| Q14 | 0.241 | 0.276 | 1.15 | 1.20 | 1.13/1.15 | 0.134 | 0.127 | 0.95 | 1.08 | 0.93/0.95 |
| Q15 | 0.504 | 0.539 | 1.07 | 1.20 | 1.05/1.08 | 0.253 | 0.255 | 1.01 | 1.12 | 1.01/1.01 |
| Q16 | 0.154 | 0.168 | 1.09 | 1.04 | 1.09/1.08 | 0.079 | 0.095 | 1.20 | 1.19 | 1.20/1.16 |
| Q17 | 0.283 | 0.248 | 0.88 | 0.84 | 0.88/0.72 | 0.284 | 0.247 | 0.87 | 0.76 | 0.87/0.74 |
| Q18 | 0.875 | 0.860 | 0.98 | 1.06 | 0.95/0.98 | 0.848 | 1.044 | 1.23 | 1.36 | 1.01/1.23 |
| Q19 | 0.027 | 0.029 | 1.07 | 1.15 | 1.07/1.11 | 0.022 | 0.020 | 0.91 | 0.84 | 0.95/0.91 |
| Q20 | 0.141 | 0.127 | 0.90 | 0.91 | 0.89/0.90 | 0.147 | 0.130 | 0.88 | 0.89 | 0.85/0.88 |
| Q21 | 0.428 | 0.488 | 1.14 | 1.17 | 1.11/1.14 | 0.206 | 0.193 | 0.94 | 1.09 | 0.92/0.94 |
| Q22 | 0.052 | 0.045 | 0.87 | 0.93 | 0.87/0.85 | 0.030 | 0.020 | 0.67 | 0.68 | 0.66/0.67 |
| total | 9.489 | 9.669 | 1.02 | 1.08 | 1.02/1.02 | 5.175 | 5.186 | 1.00 | 1.08 | 0.96/0.99 (as printed: 5.43/5.23, 5.25/5.22 s) |

Still above 1.05 in both runs: serial Q10 1.13-1.14, Q14 1.13-1.15, Q11 1.13 (40 ms), Q21 1.11-1.14, Q16 1.08-1.09; default Q11 1.26-1.28 (49 ms),
Q16 1.16-1.20, Q10 1.17-1.18, Q8 1.12-1.17, Q13 1.14-1.15, Q2 1.11, **Q18 1.01 then 1.23** (stock itself swung 1.06 -> 0.85 s; ours 1.07 -> 1.04 s,
so this is stock's variance, not a worse plan: P5-94 held). Moved since P5-93: serial Q10 1.27 -> 1.14, Q15 1.20 -> 1.07, Q1 1.11 -> 0.98, Q14 1.20 -> 1.15, Q19 1.15 -> 1.07;
default Q18 1.34/1.95 -> 1.01/1.23, Q8 1.31 -> 1.15, Q5 1.20 -> 1.08, Q7 1.20 -> 1.08, Q15 1.12 -> 1.01, Q21 1.09 -> 0.94, Q6 1.06 -> 0.85.

**Planning Time** (`explain (summary)`, `baseline/p570/plantime.sh`, ms; cold = best of 5 fresh psql sessions, warm = best of 9 repeats in one session; P5-96 before in parens):

| query | stock cold / warm | ours cold / warm | ratio warm | P5-96 ours before (warm) |
|---|---|---|---|---|
| Q8 | 0.98 / 0.52 | 3.01 / 2.69 | 5.2x | 2.87 (7.60 before the fix) |
| Q5 | 0.68 / 0.41 | 2.78 / 2.52 | 6.1x | 2.73 (5.99) |
| Q9 | 0.91 / 0.61 | 3.59 / 3.41 | 5.6x | 3.73 (7.07) |

Confirms P5-96 (7.6 -> 2.9 ms); nothing more has landed since (P5-99 is the next step). It costs 2.2-3.0 ms per planned execution of these 5-9-table queries.

### pgbench scale 100, 30 s, best of 3 rounds (`linux-bench.sh pgbench`, one mode per run; CPU = server us per transaction/statement, minimum over rounds)

| mode | clients | stock tps | ours tps | ratio | 93 | stock cpu | ours cpu | cpu ratio | 93 cpu ratio |
|---|---|---|---|---|---|---|---|---|---|
| tpcb | 1 | 3907 | 2696 | 0.69 | 1.01 | 114 | 183 | 1.61 (biased) | 1.36 |
| tpcb | 8 | 11796 | 6368 | 0.54 | 0.75 | 202 | 260 | 1.29 (biased) | 1.29 |
| tpcb | 32 | 20872 | 17111 | 0.82 | 0.93 | 161 | 183 | 1.14 (biased) | 1.19 |
| select-only | 1 | 22149 | 18209 | 0.82 | 0.74 | 25 | 35 | 1.40 | 1.52 |
| select-only -M prepared | 1 | 26184 | 23972 | 0.92 | 0.89 | 19 | 23 | 1.21 | 1.23 |
| select-only | 8 | 332791 | 244775 | 0.74 | 0.72 | 15 | 22 | 1.47 | 1.47 |
| select-only | 32 | 254840 | 233202 | 0.92 | 0.84 | 20 | 23 | 1.15 | 1.23 |

tpcb tps swings 2x between rounds on stock itself (c=8 stock 5334-11796, c=32 13921-20872): ignore the tpcb tps ratios. The biased CPU column of
`linux-bench.sh` (P5-90) still counts only ours' all-thread CPU against stock's backends+postmaster children and is higher than the fair method below.

### tpcb CPU per transaction, fair method (`baseline/p570/bench.sh 5 10 "1 8"`, us/xact incl. background processes, min over 5 rounds)

| clients | stock | ours P5-93 binary (base) | ours P5-100 (branch) | ratio now | ratio 93 |
|---|---|---|---|---|---|
| 1 | 114 | 167 (typical 184-196) | 159 (typical 164-172) | 1.39 | 1.09 (168 vs 183-185) |
| 8 | 204 | 250 (typical 262-267) | 252 (typical 253-261) | 1.24 | 1.13-1.17 (245 vs 277-286) |

Ours c=1 dropped ~10-14% (P5-88c's per-message trims, P5-36g/h); c=8 did not move. Stock's own cost fell 32% (c=1) and 17% (c=8) against P5-93.

### Create/drop and COPY (`linux-bench.sh ddl 5`, two runs)

| test | stock s | ours s | ours/stock | 93 |
|---|---|---|---|---|
| 100x create table + drop | 0.069 / 0.067 | 0.080 / 0.090 | 1.16 / 1.34 | 0.90 |
| \copy SF1 lineitem, no indexes | 4.816 / 4.566 | 4.615 / 4.666 | 0.96 / 1.02 | 1.02 |
| same with btree on l_orderkey | 6.539 / 6.528 | 7.665 / 7.454 | 1.17 / 1.14 | 1.13 |

### Per-transaction buckets (tpcb, perf cpu-clock 499 Hz x 20 s, us per transaction; stock = backends only, ours = all threads)

Under perf: c=1 stock 3929 tps, ours 1831 tps; c=8 stock 12833 tps, ours 10383 tps (stock redone after repairing its data dir, see "Incident"). Totals are
64.5 vs 109.6 us (1.70x) at c=1 and 106.0 vs 164.9 us (1.56x) at c=8 (P5-93: 82.3 vs 136.9 = 1.66x, 123.1 vs 192.2 = 1.56x; stock was cheaper today,
see Host conditions). Ratio columns next to P5-93's.

| bucket | c=1 stock | c=1 ours | ratio | 93 | c=8 stock | c=8 ours | ratio | 93 |
|---|---|---|---|---|---|---|---|---|
| plan | 15.9 | 28.7 | 1.81 | 1.66 | 25.0 | 36.2 | 1.45 | 1.33 |
| exec (run) | 17.6 | 26.3 | 1.49 | 1.62 | 23.0 | 36.8 | 1.60 | 1.66 |
| analyze | 6.8 | 11.8 | 1.74 | 1.96 | 11.4 | 19.8 | 1.74 | 1.82 |
| exec_init | 3.3 | 7.9 | **2.39** | 2.55 | 4.7 | 12.9 | **2.74** | 2.59 |
| parse | 5.5 | 7.9 | 1.44 | 1.5 | 11.5 | 10.2 | 0.89 | 0.89 |
| rewrite | 0.9 | 1.6 | 1.78 | 2.1 | 1.1 | 2.3 | 2.09 | 3.2 |
| simple_query_other | 2.3 | 7.6 | **3.3** | 2.7 | 4.8 | 13.5 | **2.8** | 3.0 |
| prepare_other + other(session) vs stock other(postgres) | 1.9 | 9.4 | **4.9** | 3.3 | 3.9 | 15.4 | **3.9** | 4.1 |
| commit + wal_flush + start_xact | 3.7 | 4.9 | 1.32 | 1.0 | 8.1 | 10.0 | 1.23 | 1.2 |
| recv + send | 2.1 | 1.3 | 0.62 | 0.6 | 8.1 | 5.2 | 0.64 | 0.72 |
| evict + read_block | 2.4 | 2.2 | 0.92 | 0.8 | 2.7 | 2.7 | 1.0 | 0.88 |
| exec_end (stock only) | 1.9 | | | | 1.8 | | | |
| sampled total | 64.5 | 109.6 | 1.70 | 1.66 | 106.0 | 164.9 | 1.56 | 1.56 |

Absolute (ours - stock, us/xact): c=1 plan +12.8, exec +8.7, session/prepare_other +7.5, simple_query_other +5.3, analyze +5.0, exec_init +4.6;
c=8 plan +11.2, exec +13.8, session/prepare_other +11.5, simple_query_other +8.7, analyze +8.4, exec_init +8.2. P5-88c/P5-36g/h trims
are not visible in the bucket ratios (plan/exec_init/analyze/simple_query_other within the sampler's noise of P5-93, session/prepare_other bucket grew
in ratio because stock's `other` shrank); the c=1 gain shows only in the total CPU above.

### Gap list (ranked by ratio times how common the workload is; everything above 1.05x)

1. **Per-statement CPU on the simple read/write path**: select-only CPU/statement 1.40 (c=1), 1.47 (c=8), 1.15 (c=32), tps 0.74-0.92; tpcb CPU/xact 1.24-1.39.
   Buckets above (exec_init 2.4-2.7x, simple_query_other 2.8-3.3x, session/prepare_other 3.9-4.9x, analyze 1.7x, plan 1.5-1.8x, exec 1.5-1.6x).
   -> **P5-88** (exec_init, session/prepare_other, simple_query_other: +17.4 us per xact at c=1, +28.4 at c=8), **P5-36** (plan + analyze: +17.8 / +19.6 us),
   Fresh-vacuum select-only profile below: planning is 30% of the statement.
2. **create/drop 1.16-1.34** (a 70-90 ms test; stock's got cheaper, ours not): new task P5-NEW-p5-100-1 (profile below: `Writer::insert` 44%, catalog btree inserts 28%, 12% in one libc routine).
3. **Planning of many-table joins: Q8/Q5/Q9 2.5-3.4 ms vs stock 0.4-0.6 (5-6x warm)**; Q8 default 1.12-1.17, Q16 default 1.16-1.20, Q11 default 1.26-1.28 (49 ms),
   Q10 1.14-1.18, Q13 default 1.14: planning shares of 0.5-3 ms in 40-130 ms queries. -> **P5-99** (join search), P5-36 (Q11/Q16 ~0.4 ms vs 0.1).
4. **TPC-H serial Q10 1.14, Q14 1.15, Q21 1.14, Q11 1.13** (scan-heavy: lineitem filtered scan, `bpchar_eq`) -> **P5-87** / **P5-92** (P5-92 note below); default Q10 1.17.
5. **COPY into an indexed table 1.14-1.17** (P5-89's <=1.15 target holds only on the better run; CSV parse and btree insert unchanged): P5-89 note, no new task unless it stays above 1.15.
6. tpcb tps ratios: noise (VM fsync; stock swings 2x per round). Plain COPY 0.96-1.02, prepared select-only 1.21 (parse+plan share), default Q18 (1.01-1.23, stock variance) need no task.

At or under 1.05 (both runs): serial Q1, Q2, Q3, Q4, Q5, Q6, Q7, Q8, Q9, Q12, Q17, Q18, Q20, Q22 (and Q15 1.07, Q13 1.07, Q19 1.07);
default Q1, Q3, Q4, Q6, Q9, Q12, Q14, Q15, Q17, Q19, Q20, Q21, Q22 (Q18 1.01 in run 1).

### Profiles (Linux, `linux-check.sh profile`, perf cpu-clock 499 Hz, frame pointers; percentages of all server samples)

**select-only c=1 on a freshly vacuumed database** (db dropped, pgbench -i with its vacuum, 20 s). `simple_query` 92.4%: `prepare_full` 51.5%
(`plan_with` 30.2%; `analyze_stmt` 9.5%; `raw_parser` 5.5%); execution `stream_plan` 22.8% (`run_datums` 19.7%: `IndexScanNode::next` 12.1%, `BtScan::first` 7.3%),
`exec::init` 4.7% (`IndexScanNode::new` 3.3%). **`prune_opt_then` is gone from the profile** (was 9.9% after a tpcb run): P5-88a's explanation holds, it was
first-touch pruning of the tpcb leftovers, not a read-path bug. Self costs are flat: `nbtree::compare` 3.0%, libc (malloc/memcpy) ~3%, alloc+dealloc 2.5%,
`plan_level` 1.0%, `Lexer::next_token` 1.0%, `lookup_pin` 0.9%, `expr::compile` 0.9%, `checksum_rows` 0.8%, `errors::stack::too_deep` 0.7% (still a
stack-depth check on the hot path), `rel_scan`/`prepare_scans` 0.6% each. The statement is 30% planner, 10% analyze, 5% parse, 23% execute, 5% executor init
and ~18% elsewhere in `simple_query`/the command loop (message encode/decode, `accept_invalidations`, `Session::hot`): spread over clones and catalog lookups.
The biggest single block is `plan_with` at 30% (P5-31 measured stock at ~3.5 us per simple statement, ours ~10 us).

**tpcb c=1 / c=8:** bucket table above.

**create/drop loop** (`ddl`, 20 s): `create_relation_ext` 56.6% (`Writer::insert` 44.4%: `index_insert` 34.1% -> `nbtree::insert_once` 28.4%; `create_toast` 16.1%;
`define_index_with` 16.1%; `insert_row<PgAttribute>` 15.2%, `<PgClass>` 13.4%), `drop_table` 31.2% (`drop_type_objects` 24.8%, `index_tids` 13.6%). One
libc routine at 0x...a9210 is 12.3% self (a memcpy/memset-sized loop, probably page images or whole-page copies on index insert; symbols stripped, find
the caller with `perf report --no-children -g caller`), `nbtree::compare` 5.7%, alloc/dealloc 5.7%, `HeldMap::find` 1.5%, SipHash 0.7% (`Hasher<Sip13Rounds>`,
some map in the catalog/bufmgr path still on std's hasher). All system catalog btree inserts through `Pool::get`/`read_with` (21.4% inclusive).

### Incident (my mistake, recorded because it cost a rerun)

A `| head -0` in a command line made the shell kill `linux-check.sh`'s docker client while its container kept running, and I started the next container
against the same stock data dir: two postmasters on `stock-54391` for about 10 s (their PID namespaces both showed pid 21, so the pid file check did not stop
it). The cluster came back with `could not open file "pg_subtrans/01F0"` and "page is not marked all-visible but visibility map bit is set" in the `bench`
database; the first stock tpcb c=1/c=8 profiles taken in that window were discarded. I dropped and recreated stock's `bench` db (`baseline/p570/stockprof.sh`),
retook both stock profiles, and confirmed Q1/Q6/Q18 TPC-H outputs on stock still md5-equal to ours. **All measurements above except the two stock profiles were taken
before the incident**; the tpch database was not rebuilt (checks passed). Lesson for scripts: never pipe `linux-check.sh` into something that exits early.

## P5-93 (2026-12-19, after P5-86..P5-87b)

Same method as P5-32d: `scripts/linux-check.sh bench` (stock 54391, ours 54392 side by side, stock-initdb data dirs, default config,
alternating runs), arm64 Linux container (6 of the VM's 8 CPUs), ours `--release`, main at 868d4587 (+ the lead's later README
commit, no code change), the volume's existing `stock-54391` / `ferro-bench-54392` data dirs (they behaved; no recreate). pgbench
scale 100, 30 s, best of 3 rounds (`FERRO_BENCH_ROUNDS=3`); ddl best of 5; tpcb CPU by `baseline/p570/bench.sh 5 10 "1 8"`
(base and branch are the same binary); buckets by perf cpu-clock 499 Hz over 20 s (`linux-check.sh profile` for ours,
`profstock.sh` for stock, `buckets.sh`). One agent only; nothing else of ours on the machine.

**Host conditions.** Mac load average (1 min) at each step: TPC-H run 1 2.9 -> 4.9 (9:00-9:03); pgbench 4.4 -> 7.5 (9:03-9:26,
container load 3-4 tpcb c=8, ~10 c=32, 5-7 select-only c<=8, 17-25 select-only c=32 from pgbench's threads); ddl 7.0 -> 3.2
(9:26-9:28); bench.sh 3.0 -> 6.1 (9:29-9:36, container load 1.3-1.5 c=1, 3.3-4.5 c=8); profiles/buckets 3.8-5.9 (9:36-9:49);
TPC-H run 2 4.9 (9:50-9:53). Only `drops_pgadmin` and `redis` (idle) were running besides. Docker VM: swap 0/3072 MiB, `pswpout` 0
at the start of TPC-H, pgbench and ddl; 10 GB buff/cache. Same quiet class as P5-32d (load 3-7).

### Headline (P5-93 against P5-32d)

| benchmark | P5-93 | P5-32d |
|---|---|---|
| TPC-H serial total | **1.08** (9.95 s stock, 10.72 s ours; best of 6 per side) | 1.15 |
| TPC-H default total | **1.08** (5.63 s, 6.11 s) | 1.13 |
| tpcb c=1 tps / CPU (P5-70 method) | 1.01 / **1.09** (168 vs 183-185 us) | 0.95 / 1.14 |
| tpcb c=8 tps / CPU (P5-70 method) | 0.75 (noise) / **1.13-1.17** (245 vs 277-286 us) | 0.60 / 1.10 |
| tpcb c=32 tps | 0.93 | 0.97 |
| tpcb CPU by linux-bench.sh (biased, P5-90) c=1 / 8 / 32 | 1.36 / 1.29 / 1.19 | 1.42 / 1.33 / 1.23 |
| select-only c=1 tps / CPU per statement | 0.74 / **1.52** | 0.77 / 1.48 |
| select-only prepared c=1 tps / CPU | 0.89 / 1.23 | 0.87 / 1.33 |
| select-only c=8 tps / CPU | 0.72 / **1.47** | 0.68 / 1.53 |
| select-only c=32 tps / CPU | 0.84 / 1.23 | 0.82 / 1.23 |
| 100x create/drop | 0.90 | 1.09 |
| \copy SF1 lineitem, no index | 1.02 | 1.07 |
| \copy with btree on l_orderkey | **1.13** | 1.35 |

So: TPC-H and COPY moved as hoped (P5-86 Q17, P5-87a Q1, P5-89/89b copy+btree 1.35 -> 1.13). **The per-statement CPU did not move**
(select-only 1.52/1.47 against 1.48/1.53; tpcb buckets below): P5-88a/b and P5-36 left no visible Linux trace.

### TPC-H SF1 (md5 equal to stock for all 22 queries, 44/44)

Two full runs (`linux-bench.sh tpch`, best of 3 each); the table takes the best of 6 per side and per query, the last column
lists each run's own ratio so noise is visible (Q3, Q17, Q20 swing 30-50% between runs on stock itself). "32d" = the P5-32d ratio.

| query | serial stock s | serial ours s | serial ratio | 32d | default stock s | default ours s | default ratio | 32d | run1 / run2 ratios (serial; default) |
|---|---|---|---|---|---|---|---|---|---|
| Q1 | 2.193 | 2.433 | 1.11 | 1.18 | 0.751 | 0.825 | 1.10 | 1.18 | 1.11/1.08; 1.18/1.04 |
| Q2 | 0.169 | 0.153 | 0.91 | 1.09 | 0.138 | 0.147 | 1.07 | 1.31 | 0.96/0.91; 1.05/1.07 |
| Q3 | 0.353 | 0.393 | 1.11 | 0.85 | 0.183 | 0.174 | 0.95 | 1.07 | 1.20/0.67; 0.98/0.94 |
| Q4 | 0.200 | 0.180 | 0.90 | 0.95 | 0.095 | 0.079 | 0.83 | 0.93 | 0.93/0.90; 0.83/0.89 |
| Q5 | 0.571 | 0.556 | 0.97 | 1.05 | 0.226 | 0.272 | 1.20 | 1.15 | 0.96/0.97; 1.20/1.16 |
| Q6 | 0.271 | 0.299 | 1.10 | 1.11 | 0.122 | 0.129 | 1.06 | 0.99 | 1.09/1.13; 1.06/1.02 |
| Q7 | 0.636 | 0.660 | 1.04 | 1.14 | 0.285 | 0.343 | 1.20 | 1.32 | 1.04/0.98; 1.20/1.08 |
| Q8 | 0.217 | 0.244 | 1.12 | 1.08 | 0.118 | 0.155 | 1.31 | 1.28 | 1.05/1.20; 1.31/1.35 |
| Q9 | 1.099 | 1.151 | 1.05 | 0.99 | 0.699 | 0.546 | 0.78 | 0.78 | 1.04/1.15; 0.72/0.78 |
| Q10 | 0.440 | 0.558 | 1.27 | 1.37 | 0.186 | 0.224 | 1.20 | 1.36 | 1.27/1.25; 1.00/1.20 |
| Q11 | 0.040 | 0.047 | 1.18 | 1.22 | 0.041 | 0.053 | 1.29 | 1.38 | 1.07/1.18; 1.33/1.29 |
| Q12 | 0.546 | 0.584 | 1.07 | 1.23 | 0.212 | 0.193 | 0.91 | 0.99 | 1.14/1.07; 0.91/0.91 |
| Q13 | 0.441 | 0.471 | 1.07 | 1.17 | 0.253 | 0.300 | 1.19 | 1.20 | 1.07/1.11; 1.19/1.14 |
| Q14 | 0.251 | 0.302 | 1.20 | 1.18 | 0.135 | 0.146 | 1.08 | 1.13 | 1.20/1.08; 1.08/1.09 |
| Q15 | 0.510 | 0.611 | 1.20 | 1.32 | 0.263 | 0.295 | 1.12 | 1.12 | 1.19/1.20; 1.12/1.14 |
| Q16 | 0.163 | 0.169 | 1.04 | 1.13 | 0.086 | 0.102 | 1.19 | 1.18 | 1.08/1.04; 1.19/1.20 |
| Q17 | 0.296 | 0.249 | 0.84 | 1.45 | 0.353 | 0.267 | 0.76 | 1.43 | 0.84/0.53; 0.76/0.54 |
| Q18 | 0.875 | 0.925 | 1.06 | 1.23 | 1.067 | 1.450 | 1.36 | 1.17 | 1.07/1.06; 1.34/1.95 |
| Q19 | 0.027 | 0.031 | 1.15 | 1.23 | 0.025 | 0.021 | 0.84 | 1.00 | 1.03/1.15; 0.84/0.92 |
| Q20 | 0.149 | 0.135 | 0.91 | 0.92 | 0.153 | 0.136 | 0.89 | 0.94 | 0.74/0.91; 0.90/0.59 |
| Q21 | 0.447 | 0.522 | 1.17 | 1.17 | 0.208 | 0.227 | 1.09 | 1.14 | 1.17/1.09; 1.10/1.08 |
| Q22 | 0.055 | 0.051 | 0.93 | 1.06 | 0.034 | 0.023 | 0.68 | 0.66 | 0.93/0.90; 0.68/0.68 |
| total | 9.949 | 10.724 | 1.08 | 1.15 | 5.633 | 6.107 | 1.08 | 1.13 | |

Moved since 32d: Q17 1.45 -> 0.84 serial (0.53-0.84 per run) / 1.43 -> 0.76; Q1 1.24 -> 1.11 serial, 1.18 -> 1.10; Q6 1.11 -> 1.10, Q3 serial,
Q9/Q12/Q13/Q22 default under 1.0 or near. **Not moved or still above 1.15 in both runs:** serial Q10 1.27/1.25, Q15 1.19/1.20, Q21 1.17/1.09,
Q11 (40 ms); default **Q18 1.34 then 1.95** (ours 1.45 s and 2.08 s, stock 1.07 s; serial Q18 is 1.06-1.07, so the parallel plan is the
problem), Q8 1.31/1.35, Q11 1.33/1.29, Q16 1.19/1.20, Q5 1.20/1.16, Q10 1.00/1.20, Q13 1.19/1.14, Q15 1.12/1.14.

### pgbench scale 100, 30 s, best of 3 rounds (`linux-bench.sh pgbench`; CPU = server us per transaction/statement, minimum over rounds)

| mode | clients | stock tps | ours tps | ratio | 32d | stock cpu | ours cpu | cpu ratio | 32d cpu ratio |
|---|---|---|---|---|---|---|---|---|---|
| tpcb | 1 | 2193 | 2220 | 1.01 | 0.95 | 151 | 205 | 1.36 (biased) | 1.42 |
| tpcb | 8 | 8317 | 6271 | 0.75 | 0.60 | 231 | 298 | 1.29 (biased) | 1.33 |
| tpcb | 32 | 11837 | 11020 | 0.93 | 0.97 | 203 | 242 | 1.19 (biased) | 1.23 |
| select-only | 1 | 20949 | 15595 | 0.74 | 0.77 | 29 | 44 | 1.52 | 1.48 |
| select-only -M prepared | 1 | 24067 | 21492 | 0.89 | 0.87 | 22 | 27 | 1.23 | 1.33 |
| select-only | 8 | 298506 | 214899 | 0.72 | 0.68 | 17 | 25 | 1.47 | 1.53 |
| select-only | 32 | 236960 | 198066 | 0.84 | 0.82 | 22 | 27 | 1.23 | 1.23 |

tpcb tps still swings 2x between rounds on stock itself (c=8 stock 2491-8317, ours 4579-6271): the VM's fsync, so do not read the ratios.

### tpcb CPU per transaction, fair method (`baseline/p570/bench.sh 5 10 "1 8"`, us/xact incl. background processes, min over 5 rounds)

| clients | stock | ours (base / branch, same binary) | ratio | P5-32d |
|---|---|---|---|---|
| 1 | 168 | 183 / 185 | 1.09 | 1.14 (173 vs 198/197) |
| 8 | 245 | 277 / 286 | 1.13-1.17 | 1.10 (253 vs 278/281) |

### Create/drop and COPY (`linux-bench.sh ddl 5`)

| test | stock s | ours s | ours/stock | 32d |
|---|---|---|---|---|
| 100x create table + drop | 0.103 | 0.093 | 0.90 | 1.09 |
| \copy SF1 lineitem, no indexes | 5.762 | 5.861 | 1.02 | 1.07 |
| same with btree on l_orderkey | 7.612 | 8.617 | **1.13** | 1.35 |

### Per-transaction buckets (tpcb, perf cpu-clock 499 Hz x 20 s, us per transaction; same caveats as P5-32d: stock = backends only, ours = all threads)

Ours c=1 1510 tps, stock 1831; ours c=8 7896 tps, stock 7812. Ratio columns next to P5-32d's.

| bucket | c=1 stock | c=1 ours | ratio | 32d | c=8 stock | c=8 ours | ratio | 32d |
|---|---|---|---|---|---|---|---|---|
| plan | 20.3 | 33.6 | 1.66 | 1.6 | 29.6 | 39.4 | 1.33 | 1.4 |
| exec (run) | 22.1 | 35.8 | 1.62 | 1.4 | 25.4 | 42.1 | 1.66 | 1.7 |
| analyze | 7.7 | 15.1 | 1.96 | 2.2 | 14.1 | 25.6 | 1.82 | 1.9 |
| exec_init | 4.0 | 10.2 | **2.55** | 2.3 | 5.6 | 14.5 | **2.59** | 2.3 |
| parse | 6.5 | 9.8 | 1.5 | 1.3 | 13.7 | 12.2 | 0.89 | 0.9 |
| rewrite | 1.1 | 2.3 | 2.1 | 6.8 | 1.2 | 3.8 | 3.2 | 3.7 |
| simple_query_other | 3.5 | 9.4 | **2.7** | 3.3 | 5.2 | 15.5 | **3.0** | 3.1 |
| prepare_other + other(session) vs stock other(postgres) | 3.2 | 10.7 | **3.3** | 3.3 | 4.6 | 19.0 | **4.1** | 3.5 |
| commit + wal_flush + start_xact | 4.8 | 4.9 | 1.0 | 1.9 | 8.4 | 10.1 | 1.2 | 1.3 |
| recv + send | 2.3 | 1.4 | 0.6 | 0.6 | 9.0 | 6.5 | 0.72 | 0.7 |
| evict + read_block | 4.6 | 3.8 | 0.8 | 0.6 | 4.0 | 3.5 | 0.88 | 1.0 |
| exec_end (stock only) | 2.1 | | | | 2.4 | | | |
| sampled total | 82.3 | 136.9 | 1.66 | 1.7 | 123.1 | 192.2 | 1.56 | 1.6 |

Gains: rewrite 6.8x -> 2.1x at c=1 (P5-88a), commit side 1.9x -> 1.0x at c=1. No change: exec_init (10.5 -> 10.2 us), simple_query_other,
other(session)+prepare_other, analyze, exec. P5-88b's trims are not measurable here (within the +-5% of the sampler).

### Gap list (ranked by ratio times how common the workload is; everything above 1.05x)

1. **Per-statement CPU on the simple read/write path**: select-only CPU/statement 1.52 (c=1), 1.47 (c=8), 1.23 (c=32), tps 0.72-0.84;
   tpcb 1.09-1.17 CPU/xact. By bucket: exec_init 2.6x, simple_query_other 2.7-3.0x, session/prepare_other 3.3-4.1x, analyze 1.8-2.0x, exec 1.6x,
   plan 1.3-1.7x, parse 1.5x (c=1), rewrite 2.1-3.2x. -> **P5-88** (slice c: exec_init, session/prepare_other, simple_query_other buckets
   are the biggest absolute us: +6.2, +7.5, +5.9 per xact at c=1; +8.9, +14.4, +10.3 at c=8), **P5-36** (analyze +7.4/+11.5, plan +13.3/+9.8).
2. **TPC-H parallel Q18 1.34-1.95** (worst single number; ours 1.45-2.08 s against stock 1.07 s; serial 1.06). -> **P5-94** (new).
3. **TPC-H Q10 serial 1.25-1.27**, Q15 serial 1.20, Q21 serial 1.09-1.17, Q8 default 1.31-1.35, Q11 default 1.3 (40-50 ms), Q16/Q5 default
   1.2. -> **P5-87** (Q10/Q15 are the lineitem scan: **P5-92**; Q8, Q16, Q5 default added to P5-94's list).
4. **COPY into an indexed table 1.13** (was 1.35; P5-89/89b landed). -> **P5-89** (left: CSV parse 35%, btree insert 39%).
5. tpcb tps ratio: noise (VM fsync); benchmark script bias -> **P5-90**. Plain COPY 1.02, create/drop 0.90, prepared select-only CPU 1.23
   (vs 1.52 unprepared: the parse+plan share is ~0.3 of the statement) have no separate task.

At or under 1.05: serial Q2, Q4, Q5, Q7, Q9 (1.05), Q16 (1.04), Q17, Q20, Q22; default Q3, Q4, Q6, Q9, Q12, Q17, Q19, Q20, Q22.

### Profiles (Linux, `linux-check.sh profile`, perf cpu-clock 499 Hz, frame pointers; percentages of all server samples)

**select-only c=1** (after a tpcb run on the same data). `simple_query` 93.4%: `query::prepare` 41.7% (`plan_with` 24.9%, of it
`plan_level` 23.2%; `analyze_stmt` 7.4%; `raw_parser` 5.4%); execution `stream_plan` 36.6% (`IndexScanNode::next` 25.3%).
**`vacuumlazy::prune_opt_then` 9.9% (`prune_and_freeze` 8.1%)** on the read path: P5-88a showed each hinted page is pruned once on first
touch, and this select-only run follows the tpcb run that dirtied pages, so part of it is first-touch pruning of the tpcb leftovers
(stock prunes the same pages); re-measure select-only on a freshly vacuumed pgbench db before treating it as a bug (task for P5-88).
Self: `nbtree::compare` 3.3%, libc malloc ~4%, `checksum_rows` 1.7%, `rel_by_name` 1.1%, `ParseState::op` 1.1%, `errors::stack::too_deep` 0.8%
(a stack-depth check on the hot path), `crc32c::update_hw` 1.1%. Nothing above 3.3%: spread over planner clones and catalog lookups.

**tpcb c=1 / c=8:** the bucket table above.

**TPC-H Q10 serial.** `seq_next` 20.6% self + `deform_some` 19.2% + `bpchar_eq` 7.9% (the `l_returnflag = 'R'` filter on lineitem) +
`next_outer::{closure#0}` 4.6% + `take_copy` 2.9% + I/O worker `checksum_rows` 4.6%: 65.7% of the query is in the lineitem seq scan under the
hash join, so this is **P5-92** (scan loop, deform call overhead, page copy; a filtered scan, so P5-86's key-in-place path does not apply; `bpchar_eq`
at 7.9% self is a char(1) compare through the generic bpchar path: a fast path for a short constant would take most of it).

**TPC-H Q18 default.** Workers carry 65.8% of samples (MergeJoin -> IncSort -> NestLoop -> HashJoin build -> AggNode over lineitem, `IndexScanNode::next`
35.5% inclusive in the workers); top self costs are **`Buffers::read_frame` 8.9% (workers) + 4.9% (leader)**, `deform_some` 5.0 + 2.5%, `next_node` 3.4%,
`IndexScanNode::next` 2.9%, `exec::compare` 2.7%. `read_frame` is the top self frame only here, which points at buffer-pool reads (misses or
lookup contention between workers; stock's workers share the pool the same way) rather than operator code; run 2's 2.08 s against 1.07 s suggests
contention or I/O waits that vary with timing. Needs an off-CPU look (`FERRO_PROFILE_MODE=offcpu`) next: -> P5-94.

**COPY into btree-indexed table.** `copy_from` 99.7%: `insert_entries_of` 39.1% (`insert_once` 36.8%), `CopyReader::next` 35.0% (self 7.6%,
`attrs_csv` 7.1% self, `read_line` 6.6% self), `heapam::insert_multi` 20.8%; top self `HeldMap::find` 4.2% (the Vec scan from P5-89b), `fill_data` 3.5%,
`strtoint` 2.2%, `plain_numeric_in` 2.1%. The btree part dropped from 44.5% to 39.1%; CSV parsing is now as large as the btree work.

## P5-32d (2026-12-19): Linux re-baseline after P5-68..P5-84

Method as in P5-32c: `scripts/linux-check.sh bench` (stock 54391 and ours 54392 side by side, stock-initdb data dirs, default
config, runs alternate stock/ours), arm64 Linux container (6 of the VM's 8 CPUs, 15.6 GiB), ours built `--release`, main at
1e432601 (after P5-84). TPC-H best of 3 per query and mode; pgbench scale 100, 30 s, best of 3 rounds (tps = best round of each
side, CPU = minimum over rounds); ddl rows best of 5. One agent only on the machine.

**Host conditions (much quieter than P5-32c).** Mac `uptime` load average at the start 5.9/10.6/11.1 (4:33), 3.9-5.7 during
TPC-H (4:35-4:38), 2.8-4.0 during pgbench (4:38-5:05), 3.6-7.2 for ddl (5:05-5:08), 3-4 for the bucket runs. Load inside the
container 1.1-1.3 for c=1, 3-4 for tpcb c=8, 9-17 tpcb c=32, 2-10 select-only c<=8, 26-33 select-only c=32 (pgbench's own threads).
Only `drops_pgadmin` and `redis` were running (idle). **The Docker VM did not swap**: `free` showed swap 0/3071 MiB used, 6 GB
buff/cache, `pswpout` 0 at the start. (P5-32c: swap 3052/3072.) Stock TPC-H is 20% faster than in P5-32c (10.3 s against 12.9 s serial) for the same data, so
the old numbers carried host noise. tpcb tps still swings 2x from round to round on stock itself (c=1 stock 1175-2338, c=8
2489-8138), the disk/fsync of this VM, so tpcb is judged on CPU per transaction.

**CPU per transaction: two measures, and the script one is biased.** `linux-bench.sh` counts stock's CPU as the postmaster's
*exited children* (the backends only) but ours as every thread of the process (WAL writer, checkpointer, autovacuum
included), so on write workloads it overstates our ratio. The P5-70 `bench.sh` counts stock's live children too and is the
fair one; it gives tpcb c=1 **1.14x** and c=8 **1.10x** where the script's column says 1.42x / 1.33x. Use the P5-70 numbers for
tpcb; select-only has almost no background work so both agree there. (Fix -> P5-90.)

### TPC-H SF1 (best of 3, `psql -A -t` md5 equal to stock for all 22 queries in both modes)

Serial total 1.17x -> **1.15x** (10.34 s stock, 11.86 s ours); default (2 workers) 1.19x -> **1.13x** (5.69 s, 6.43 s).
"32c" = ratio in P5-32c (2026-12-18, busy swapping host).

| query | serial stock s | serial ours s | serial ratio | 32c | default stock s | default ours s | default ratio | 32c | same md5 |
|---|---|---|---|---|---|---|---|---|---|
| Q1 | 2.277 | 2.698 | 1.18 | 1.15 | 0.828 | 0.977 | 1.18 | 1.17 | yes |
| Q2 | 0.137 | 0.150 | 1.09 | 1.07 | 0.137 | 0.179 | 1.31 | 1.09 | yes |
| Q3 | 0.518 | 0.440 | 0.85 | 1.02 | 0.157 | 0.168 | 1.07 | 1.17 | yes |
| Q4 | 0.186 | 0.177 | 0.95 | 0.96 | 0.089 | 0.083 | 0.93 | 0.91 | yes |
| Q5 | 0.629 | 0.663 | 1.05 | 1.01 | 0.248 | 0.286 | 1.15 | 1.07 | yes |
| Q6 | 0.278 | 0.308 | 1.11 | 1.34 | 0.136 | 0.135 | 0.99 | 1.30 | yes |
| Q7 | 0.605 | 0.689 | 1.14 | 1.26 | 0.312 | 0.412 | 1.32 | 1.18 | yes |
| Q8 | 0.242 | 0.261 | 1.08 | 0.94 | 0.138 | 0.176 | 1.28 | 1.38 | yes |
| Q9 | 1.198 | 1.187 | 0.99 | 1.07 | 0.632 | 0.493 | 0.78 | 0.77 | yes |
| Q10 | 0.430 | 0.589 | 1.37 | 1.28 | 0.166 | 0.225 | 1.36 | 1.32 | yes |
| Q11 | 0.041 | 0.050 | 1.22 | 1.24 | 0.039 | 0.054 | 1.38 | 1.19 | yes |
| Q12 | 0.548 | 0.674 | 1.23 | 1.16 | 0.214 | 0.211 | 0.99 | 1.06 | yes |
| Q13 | 0.443 | 0.518 | 1.17 | 1.47 | 0.255 | 0.306 | 1.20 | 1.93 | yes |
| Q14 | 0.281 | 0.331 | 1.18 | 1.22 | 0.131 | 0.148 | 1.13 | 1.21 | yes |
| Q15 | 0.497 | 0.657 | 1.32 | 1.29 | 0.266 | 0.299 | 1.12 | 1.10 | yes |
| Q16 | 0.164 | 0.186 | 1.13 | 1.17 | 0.083 | 0.098 | 1.18 | 1.27 | yes |
| Q17 | 0.281 | 0.408 | 1.45 | 1.30 | 0.289 | 0.414 | 1.43 | 1.74 | yes |
| Q18 | 0.897 | 1.106 | 1.23 | 1.17 | 1.144 | 1.333 | 1.17 | 1.29 | yes |
| Q19 | 0.026 | 0.032 | 1.23 | 1.00 | 0.022 | 0.022 | 1.00 | 0.90 | yes |
| Q20 | 0.134 | 0.123 | 0.92 | 1.01 | 0.160 | 0.151 | 0.94 | 0.92 | yes |
| Q21 | 0.472 | 0.554 | 1.17 | 1.23 | 0.206 | 0.234 | 1.14 | 1.15 | yes |
| Q22 | 0.053 | 0.056 | 1.06 | 0.85 | 0.035 | 0.023 | 0.66 | 0.74 | yes |
| total | 10.337 | 11.857 | 1.15 | 1.17 | 5.687 | 6.427 | 1.13 | 1.19 | |

Moved since 32c: Q13 1.47 -> 1.17 serial, 1.93 -> 1.20 default (P5-71/79); Q6 1.34 -> 1.11 / 1.30 -> 0.99; Q3 serial 0.85; Q9 default
0.78. Worse or unchanged: **Q17 1.45 serial (was 1.30), 1.43 default (was 1.74)**: P5-79's macOS gain (1.18 -> 0.93 serial) did not
carry over to Linux (stock Q17 serial dropped 0.430 -> 0.281 s on the quiet host, ours 0.557 -> 0.408); Q10 1.37/1.36, Q15
1.32/1.12, Q7 default 1.32, Q2 default 1.31, Q11 default 1.38 (a 50 ms query), Q1 1.18 (the biggest single time: 0.42 s of the
1.52 s serial gap).

### pgbench scale 100, 30 s runs, best of 3 rounds (ours/stock tps, higher is better; CPU = server us per transaction, minimum over rounds)

"32c" = P5-32c's second pass (5 rounds) for the same row.

| mode | clients | stock tps | ours tps | ratio | 32c | stock cpu us/xact | ours cpu us/xact | cpu ratio | 32c cpu ratio |
|---|---|---|---|---|---|---|---|---|---|
| tpcb | 1 | 2311 | 2189 | 0.95 | 0.96 | 146 | 208 | 1.42 (P5-70 method 1.14) | 1.38 |
| tpcb | 8 | 8138 | 4869 | 0.60 | 0.80 | 227 | 302 | 1.33 (P5-70 method 1.10) | 1.46 |
| tpcb | 32 | 19016 | 18384 | 0.97 | 0.95 | 180 | 221 | 1.23 (same bias) | 1.42 |
| select-only | 1 | 20651 | 15803 | 0.77 | 0.61 | 29 | 43 | 1.48 | 1.85 |
| select-only -M prepared | 1 | 24176 | 21031 | 0.87 | 0.86 | 21 | 28 | 1.33 | 1.30 |
| select-only | 8 | 305633 | 206311 | 0.68 | 0.56 | 17 | 26 | 1.53 | 1.89 |
| select-only | 32 | 240454 | 196505 | 0.82 | 0.76 | 22 | 27 | 1.23 | 1.36 |

tpcb tps ratios are single lucky rounds on both sides (c=8: stock 8138/2791/4744, ours 3415/4869/2715); do not read the 0.60.
Select-only c=1 CPU per statement 1.85 -> 1.48 and c=32 1.36 -> 1.23; the prepared row (no parse/plan) is unchanged at 1.3, so
the remaining statement cost is not only the planner (see the profile below).

### P5-70 per-transaction CPU, tpcb, stock vs main (`baseline/p570/bench.sh 5 10 "1 8"`, CPU us/xact incl. background processes)

main twice ("base" and "branch" are the same binary here, a run-to-run check), 5 rounds of 10 s, minimum CPU:

| clients | stock | ours (base / branch) | ratio | P5-70 (Linux, 2026-12-18) |
|---|---|---|---|---|
| 1 | 173 | 198 / 197 | 1.14 | 219 / 231 / 229 = 1.05 |
| 8 | 253 | 278 / 281 | 1.10 | 294 / 351 / 342 = 1.16 |

### Create/drop and COPY (`linux-bench.sh ddl 5`, best of 5)

| test | stock s | ours s | ours/stock | 32c |
|---|---|---|---|---|
| 100x `create table (int primary key, text)` + drop | 0.103 | 0.112 | 1.09 | 1.55 |
| `\copy` SF1 lineitem (6M rows, csv), no indexes | 5.585 | 5.975 | 1.07 | 1.08 |
| same with `create index on li (l_orderkey)` first | 7.529 | 10.185 | 1.35 | 1.57 |

### Per-transaction buckets (P5-70 `buckets.sh`, tpcb, perf cpu-clock 499 Hz over 20 s, us per transaction)

Same bucketing as P5-70 (innermost matching frame; scripts in `baseline/p570/`). **Caveat:** perf sampled stock's backends only
(`-p` of the postmaster's children) but all threads of ours, and cpu-clock misses time in the kernel's idle/IO paths, so the
absolute totals are not comparable with the CPU columns above (c=1 stock 79 us from 2175 tps vs 173 us measured incl.
background); compare bucket against bucket.

| bucket | c=1 stock | c=1 ours | ratio | c=8 stock | c=8 ours | ratio |
|---|---|---|---|---|---|---|
| plan | 20.3 | 32.4 | 1.6 | 29.0 | 40.1 | 1.4 |
| exec (run) | 21.9 | 31.4 | 1.4 | 26.3 | 43.9 | 1.7 |
| analyze | 7.3 | 15.7 | 2.2 | 13.6 | 25.6 | 1.9 |
| exec_init | 4.6 | 10.5 | 2.3 | 6.5 | 15.0 | 2.3 |
| parse | 6.6 | 8.6 | 1.3 | 14.0 | 12.8 | 0.9 |
| rewrite | 0.5 | 3.4 | 6.8 | 1.2 | 4.4 | 3.7 |
| simple_query_other | 2.7 | 8.9 | 3.3 | 5.3 | 16.5 | 3.1 |
| prepare_other + other(session) | 3.3 | 10.9 | 3.3 | 5.0 | 17.6 | 3.5 |
| commit + wal_flush + start_xact | 3.8 | 7.3 | 1.9 | 8.6 | 11.0 | 1.3 |
| recv + send | 2.1 | 1.2 | 0.6 | 9.1 | 6.6 | 0.7 |
| evict + read_block | 4.3 | 2.7 | 0.6 | 3.3 | 3.3 | 1.0 |
| exec_end | 1.8 | (in exec_init/other) | | 2.5 | | |
| sampled total | 79.2 | 133.2 | 1.7 | 124.5 | 196.9 | 1.6 |

Planner (parse+analyze+rewrite+plan+prepare_other) is 63 of ours' 133 us at c=1 against 35 of stock's 79 (both ~46-48% of the
sampled time); the other 2x buckets are executor startup (`exec_init`), the per-statement session code outside the planner
(`simple_query_other` + `other(session)` 14 us vs 6) and `rewrite` (3.4 us for a rewrite that does nothing on plain tables).
Socket and buffer-read buckets are already cheaper than stock's.

### Gap list (ranked: ratio times how common the workload is; each benchmark above 1.05x)

1. **Per-statement CPU on the simple read/write path**: select-only CPU/statement 1.48 c=1, 1.53 c=8, 1.23 c=32 (tps 0.68-0.82);
   tpcb 1.10-1.14 CPU/xact in the fair measure. Top costs below. -> P5-36 (planner/analyze share), **P5-88** (executor startup,
   session overhead, rewrite no-op).
2. **TPC-H Q17: 1.45 serial / 1.43 default**, the worst single query; the P5-79 fix is not visible on Linux. -> **P5-86**.
3. **COPY into an indexed table 1.35x** (was 1.57). -> **P5-89** (P5-83 is only the FPI_FOR_HINT WAL parity).
4. **TPC-H residue**: Q10 1.37/1.36, Q15 1.32 serial, Q7 default 1.32, Q2 default 1.31, Q1 1.18/1.18, Q12/Q18/Q19/Q21 1.14-1.23
   serial, Q11 default 1.38. -> **P5-87**; Q13 1.17/1.20 -> P5-77.
5. tpcb tps ratio is noise on this VM (fsync), nothing to fix beyond item 1; benchmark script CPU column bias -> **P5-90**.
6. Create/drop 1.09 and plain COPY 1.07: within noise of the 1.05 line, no task.

At or under 1.05x: Q3, Q4, Q9, Q20 serial/default, Q5 serial (1.05), Q19/Q6/Q12/Q22 default, Q8 serial near (1.08).

### Profiles (Linux, `scripts/linux-check.sh profile`, perf cpu-clock 499 Hz, frame pointers, percentages of all server samples)

**select-only c=1.** `simple_query` 92.3%: `query::prepare` 45.3% (`plan_with` 24.1%, `plan_level` 22.5%, of it `Planner::scan`
9.2% / `rel_scan` 8.8%, `indxpath::best_scan_and_partial` 7.2%; `analyze_stmt` 10.4%; `raw_parser` 5.8%); execution
`stream_plan` 30.7% (`IndexScanNode::next` 20.1%, `HeapCols::fetch_with` 11.2%, `BtScan::step/first` 7.4/7.2%,
`exec::init` 4.7%); **`vacuumlazy::prune_opt_then` 6.9% (`prune_and_freeze` 5.95%)** runs on the read path (stock's
`heap_page_prune_opt` also does but only when the page is prunable and free space is low; check why ours enters it per
fetch). Self: `nbtree::compare` 2.35%, libc malloc internals ~6%, `__rust_alloc/dealloc` 2.9%, `rel_by_name` 1.2%,
`checksum_rows` 1.15% (reads from the OS: shared_buffers is smaller than the data), `crc32c::update_hw` 1.0%. Nothing above
2.4% self: the cost is spread over planner allocation/clones and catalog lookups.

**tpcb c=1 / c=8:** the bucket table above. Largest absolute extra us per transaction at c=8: exec +17.6, plan +11.1, analyze
+12.0, simple_query_other +11.2, exec_init +8.5, other(session)+prepare_other +12.6.

**TPC-H Q17 serial.** All in the lineitem seq scan under the outer hash join: `Node::seq_next` 65% inclusive (13.4% self),
`deform_some` 11.8% + `deform_into` 4.7% self, `hashjoin::hash_value` 11.3% self (15.1% incl.) + `hash_datum` 5.1%,
`next_outer::{closure#0}` 6.0%, `HeapScan::take_copy` 3.2%, the I/O worker's `checksum_rows` 5.6% (+1.75% `syscall`); the
correlated subplan (`SubPlanState::scan` 21%) goes through `BitmapHeapNode::next` 19.5% / `fetch_with` 12.7%. So the P5-79
probe hashing (`hash_value` before build) is itself 15% of the query; stock hashes with the precomputed hash-function
`ExecEvalExpr` step and a specialized `hash_uint32`/`hashint4`. Ideas: compare per-row costs against stock's perf profile for
the same query (stock profile of Q17 in the volume build/scratch/stock-q17-serial.data is from before P5-79), and
`hash_value` for int4 keys without the generic dispatch.

**COPY into btree-indexed table.** `copy_from` 99.7%: `insert_entries_of` 44.5% (`insert_once` 42.6%, `insertonpg` 18.1%,
`findinsertloc` 8.1%, `Rel::log` 8.8% of WAL record assembly (`assemble_counted` 3.7%), `delete_or_dedup` 4.1%, held-page
`Pool::hold` 6.8% with a `HashMap<(RelFileLocator, Fork, u32), Held>` 2.7% self, `add_item` 3.1%); `CopyReader::next` 34.7% (CSV:
`attrs_csv` 6.1% self, `read_line` 4.8%, `numeric_in` 7.8%, `strtoint` 1.7%); `heapam::insert_multi` 16.7%
(`form_tuple_raw` 7.9%, `fill_data` 3.3%). malloc/free ~7%. Leftover from P5-72: per-insert buffer-pool state (the Held hash
map), WAL record assembly.


## P5-32c (2026-12-18): full re-baseline, Linux container, after P5-36d/e/f, P5-52, P5-56..P5-64

Method as in slice a/b: `scripts/linux-check.sh bench` (stock 54391 and ours 54392 side by side, stock-initdb data dirs,
default config, runs alternate stock/ours), arm64 Linux container (6 CPUs of the Docker VM's 8, 15.6 GiB), ours built
`--release`. Best of 3 (best of 5 where it swung more than 15%: tpcb, select-only c=1, create/drop). Script changes this
slice: `linux-bench.sh ddl` gained a `copyidx` row (COPY lineitem with a btree on l_orderkey); `linux-profile.sh` gained
`copy:plain|idx` and `ddl` workloads (used for the profiles below).

**Noise.** The Mac was busy with other work throughout: `uptime` load average 11-34 at every step (1:39 TPC-H start
11.5/21.8/22.6; 1:46 pgbench start 16.9; 2:08 18.8-23.8; 2:36 11.9; 3:00 15.4). Load inside the container was 1.3-2 for
single-client runs, 4-14 for tpcb c=8/c=32, 25-35 for select-only c=32 (pgbench's own threads). Other containers
(postgres, redis, emulators) were up but idle. **The Docker VM was swapping**: at the end `free` showed swap 3052/3072 MiB
used and `pswpout` 1.75M pages cumulative (earlier sessions plus the page cache of both 2 GB tpch databases). The write
benchmarks swing wildly: tpcb c=1 stock ranged 441-1317 tps across rounds, c=8 stock 1802-4789, c=32 stock 5275-11486
(slice b's stock was 2778/8644/19613, so the disk/VM was 2-4x slower this time). **tpcb tps ratios are not usable on this
host; the CPU-per-transaction columns are the stable measure** and are what the gap list uses. TPC-H reads from a warm
page cache and is steadier.

### TPC-H SF1 (best of 3, `psql -A -t` md5 equal to stock for all 22 queries in both modes)

Serial total 1.37x -> **1.17x** (12.95 s stock, 15.16 s ours); default (2 workers) 1.31x -> **1.19x** (6.77 s, 8.05 s).
"slice b" = ratio on 2026-12-17.

| query | serial stock s | serial ours s | serial ratio | slice b | default stock s | default ours s | default ratio | slice b | same md5 |
|---|---|---|---|---|---|---|---|---|---|
| Q1 | 2.432 | 2.799 | 1.15 | 1.24 | 0.834 | 0.976 | 1.17 | 1.13 | yes |
| Q2 | 0.195 | 0.209 | 1.07 | 1.13 | 0.165 | 0.180 | 1.09 | 1.33 | yes |
| Q3 | 0.506 | 0.517 | 1.02 | 1.43 | 0.239 | 0.280 | 1.17 | 1.26 | yes |
| Q4 | 0.246 | 0.235 | 0.96 | 1.16 | 0.127 | 0.116 | 0.91 | 1.07 | yes |
| Q5 | 0.958 | 0.968 | 1.01 | 1.12 | 0.377 | 0.404 | 1.07 | 1.19 | yes |
| Q6 | 0.338 | 0.454 | 1.34 | 1.88 | 0.133 | 0.173 | 1.30 | 1.18 | yes |
| Q7 | 0.948 | 1.196 | 1.26 | 1.25 | 0.391 | 0.460 | 1.18 | 1.35 | yes |
| Q8 | 0.445 | 0.420 | 0.94 | 1.28 | 0.149 | 0.205 | 1.38 | 1.57 | yes |
| Q9 | 1.361 | 1.460 | 1.07 | 1.39 | 0.904 | 0.694 | 0.77 | 0.74 | yes |
| Q10 | 0.515 | 0.660 | 1.28 | 1.52 | 0.244 | 0.321 | 1.32 | 1.49 | yes |
| Q11 | 0.051 | 0.063 | 1.24 | 1.15 | 0.054 | 0.064 | 1.19 | 1.33 | yes |
| Q12 | 0.600 | 0.697 | 1.16 | 1.29 | 0.217 | 0.229 | 1.06 | 1.31 | yes |
| Q13 | 0.873 | 1.283 | 1.47 | 1.68 | 0.329 | 0.635 | 1.93 | 1.98 | yes |
| Q14 | 0.329 | 0.400 | 1.22 | 1.37 | 0.149 | 0.180 | 1.21 | 1.33 | yes |
| Q15 | 0.643 | 0.830 | 1.29 | 1.44 | 0.296 | 0.327 | 1.10 | 1.40 | yes |
| Q16 | 0.200 | 0.235 | 1.17 | 1.44 | 0.090 | 0.114 | 1.27 | 1.30 | yes |
| Q17 | 0.430 | 0.557 | 1.30 | 1.91 | 0.345 | 0.602 | 1.74 | 1.90 | yes |
| Q18 | 1.052 | 1.232 | 1.17 | 1.42 | 1.217 | 1.567 | 1.29 | 1.48 | yes |
| Q19 | 0.034 | 0.034 | 1.00 | 1.26 | 0.031 | 0.028 | 0.90 | 1.15 | yes |
| Q20 | 0.189 | 0.190 | 1.01 | 1.23 | 0.184 | 0.170 | 0.92 | 1.26 | yes |
| Q21 | 0.538 | 0.662 | 1.23 | 1.53 | 0.260 | 0.299 | 1.15 | 1.49 | yes |
| Q22 | 0.065 | 0.055 | 0.85 | 1.19 | 0.038 | 0.028 | 0.74 | 1.00 | yes |
| total | 12.948 | 15.156 | 1.17 | 1.37 | 6.773 | 8.052 | 1.19 | 1.31 |  |

### pgbench scale 100, 30 s runs (ours/stock tps, higher is better; CPU = server us per transaction, minimum over rounds)

Two passes. "3 / 5" = first pass (3 rounds, all seven modes) / re-run with 5 rounds of tpcb and select-only c=1 because
they swung. Tps is the best round of each side, so one lucky round moves the ratio; read the CPU column.

| mode | clients | stock tps (3 / 5) | ours tps (3 / 5) | ratio (3 / 5) | slice b | stock cpu us/xact (3 / 5) | ours cpu (3 / 5) | cpu ratio (3 / 5) | slice b cpu ratio |
|---|---|---|---|---|---|---|---|---|---|
| tpcb | 1 | 1317 / 700 | 1591 / 671 | 1.21 / 0.96 | 0.85 | 227 / 326 | 311 / 449 | 1.37 / 1.38 | 1.65 |
| tpcb | 8 | 4789 / 3833 | 2763 / 3078 | 0.58 / 0.80 | 0.65 | 285 / 335 | 413 / 489 | 1.45 / 1.46 | 1.74 |
| tpcb | 32 | 9891 / 11486 | 7030 / 10860 | 0.71 / 0.95 | 0.61 | 252 / 203 | 356 / 289 | 1.41 / 1.42 | 1.61 |
| select-only | 1 | 15640 / 26466 | 11664 / 16210 | 0.75 / 0.61 | 0.69 | 38 / 26 | 62 / 48 | 1.63 / 1.85 | 1.71 |
| select-only -M prepared | 1 | 21662 | 18527 | 0.86 | 0.79 | 27 | 35 | 1.30 | 1.48 |
| select-only | 8 | 254944 | 142183 | 0.56 | 0.50 | 19 | 36 | 1.89 | 2.12 |
| select-only | 32 | 209001 | 159278 | 0.76 | 0.67 | 25 | 34 | 1.36 | 1.52 |

CPU per transaction fell 15-20% on tpcb and 10-25% on select-only/prepared since slice b, but stock's CPU per statement is
still 1.3-1.9x lower.

### Create/drop and COPY (`linux-bench.sh ddl`; best of 5 for the first two rows, best of 3 for the third)

| test | stock s | ours s | ours/stock | slice b |
|---|---|---|---|---|
| 100x `create table (int primary key, text)` + drop | 0.112 | 0.174 | 1.55 | 2.93 |
| `\copy` SF1 lineitem (6M rows, csv), no indexes | 5.649 | 6.115 | 1.08 | 2.63 |
| same with `create index on li (l_orderkey)` first | 7.681 | 12.061 | 1.57 | not measured |

Run to run (best of 3 each): create/drop 2.05, 1.54, 1.55; COPY plain 1.12, 1.13, 1.08; COPY + btree 1.41, 1.57.
x86_64 Linux is still not measured.

### Worst gaps now (sorted by impact: ratio times how common the workload is)

1. **Per-statement CPU on the simple read path**: select-only tps 0.56-0.76, CPU 1.3-1.9x stock (the most common
   workload). Parse+analyze+plan is 31% of server CPU, executing 31%, syscalls 20%.
2. **Per-transaction CPU on writes**: tpcb CPU/xact 1.4-1.46x at every client count (tps ratio 0.58-0.95, noisy).
3. **TPC-H Q13 (1.47 serial / 1.93 default) and Q17 (1.30 / 1.74)**. Then Q6 1.30-1.34, Q8 default 1.38, Q10 1.28-1.32,
   Q7, Q15, Q18, Q14 (1.17-1.29); totals 1.17 / 1.19.
4. **COPY into an indexed table 1.41-1.57x** (plain COPY is nearly there at 1.08-1.13).
5. **Create/drop table 1.54-2.05x** (DDL-heavy test suites and migrations; absolute cost is small, about 1.7 ms per pair against 1.1).

At or under 1.05x: Q3/Q4/Q5/Q19/Q20/Q22 serial, Q4/Q9/Q19/Q20/Q22 default.

### Top 5 gaps: profile and proposed task

Profiles: `FERRO_PROFILE=<w> FERRO_PROFILE_SECS=20 scripts/linux-check.sh profile` (perf cpu-clock, 499 Hz, frame
pointers, on-CPU time only; full reports in the volume under build/scratch/profile-*.txt). Percentages are of all server samples.

**1. select-only (profile select-only:8).** Flat: nothing above 6.2% self. Inclusive: `simple_query` 84%;
`query::prepare` 30.8% (`plan_with` 17.8%, `plan_level` 16.5%); `execute_params_ex` 31.3% (`IndexScanNode::next` 23.6%,
of which buffer `Shared::load` 14.9%); kernel entry (`el0_svc`) 20.7%. Self: `__arch_copy_to_user` 6.2%,
`_raw_spin_unlock_irqrestore` 4.6% (socket wakeups), outlined atomics (`ldadd8_relax/rel`, `cas4_acq`, `ldadd4_rel`, `cas8`,
`swp4`) about 9% together (aarch64 baseline target, no LSE), `nbtree::compare` 2.4%, `Guc::lookup` 1.25%,
`clock_gettime` 1.1%, malloc/free about 5%. Proposed task, "simple-query fast path": (a) try `-C target-feature=+lse` for
the arm64 Linux build and measure (arm64 only; x86_64 has real atomics); (b) resolve the GUCs read per statement once per
SET into the session instead of a string lookup per query; (c) a plan cache for the simple protocol keyed by statement
text, or a single-table PK-equality fast path in `plan_level` that skips path enumeration; (d) skip `clock_gettime` per statement when
timing/logging GUCs are off. Target: select-only c=1 CPU 1.6-1.8x -> 1.2x.

**2. tpcb (profile tpcb:8).** 31% of CPU is in syscalls (`el0_svc` 30.7%): self `_raw_spin_unlock_irqrestore` 12.7% (wakeups for
fsync/WAL and socket sends), `__arch_copy_to_user` 3.6%, `__arch_copy_from_user` 2.7%, `clock_gettime` 1.6%,
`__rseq_handle_slowpath` 1%. User side: `simple_query` 75%; `query::prepare` 24.1% (the same planner cost as select-only,
paid for each of tpcb's 7 statements per transaction); `modify::run_with` 24.2% (`Plain::next` 18.4%, `IndexScanNode::next` 15%).
Proposed task, "tpcb statement and commit overhead": the planner share is task 1's; separately count syscalls per transaction with
`strace -c -f` on one backend of each server and remove the extras (one `send` per statement response, no redundant
`lseek`/`fstat`, one WAL `write` + one sync per commit group), and use the cached statement start timestamp instead of
`clock_gettime` in the commit path. Judge it on CPU per transaction (target 1.45x -> 1.2x); the tps ratio swings 0.58-0.95 on this host.

**3. TPC-H Q13 and Q17 (profiles tpch:13, tpch:17, default mode).** Q13 (customer left join orders with
`o_comment not like '%special%requests%'`, group by count): `Node::seq_next` 12.4% (workers) + 6.4% (leader); hash aggregate
(`SimpleHash::insert` 5.2 + 2.8%, `types::hashfn::hash` 4.6 + 2.7%, `hash_groups` 2.4 + 1.5%, `AggNode::finish` 1.8 + 1.1%);
`like::match_nd` 3.8 + 1.7%; hash join `Tab::find` 3.3 + 1.8%; `drop_glue<[Option<Datum>]>` 1.4% (rows dropped one Datum at a time).
Q17 (per-part correlated `avg(l_quantity)`): leader `seq_next` 17.9%, `deform_some` 7.7% + `deform_into` 6.2%, `HashJoin::next` 5.2%,
`Tab::find` 2.9%, `HeapScan::take_copy` 2.6%; io-worker `copy_to_user` 8.3% + `checksum_rows` 2.9%. Almost all the work is on the
leader, which explains 1.74x default against 1.30x serial: the parallel plan is not spreading the lineitem work. Proposed task,
"Q13/Q17": compare `explain` against stock for both queries (Q17 first: find which scan/join runs serially on the leader),
a two-literal substring matcher for `not like '%a%b%'` instead of generic `match_nd`, an int-key fast path in
`SimpleHash::insert`, and release hash-table rows in bulk (arena reset) instead of per-row `drop_glue`.

**4. COPY into a table with a btree (profile copy:idx).** 97% in `copy_from`; **46.3% is index insertion**
(`insert_entries_of`, `insert_once` 44.9%, `Rel::insertonpg` 16.4%, `findinsertloc` 10.4%, `nbtree::compare` 3.8% self,
`keep_natts_fast` 1.2%); `CopyReader::next` 27.5% (CSV parse: `read_line` 4.5%, `attrs_csv` 4.4%, `numeric::set_var_from_str`
1.9%); `heapam::insert_multi` 20.4%; WAL `Buffers::log` 11.5%; allocator `alloc::sweep` 3.9% self. Proposed task, "COPY index
maintenance": insert a batch's index tuples per leaf run under one buffer lock (the held-page path P5-59 added), check the
rightmost-leaf fast path (stock caches the rightmost block for ascending keys; l_orderkey is ascending) is used, and log one
btree insert record per run instead of per tuple. Target 1.57x -> 1.2x.

**5. Create/drop table (profile ddl).** `utility` 70.9%: `create_relation_ext` 49.3% (`CatalogSnapshot::create_table`
28.1%, `create_relation` 25.7%, `define_index_with` 19.2% for the primary key), `drop_table` 21.5% (`perform_deletion`
21.2%, `drop_type_objects` 19%), commit 20%. Self: hash maps keyed `(RelFileLocator, Fork, u32)` 4.95% and SipHash
(`RandomState::hash_one` 1.3%, `sip::Hasher::write` 1.2%), `CatalogSnapshot::proc` 3.1%, `CatalogSnapshot::new` 1.6%,
clones of whole catalog vectors (`Vec<PgClass>`, `Vec<PgType>`, `Vec<PgConstraint>`, ACL tables, `String::clone`) about 3.4% together,
malloc/free 5.6%, kernel file creation (ext4 inode insert, memcg charge) about 4%. Proposed task, "catalog snapshot cost on
DDL": make `CatalogSnapshot` updates copy-on-write per catalog table (`Arc<Vec<..>>` swapped, not cloned and mutated), use the
crate's FxHasher for the `(RelFileLocator, Fork, u32)` maps, and look procs up by index instead of scanning. Target 1.55x -> 1.25x.


## pgbench, scale 100, 30 s runs, best of 3 rounds (ours/stock tps, higher is better), 2026-12-17

Stock and ours alternate order each round. Mac load average 17-24 during the runs (P5-55 on the host). "before" =
slice a ratio (2026-12-15/16, best of 2). CPU = server CPU per transaction in us, minimum of 3 rounds: stock = the
postmaster's exited children (backends), ours = all threads of the process (autovacuum on in both).

| mode | clients | stock tps | ours tps | ratio | before | stock cpu us/xact | ours cpu us/xact | cpu ratio |
|---|---|---|---|---|---|---|---|---|
| tpcb | 1 | 2778 | 2359 | 0.85 | 0.86 | 144 | 238 | 1.65 |
| tpcb | 8 | 8644 | 5612 | 0.65 | 0.65 | 234 | 406 | 1.74 |
| tpcb | 32 | 19613 | 11955 | 0.61 | 0.65 | 184 | 297 | 1.61 |
| select-only | 1 | 21854 | 15020 | 0.69 | 0.54 | 28 | 48 | 1.71 |
| select-only -M prepared | 1 | 25958 | 20404 | 0.79 | 0.70 | 21 | 31 | 1.48 |
| select-only | 8 | 278811 | 140505 | 0.50 | 0.52 | 17 | 36 | 2.12 |
| select-only | 32 | 231512 | 155464 | 0.67 | 0.54 | 23 | 35 | 1.52 |

(Stock tps here is higher than in slice a, 2778 vs 1631 at tpcb c=1, so the VM or its disk was faster this time; only
the ratios compare.) select-only c=8 0.50 against c=32 0.67 is run noise on a loaded host (ours c=8 140k vs c=32 155k).

## TPC-H SF1, best of 3, `psql -A -t` output md5 compared with stock: all 22 queries identical, both modes (2026-12-17)

Serial = `max_parallel_workers_per_gather=0`; default = 2 workers. Time ratio ours/stock, lower is better; "before" = slice a
(2026-12-15/16). Stock and ours alternate per repetition in the same container; Mac load average 17-24 (P5-55 on the host).

| query | serial stock s | serial ours s | serial ratio | serial before | default stock s | default ours s | default ratio | default before |
|---|---|---|---|---|---|---|---|---|
| Q1 | 2.186 | 2.703 | 1.24 | 1.63 | 0.850 | 0.959 | 1.13 | 1.61 |
| Q2 | 0.158 | 0.178 | 1.13 | 0.86 | 0.152 | 0.202 | 1.33 | 0.80 |
| Q3 | 0.424 | 0.607 | 1.43 | 2.76 | 0.196 | 0.247 | 1.26 | 2.51 |
| Q4 | 0.219 | 0.255 | 1.16 | 2.66 | 0.118 | 0.126 | 1.07 | 3.60 |
| Q5 | 0.824 | 0.923 | 1.12 | 1.42 | 0.341 | 0.405 | 1.19 | 1.49 |
| Q6 | 0.281 | 0.528 | 1.88 | 2.96 | 0.128 | 0.151 | 1.18 | 1.98 |
| Q7 | 0.796 | 0.993 | 1.25 | 2.32 | 0.356 | 0.482 | 1.35 | 5.68 |
| Q8 | 0.289 | 0.369 | 1.28 | 1.64 | 0.152 | 0.238 | 1.57 | 1.47 |
| Q9 | 1.350 | 1.877 | 1.39 | 2.79 | 0.900 | 0.663 | 0.74 | 3.34 |
| Q10 | 0.538 | 0.816 | 1.52 | 2.64 | 0.218 | 0.324 | 1.49 | 2.14 |
| Q11 | 0.053 | 0.061 | 1.15 | 1.51 | 0.051 | 0.068 | 1.33 | 1.66 |
| Q12 | 0.585 | 0.757 | 1.29 | 3.39 | 0.206 | 0.269 | 1.31 | 2.95 |
| Q13 | 0.684 | 1.146 | 1.68 | 2.54 | 0.336 | 0.666 | 1.98 | 2.55 |
| Q14 | 0.284 | 0.389 | 1.37 | 2.64 | 0.138 | 0.183 | 1.33 | 1.97 |
| Q15 | 0.589 | 0.848 | 1.44 | 2.37 | 0.278 | 0.390 | 1.40 | 1.89 |
| Q16 | 0.180 | 0.260 | 1.44 | 2.74 | 0.090 | 0.117 | 1.30 | 2.50 |
| Q17 | 0.342 | 0.653 | 1.91 | 3.12 | 0.356 | 0.678 | 1.90 | 3.22 |
| Q18 | 0.832 | 1.178 | 1.42 | 2.33 | 0.974 | 1.438 | 1.48 | 2.42 |
| Q19 | 0.031 | 0.039 | 1.26 | 2.75 | 0.026 | 0.030 | 1.15 | 1.45 |
| Q20 | 0.179 | 0.221 | 1.23 | 1.40 | 0.170 | 0.214 | 1.26 | 1.45 |
| Q21 | 0.507 | 0.778 | 1.53 | 3.99 | 0.235 | 0.351 | 1.49 | 5.96 |
| Q22 | 0.057 | 0.068 | 1.19 | 7.62 | 0.034 | 0.034 | 1.00 | 13.15 |
| total | 11.388 | 15.647 | 1.37 | 2.37 | 6.305 | 8.235 | 1.31 | 2.65 |

Worst default-mode ratios now: Q13 1.98x, Q17 1.90x, Q8 1.57x, Q10 1.49x, Q21 1.49x, Q18 1.48x. Serial: Q17 1.91x, Q6 1.88x,
Q13 1.68x. Stock Q9 default is slower than ours here (0.90 vs 0.66 s; a noisy single best of 3, stock Q9 was 0.48 s in slice a).
The old per-query macOS column is dropped (older than both Linux columns); see the per-task sections.

## Worst gaps now (2026-12-17, everything above 1.05x)

- pgbench tpcb c=32 0.61x, c=8 0.65x, c=1 0.85x: 1.6-1.7x the server CPU per transaction, user time (P5-41, P5-38).
- pgbench select-only c=8 0.50x, c=32 0.67x, c=1 0.69x, prepared 0.79x: per-statement CPU, planner and parse 38%,
  malloc, atomics without LSE (see "Top costs", P5-36c); prepared is the closest, so planning is the main part.
- create/drop table loop 2.93x and COPY lineitem 2.63x (cause not yet profiled; the macOS COPY figure was 1.2x).
- TPC-H serial total 1.37x: Q17 1.91, Q6 1.88, Q13 1.68, Q21 1.53, Q10 1.52, Q15 1.44, Q16 1.44, Q3 1.43, Q18 1.42, Q9 1.39,
  Q14 1.37 and the rest 1.12-1.29 (Q5 1.12, Q2 1.13, Q11 1.15, Q4 1.16, Q22 1.19). Cause not profiled this slice; Q6 is
  a pure scan+filter, so per-tuple scan/expression cost.
- TPC-H default total 1.31x: Q13 1.98, Q17 1.90, Q8 1.57, Q10 1.49, Q21 1.49, Q18 1.48, Q15 1.40, Q7 1.35, Q2 1.33,
  Q11 1.33, Q14 1.33, Q12 1.31, Q16 1.30, Q3 1.26, Q20 1.26, Q5 1.19, Q6 1.18, Q19 1.15, Q1 1.13, Q4 1.07. Only
  Q22 (1.00) and Q9 (0.74, stock noisy) are at parity. Q18 is the hash-join-spill case of P5-49.

## Create/drop and COPY (2026-12-17, best of 3, `scripts/linux-bench.sh ddl`)

| test | stock s | ours s | ours/stock |
|---|---|---|---|
| 100x `create table (int primary key, text)` + drop | 0.123 | 0.360 | 2.93 |
| `\copy` SF1 lineitem (6M rows, csv) into a heap table with no indexes | 5.46 | 14.37 | 2.63 |

(macOS before: create/drop 2.9x, COPY 1.2x; the COPY gap on Linux is new information.) Not measured: x86_64 Linux.

## Profiling on Linux

`scripts/linux-check.sh profile` (header of `scripts/linux-profile.sh`): `FERRO_PROFILE=select-only:32|tpcb:N|tpch:Q[:serial]`,
`FERRO_PROFILE_SECS=20`. Builds `cargo build --profile profiling` (release + `debug=1`, `-Cforce-frame-pointers=yes`
into target/profiling), runs ours on port 54393, `perf record -e cpu-clock -F 499 --call-graph fp -p <server pid>`
(all threads, including parallel workers), prints top self and inclusive costs, keeps the full report and perf.data in
the volume at build/scratch/profile-<workload>.{txt,data}. The container needs `--cap-add SYS_ADMIN --cap-add PERFMON
--security-opt seccomp=unconfined` (the step adds them); `linux-perf` is in the image (docker/Dockerfile). The Docker
VM (kernel 7.0.14-linuxkit) has no hardware counters, so samples are cpu-clock: on-CPU time only, lock waits are
invisible. libc and the outlined atomic helpers have no frame pointers, so their callers are not attributed
(use `--call-graph dwarf` for those). Example (first lines of the select-only c=32 report, % of all samples):

```
# select-only:32, 20s, 6 cpus visible
## self
     4.96%  session  [kernel.kallsyms]  [k] __arch_copy_to_user
     4.05%  session  libc.so.6          [.] cfree
     3.79%  session  ferrogres          [.] __aarch64_ldadd8_relax
     3.53%  session  libc.so.6          [.] malloc
     2.78%  session  ferrogres          [.] __aarch64_ldadd8_rel
     2.31%  session  ferrogres          [.] <guc::Guc>::lookup
```

## Top costs of the worst benchmarks (Linux, one profile each)

### select-only c=32 (0.54x; c=1 and c=8 the same, so per-statement CPU, not contention)

Flat profile, no single symbol above 5%. Shares of the server's on-CPU samples:

1. Parse + analyze + plan per statement: `query::prepare` 37.7% inclusive (`plan_query` 22%, `Planner::scan` 9.8%,
   `best_scan_and_partial` 8.8%), executing 25% (`IndexScanNode::next` 19%). Planning a one-row PK lookup costs more than
   executing it; stock spends far less. Candidates: cheaper planner for single-table equality on a unique index,
   cache of the plan shape per statement text, no expression-tree cloning.
2. malloc/free: about 10% self (`cfree` 4.1, `malloc` 3.5, `__rdl_alloc` 0.95, `free@plt` 0.9, realloc 0.4, malloc@plt 0.4).
3. Atomic read-modify-write through outlined helpers: about 9.5% (`__aarch64_ldadd8_relax` 3.8, `ldadd8_rel` 2.8, `cas4_acq`
   1.4, `ldadd4_rel` 0.8, `cas8_acq_rel` 0.7). The aarch64 baseline target has no LSE, so every atomic is a function call
   (try `-C target-feature=+lse` for the container build), and the shared counters/refcounts (pins, stats, Arc clones)
   bounce between 6 CPUs; callers not attributed (needs dwarf unwinding).
4. Buffer misses: `Shared::load` 11.5% inclusive, `Smgr::read_block` 9%, `pread64` 6.2% (kernel `copy_to_user` 5%): scale 100
   is 1.5 GB against `shared_buffers` 128 MB. Stock reads the same pages, but ours is synchronous preadv (stock
   io_method=worker), so its share is the part to compare; not shown to be a gap.
5. GUC reads: `Guc::lookup` 2.3% + `raw_string` 1.1% + `Guc::int` 0.4% (about 3.8%), still a lookup by name with SipHash
   (`sip::Hasher::write` 0.6%) per read; P5-19 hashed it but not enough.
6. Expression-tree copying in the planner: `Expr::clone` 0.85 + `Vec<Expr>::clone` 0.7 + `Expr::children` 0.8 + `walk_expr` 0.4 +
   `Query::exprs` 0.4 + `drop_glue<Expr>` 0.3 (about 3.5%).
7. btree descent: `BtScan::first` 11% inclusive, `nbtree::deform` 0.95, `nbtree::compare` 0.8 (stock does the same work).
8. Kernel entry/exit and clocks: `el0_svc` 1.1%, `__fget_files` 1.1%, `clock_gettime` (vdso) 1.05%, `check_stack_depth` 0.7%.
9. `checksum_rows` 0.8% (page checksum on each read; stock has SIMD-friendly checksums, check ours is vectorised).
10. Per-statement `BTreeMap<(u32,u16),()>` set iteration (`IntoIter::dying_next` 0.6%) and `Shared::alloc`/`lookup_pin`
    0.5% each: find which per-statement set is built and drained.

### TPC-H Q22, default config (13.2x; serial 7.6x)

Plan differs from stock, and the index-only scan reads the heap:

1. **Index Only Scan touches the heap page for every row.** `explain (analyze, buffers)` of
   `select count(*) from orders where o_custkey < 5000` (50k rows, `Heap Fetches: 0` on both): stock 54 buffers read,
   3.6 ms; ours hit=23696 read=26137 (one per row), 173 ms (48x). `indexscan.rs fetch_with` carries the note "ponytail: we
   read the heap either way"; the visibility map is only consulted for the `Heap Fetches` counter. Profile: `fetch_with`
   33% inclusive, kernel `copy_to_user` 12.4% self (preads of the heap pages), `hot_search_chain` 1.7%. This one fix
   also helps every query that uses an index-only scan.
2. Plan shape: ours puts `Nested Loop Anti Join` (outer: customer, inner: Index Only Scan on orders_o_custkey_idx) above a
   `Gather Merge`/`Sort`, so the 61% of samples in the leader (`NestLoop::next` 61%, `IndexScanNode::next` 40%) run in one
   process; stock puts the anti join below the Gather (Partial GroupAggregate, Sort and Nested Loop Anti Join inside each
   worker) and finishes with `Finalize GroupAggregate`. Parallel-aware partial path for the anti join plus partial
   aggregation above it (P5-12 territory).
3. `types::builtins::TABLE` closure #253 (10% self, parallel workers, probably `substring(text, int, int)` or the text
   comparison in the `= ANY` qual): per-row work in the seq-scan qual `substring(c_phone from 1 for 2) = ANY(...)`.
4. `Array::decode` 1.3 + 0.7% and `array::bounds` 1.0%: the `ANY ('{13,31,...}'::text[])` constant array decoded again for each row.
5. `ExprState::eval_node` 2.4 + 1.6% self, `qual_n` 1.0%, `SubPlanState::eval` 28% inclusive (the InitPlan avg subquery
   value read per row: should be evaluated once and cached as a param).
6. malloc/free: `cfree` 2.6 + 2.3, `malloc` 1.6 + 1.0 (session + workers), per-row allocation in the qual path.
7. `checksum_rows` 2.3% (checksums of the heap/index pages read in item 1).
8. `HeapTuple::deform_some` 1.5%, `varlena::parse` 1.0%, `HeapTuple::parse` 0.8%.
9. `Shared::lookup_pin` 0.9%, `nbtree::compare` 0.8%: index probes per customer row (the same count as stock would do per row).
10. `alloc::fmt::format_inner` 0.9% on the hot path: some `format!` per row or per probe.

Q7 (5.7x) and Q21 (6.0x) default-mode plans still differ from stock's (checked with EXPLAIN in the container): Q7 ours
is a serial nested-loop chain from nation (no parallel hash joins), Q21 ours has Gather below the Semi Join with a Sort and
Gather Merge above the anti join where stock has Gather Merge on top of the whole join: P5-12.

## Asynchronous reads (P5-37a, io_method=worker)

Seq scans hand their look-ahead reads to I/O worker threads (design note in `crates/storage/src/aio.rs`);
`io_method=sync` keeps P5-17's synchronous combined reads, so one binary compares both. Linux container,
2026-12-16, load 5-38 (another agent on the host), runs alternating stock/ours, ratio = ours/stock time.

| run | serial total (22 q) | default total (22 q) |
|---|---|---|
| io_method=sync (= before), best of 3 | 25.47 s, 2.43x | 13.95 s, 2.51x |
| io_method=worker, first version, best of 3 | 26.09 s, 2.30x (stock ran 8% slower) | 14.02 s, 2.54x |

Q1/Q6/Q14/Q12 best of 5 after batching wakeups and reading into the next parallel chunk (final code):

| run | serial (4 q) | default (4 q) | Q1 serial / default | Q6 serial / default |
|---|---|---|---|---|
| sync | 6.88 s, 2.06x | 2.37 s, 1.94x | 3.63 / 1.26 s | 0.68 / 0.24 s |
| worker | 6.83 s, 2.04x | 2.36 s, 1.86x | about the same | 0.65 / 0.25 s |

So with SF1 in the OS page cache (lineitem 0.9 GB against 128 MB shared_buffers) the gain is within noise:
a Q6 serial profile shows the read (copy_to_user 6.4%) and checksum (2.4%) moved to the `io worker`
threads (16.8% of samples), but the session pays the futex wakeup instead (3.5% before batching two reads
per wakeup). A cold cache was tried by dropping the Docker VM's page cache (`echo 3 >
/proc/sys/vm/drop_caches` from a `--privileged --user root` container) before each run: times stayed
the warm ones for stock and ours (Q6 serial stock 0.26-0.28 s, ours 0.68-0.72 s), because the VM's disk
image is cached by macOS, so even a "cold" read is a memory copy here. The benefit needs real storage
latency (an SSD/EBS Linux box), not measured.

pgbench tpcb c=8 (30 s, 2 rounds each order; tpcb has no seq scans): worker 9987/9149/7860/6620 tps,
sync 9522/9110/6178/4576, stock 6500-12473: worker never below sync.

## tpcb concurrency (P5-38)

Linux container, 2026-12-16, host load 6-21 (another agent), pgbench tpcb scale 100. Tools: `FERRO_PROFILE_MODE=waits`
(pg_stat_activity every 10 ms, `FERRO_PROFILE_SERVER=stock` for stock) and `FERRO_PROFILE_MODE=offcpu` (context-switch
stacks weighted by time off CPU) in `scripts/linux-profile.sh`; `FERRO_BENCH_MODES`/`FERRO_BENCH_ROUNDS` in linux-bench.sh.

Where active sessions are (share of samples; ours from off-CPU time, so "CPU" includes run-queue time):

| | stock c=8 | ours c=8 | stock c=32 | ours c=32 |
|---|---|---|---|---|
| WAL flush (stock WALWrite + WalSync, ours WalSync / `lock_or_wait` + fdatasync) | 41% | 50-59% | 51% | 55-59% |
| waiting for the client (ClientRead) | 17% | 14% | 26% | 17-21% |
| row lock (Lock transactionid / tuple, ours `xact_wait`) | 19% | 2% | 11% | 9-11% |
| CPU / run queue | 14% | 24% | 11% | 11% + 8% preempted |
| data file read/write | <1% | 13% (stale bloated data dir) / <1% fresh | 1% | 2% |

Per transaction (`pg_stat_wal`, `pg_stat_io`, /proc CPU of the server, 15 s runs, alternating):

| | stock c=1 | ours c=1 | stock c=8 | ours c=8 | stock c=32 | ours c=32 |
|---|---|---|---|---|---|---|
| WAL bytes | 8267 | 8402 | 7135-7388 | 7023-7220 | 7143-7306 | 6891-7266 |
| WAL fsyncs (1 / commits per flush) | 1.00 | 1.00 | 0.46-0.48 | 0.58-0.59 | 0.13-0.17 | 0.21-0.24 |
| server CPU, us | 199 | 276 | 207-210 | 349-386 | 169-216 | 303-377 |

Both servers are bound by the WAL fsync (the flush pipeline is busy 75-80% of the time in the fdatasync itself, mean
gap between flushes 43-72 us, about 3400-3600 flushes/s for both at c=32). The WAL bytes per commit are the same. So
the tps gap is the batch size: ours puts 4.3 commits in a flush at c=32 where stock puts 6.1. Ours has as many
sessions waiting on the flush (about 17 of 32), but each one waits longer (Little's law: 1.14 ms against 0.73 ms,
nearly 4 flush cycles against 2.5). Ours uses 1.4x (c=1) to 1.8x (c=8/32) the server CPU per transaction, and that
overhead grows with clients, where stock's stays flat. At c=32 ours plus pgbench fill the container's 6 CPUs, so
woken waiters sit in the run queue (8% preempted), and the time between "my flush is done" and "running again" is
counted inside the commit wait.

Fixed (matches xlog.c XLogFlush / lwlock.c LWLockAcquireOrWait, lmgr.c XactLockTableWait):
- WAL write lock: a waiter returned only once it saw the lock *free*. Under load the next writer already holds it again,
  so a waiter whose commit had just been flushed sat through one more flush. It now returns at the next release (a
  release counter), as stock's waiters do.
- `XactLockTableWait` checked the xid, then waited on the condvar without the lock the ender notifies under. An end in
  between was missed until the 10 ms poll. It now checks again under `ended_lock`, and `notify_ended` takes that lock.
- Tried and dropped: taking a fresh WAL copy after getting the write lock (try-lock of the WAL mutex). Commits per flush
  did not change.

Before/after (ours only, same container run, alternating, 15 s, 3 rounds; tps): c=1 1477/1868/1463 → 1718/1682/1785,
c=8 9914/4981/10199 → 10437/7488/7926, c=32 8238/14087/11256 → 14511/5307/14474. Against stock (linux-bench, 20 s,
best of 3): before 0.92 / 0.78 / 0.68 (c=1/8/32), after 0.64-0.62 / 0.81-0.83 / 0.69-0.72. Stock c=1 rose from 1920
to 3640 tps between those runs as fsyncs got faster on the host, and a faster fsync leaves more of the c=1 time to
CPU. The fsync latency of the Docker VM's disk (a file on the busy Mac) moves tps by up to +-50% from one run to the
next. So neither fix is measurable here: both are correctness and latency fixes.

Left (by size): CPU per transaction, which is the lever at c=8/32 because batch size follows how fast sessions get
back to COMMIT. Next come the contention-only costs. bufmgr's page waits (a page out for change) share one global
`io` mutex and condvar: every put-back takes the mutex and wakes all waiters while anyone waits (1.8% of session time
off CPU at c=32). Every transaction end wakes all `XactLockTableWait` waiters. Unix-socket sends to pgbench are 10% of
server CPU at c=8 (the wakeup), probably the same for stock (not profiled: no frame pointers). Measuring the gap
properly needs a Linux box with a real disk.

## P5-41 CPU per transaction

Linux container, 2026-12-16, host load 8-24 (other work on the Mac), pgbench tpcb scale 100. CPU per
transaction = backend CPU / transactions (`/proc` utime+stime): stock = the postmaster's exited children (the
pgbench backends), ours = the `session` threads; autovacuum off on both, alternating stock / ours-before /
ours-after, 15 s runs (sync commit) or 10 s (`synchronous_commit=off`, `-c` via PGOPTIONS). The VM counts
host steal as CPU, so ours swings +-30% run to run (stock less: its backends stay at 135-170 us); min and
median of 4-5 rounds, us per transaction:

| | stock c=1 | before c=1 | after c=1 | stock c=8 | before c=8 | after c=8 |
|---|---|---|---|---|---|---|
| tpcb, whole server, min / median | 138 / 140 | 229 / 259 | 221 / 312 | 223 / 227 | 364 / 397 | 339 / 351 |
| tpcb, backends, min / median | 139 / 140 | 221 / 235 | 208 / 236 | 207 / 288 | 333 / 445 | 332 / 421 |
| tpcb sync off, backends, min / median | 135 / 155 | 272 / 299 | 279 / 299 | 202 / 208 | 307 / 317 | 278 / 299 |

So about 5% less CPU per transaction at c=1 (by the minimums) and 5-9% at c=8; ours stays at 1.5x (c=1) to
1.4-1.6x (c=8) stock. User time is the whole gap: stock spends 78-84 us user + 56-63 us system per transaction
at c=1, ours 160-190 user + 48-56 system (kernel work is the same: socket sends with the client wakeup, WAL
fdatasync, data file reads/writes; `pg_stat_io` per transaction is equal: 1.7-1.8 reads, 0.5-0.7 writes; WAL
record mix per transaction identical by `pg_waldump --stats`).

Per statement, `synchronous_commit=off`, c=1, user us (stock / ours): `SELECT 1` 5-7 / 12-15, `BEGIN; END`
4-5 / 9-12, the tpcb SELECT by aid 14-16 / 38-47, UPDATE accounts 17-18 / 48-53, UPDATE branches 19-25 /
55-71, INSERT history 11 / 30-31. Every statement pays about 7 us more for the protocol and session
round, and the planned ones 15-40 us more on top.

Where ours spends user time (cpu-clock, tpcb c=8, after): plan 19%, analyze 8%, parse 7%, prepare_full
rest (locks, permissions, fold) 7%, rewrite 2% = 43% front end (crates/query plan/analyze/rewrite and
crates/parser, P5-36b); executor startup (expression compile, index keys, `open_indexes`) 7%, index scan
(btree descent, heap fetch, HOT chain) 7.5%, prune on access 4.4% (same prune rate as stock: 0.9 per
transaction, most of it the `FPI_FOR_HINT` image), heap update + WAL record 4.7%, commit 6%, session and
protocol 21% (message read and decode, `with_query_ctx`, statement start/finish, dropping the plan trees). Allocator (malloc/free) is about 10% of all
samples, spread over everything; the parser's keyword binary search 1.2%.

Landed (each a few tenths to 2% of samples; SipHash 2.1% -> 0.4%, `__fget_files` 1.7% -> 0.5%, ppoll 2.2% ->
epoll 0.9%, role lookup 0.6% -> 0):
- `storage::FastMap`/`FastSet` (the buffer tables' FxHash-style hasher, moved to lib.rs) for a session's held
  and touched pages, the clog page cache and its async-commit LSN groups, the executor's `Layout` (a newtype
  so `Layout::new()` call sites stay), the session's prepared statement and portal maps.
- Prune on access reads tuple headers in place (`HeapTuple::parse_ref`), no copy of every tuple on the page.
- `with_query_ctx` looks the role's `rolsuper` up again only when role, session_authorization or the
  catalogs changed (a SET ROLE forces it).
- A session keeps its `pg_stat_activity` slot: no shared map read lock and Arc clone three times a statement.
- One copy of the query text per Query message; the activity slot's query and application name are
  overwritten in place.
- `Buffers::log` copies the logged page into the buffer taken at hand-out instead of a new 8 kB allocation.
- The idle wait uses an epoll set made once per connection on Linux (latch.c WaitEventSet); `poll` looked
  both fds up on every call, which in a threaded server takes a file reference each time.

Not CPU-significant (checked): bufmgr page waits (`Shared::wake`) and the row-lock waiters' wake at
transaction end are under 0.2% of samples; futex wakes are the WAL flush group's (1.8%, as stock's).

Left: the front end (43%, P5-36b). With `synchronous_commit=off` ours is 2x stock: our WAL writer flushes
every `wal_writer_delay` only, where stock's backends also wake it every `wal_writer_flush_after` (1 MB), so
async commits stay unflushed 4x longer and their hint bits can't be set (clog commit-LSN lookups, longer HOT
chain walks: 16% of an UPDATE branches profile). Threads share one fd table, so every fd syscall takes a
file reference (`__fget_files`, still 0.5% from send/recv/pread). Measuring 5% steps needs a quiet host.

## P5-40 executor (TPC-H, same plans as stock)

Linux container, 2026-12-16, `FERRO_BENCH='tpch 3 18 12 21 3 2' scripts/linux-check.sh bench` (Q18 and Q2 again
best of 5, they were noisy), ours/stock seconds, ours seconds in brackets. Before = main at P5-41's merge, after =
p5-40. Output md5 identical to stock in every run. The host was busy (lead's batch check), stock times varied by +-15%.

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q18 | 2.21 (2.39) | 1.83 (1.95) | 2.93 (2.82) | 2.52 (2.59) |
| Q12 | 3.40 (1.88) | 2.32 (1.31) | 2.81 (0.58) | 1.92 (0.40) |
| Q21 | 4.08 (1.94) | 2.78 (1.33) | 3.46 (0.73) | 2.51 (0.53) |
| Q3 | 2.90 (1.17) | 1.94 (0.83) | 2.57 (0.52) | 2.07 (0.39) |
| Q2 | 2.19 (0.37) | 1.91 (0.31) | 2.28 (0.33) | 2.02 (0.29) |

What changed: built-in comparators inlined in `exec::compare`; FxHash for the hash join, hashed subplan and RowSet;
a parameterized nested loop rescans its index scan in place and now reads its inner side as it joins (no tuplestore
per outer row), so a semi/anti/inner-unique join stops at its first match (nodeNestloop.c `single_match`; Q21's
anti join read 2.5 inner rows per outer row, stock 0.9); `= ANY(const array)` decodes the array once at compile time
(Q12 decoded `'{MAIL,SHIP}'` per row, 10%); `bpchareq` stops at the first differing byte instead of trimming both
sides; array elements and spilled hash rows decode short values inline (no Arc each); sorted Agg and index scans
reuse row buffers.

What is left is mostly in storage (not P5-40's paths), from the profiles after:

1. Tuple deform: `HeapTuple::deform_some`/`deform_into`/`value_at` are 15-20% of Q12/Q21/Q3 (the seq scan of
   lineitem/orders runs 2-3x stock under EXPLAIN ANALYZE). Ours deforms every needed column of each row into owned
   Datums before the qual; stock deforms lazily up to the attribute a qual or hash key reads, so a filtered-out or
   unmatched row costs it less.
2. Index fetch per row: `Transaction::fetch_hot` 23% of Q18 (`hot_chain` copies each tuple, `p[s..s+l].to_vec()`,
   then frees it), btree descent per rescan (`BtScan::first` 17% of Q21, `nbtree::compare` 5-10%).
3. Q18 default: the non-parallel inner (GroupAggregate over the lineitem index scan) runs in all 3 processes, as in
   stock, but ours takes 3.0 s each against 2.0 s serial (stock 1.4 s against 1.1 s): buffer-pin contention between
   threads scanning the same pages.
4. `smgr::db_path` formats the relation path on every block read (`format_inner` ~1% of Q18/Q3).
5. Hash join batches (Q2, 8 batches): spill encode/decode and freeing rows per batch (`Table::reset`) ~25% of Q2.

## P5-57 COPY FROM (Linux container)

`\copy li from lineitem.csv (format csv, delimiter '|')`, SF1 lineitem (6,001,215 rows, 754 MB) into the
16-column `li` table of `linux-bench.sh ddl` (int, numeric, text, date; no bpchar), best of 3, 6 CPUs; WAL = LSN
difference around the COPY. Plain = `truncate li` first (separate transaction), index = one btree on `l_orderkey`
created before, freeze = `begin; truncate li; copy ... freeze; commit`.

| | stock s (before / after run) | before s | after s | before/stock | after/stock | WAL MB stock / ours |
|---|---|---|---|---|---|---|
| plain | 5.45 / 5.29 | 13.89 | 6.77 | 2.55 | 1.28 | 639 / 639 |
| btree index | 8.00 / 7.69 | 33.53 | 17.41 | 4.19 | 2.26 | 1023 / 1023 |
| FREEZE | 5.85 / 6.40 | 14.96 | 6.80 | 2.56 | 1.06 | 639 / 639 |

(stock column: the before run / the after run. The Mac's load was 16-24 during all runs, so stock's own times
moved 5.3-8.2 s within a run; ratios use each run's best. Two earlier after-runs gave plain 1.23 and FREEZE
1.19-1.20, which is the more likely FREEZE figure.)

The heap side already matched stock (CopyMultiInsertBuffer of 1000 rows / 64 kB, a BulkInsertState,
XLOG_HEAP2_MULTI_INSERT per page, same WAL bytes). The profile before was 70% `CopyReader::next`: per row a
lossy `String` of the line for the error context, per field a `Vec` for the value, a `String` clone of the column
name and of the value for the context, a SipHash `type_io` lookup (and a second per-row lookup for the
"writing values of type" check), `date_in` through the general parser (a `Vec<Field>` of `String`s per date), and
`read_line` / `attrs_csv` pushing byte by byte. What changed:

- fields parsed into one reused buffer with ranges (`attribute_buf` / `raw_fields`), plain runs copied with
  one scan; `read_line` skips bytes that mean nothing in bulk; UTF-8 checked once per row (a field alone only
  if the row's buffer isn't valid or the field doesn't start/end on a character boundary);
- the error context's line, column and value are filled in only when converting fails;
- input functions looked up once per column (`typeio::plain_input`: plain built-in types; domains, reg* and
  bytea/char keep `typeio::input`); the type-writability check hoisted out of the row loop;
- `date_in` takes valid ISO `YYYY-MM-DD` without the general parser; text and short numeric input build an
  inline `Datum` (no Arc copy); `set_var_from_str` sizes its digit buffer once;
- heap extension grows the file once per batch (`Pool::extend_by`, `Smgr::zero_extend_by`: `posix_fallocate`
  past 8 blocks on Linux, as `mdzeroextend`) instead of a pwrite of zeros per block;
- btree inserts use the cached rightmost leaf (`_bt_search_insert`'s fast path, set by `_bt_insertonpg` once
  the tree is `BTREE_FASTPATH_MIN_LEVEL` high), which ascending keys (`l_orderkey`) hit every time.

Left:

1. With an index, 2.3x: the btree insert itself, ~60% of the run. Each insert copies the leaf out of the pool
   (`read_page`, 13%), assembles and inserts its WAL record through `Buffers::log` (11%), and locks/unlocks
   through the pool (7.5% each); dedup passes on the duplicate keys 4%. Working on the held buffer in place
   instead of a copy is buffer-manager design work for its own task.
2. Plain, 1.2x: the profile is flat. The socket copy (`__arch_copy_from_user`, 7.6%) is stock's too; then field
   splitting 7.5%, `read_line` 6%, tuple forming (`fill_data` 4%), the pool's `held` map looked up per tuple in
   `insert_multi`/`put` (~5.7%), numeric parsing's `Vec`s.

## P5-59 btree and heap inserts change the held page in place (Linux container)

COPY as in P5-57 (SF1 lineitem into the 16-column table, best of 3, a checkpoint before each COPY; WAL = insert LSN
difference), plain and with one btree on `l_orderkey`; pgbench tpcb scale 100, 15 s, best of 4 (CPU us per
transaction: stock = its backends, ours = the whole server), before = main run in the same hour as after. ours/stock:

| | before | after |
|---|---|---|
| COPY plain | 1.19 (6.89 s / 5.81) | 1.13 (6.54 s / 5.79) |
| COPY btree index | 2.16 (17.60 s / 8.14) | 1.46 (11.29 s / 7.74) |
| tpcb c=1, CPU us/xact (min) | 1.53 (230 / 150) | 1.53 (213 / 139) |
| tpcb c=8, CPU us/xact (min) | 1.48 (340 / 229) | 1.43 (325 / 228) |

(pgbench: both with P5-36d; ours' medians c=1 248 -> 226 us, c=8 noisy, host load 1.5-7; the VM swings +-30%.)

WAL: COPY 1073 MB both (stock 1073-1283 MB: its checkpoints fell inside the COPY in some rounds, adding images). A
mixed workload (COPY of 20k rows into a table with two btrees, one unique; inserts, a checkpoint, more inserts,
updates, deletes, INSERT ... SELECT) dumped with `pg_waldump` and normalized (LSNs, xids, relfilenodes): main and this
branch give the identical record list; against stock every Heap, Heap2 and Btree record matches in count, size and
image size, and stock has 4 more `FPI_FOR_HINT` (as main does: catalog hint bits).

What changed:

- A page held for change is the frame's own page (its `Box` is moved out of the slot, which is the exclusive content
  lock), so changing it there is stock's in-place change. `Pool::held_mut` hands it out for a change its own record
  covers: no copy as of hand-out (which `Pool::page` keeps to find unlogged changes); if no record covers it by the
  time it is let go (an error came first), it is logged whole as an image. Design note in the bufmgr module doc
  (pins, content lock, `BM_DIRTY` before the unlock, FPI of the changed page, WAL flushed before a frame is written,
  checksums set at write).
- `Buffers::log` no longer copies the logged page into the guard's baseline: it drops the baseline (a later
  `Pool::page` copies the page again). The guard's unlock then has no 8 kB compare.
- Btree insert (`_bt_doinsert` to `_bt_insertonpg`): the leaf is locked and read in place, the new item goes in with
  `PageAddItem` on the held page, the record registers just the tuple. Splits, dedup and LP_DEAD/bottom-up passes keep
  working on a copy (once per page fill). The metapage is read in place; on the fast path not at all: the cached
  rightmost leaf keeps the metapage's `allequalimage` with it (stock's `rd_amcache`).
- Heap: `put` (RelationPutHeapTuple) adds in place; `heap_multi_insert` fills its page in one hold with no per-row
  pool lookups (BulkInsertState's pinned buffer).
- `Pool::hold` looks the block up once; WAL records are assembled with one copy of their data (was two, plus one of
  each image); `keep_natts_fast` and dedup's pending lists without allocations; the session's target-block map uses
  FxHash and isn't written again for the same block.

Left (COPY with index, profile after): the btree insert is ~42% of the run: WAL insertion (`insert_crc`, the WAL
writes: inherent) 7%, dedup passes 5%, the leaf binary search (`compare`) 4-5%, index tuple forming and
`mkscankey` 5% (allocations), dirty-page evictions by the backend 4%. tpcb's CPU is front-end bound (P5-41); its
write path was not the gap.

## P5-60 heap update/delete/lock change the held page in place (macOS)

macOS, 2026-12-17, host load 7-25 (other agents, the Linux container). pgbench tpcb scale 100 (one template loaded
by stock, cloned with `cp -c` before every run, so each starts from the same files), autovacuum off on both, 30 s
runs, stock / main (c98bd946) / this branch alternating, 6 rounds. CPU per transaction = whole-server CPU (`ps` time
of stock's postmaster and all its children; ours: the process) from t=3 s to t=27 s, over tps x 24 s. us per
transaction, min / median of 6, and best tps:

| | stock | main | ratio | after | ratio |
|---|---|---|---|---|---|
| c=1 CPU us/xact, min / median | 192 / 243 | 329 / 363 | 1.71 / 1.49 | 224 / 348 | 1.17 / 1.43 |
| c=8 CPU us/xact, min / median | 247 / 282 | 330 / 384 | 1.34 / 1.36 | 333 / 399 | 1.35 / 1.41 |
| best tps c=1 / c=8 | 2148 / 11017 | 869 / 6703 | | 1864 / 7981 | |

Within the noise (runs swing 30-50% on this host; the c=1 minimum of 224 is one run). The change can't show at this
noise level: a `sample` profile of the branch at c=1 (18 s of the server) has the session 69% blocked in `pread` (the
cloned data files are not in the OS cache; stock reads the same blocks) and 10% in the commit's WAL write; of the
~2700 on-CPU session samples heap update is 77 (3%: `log_lock` 24, `log_update` 13, mostly `Buffers::log`'s record
assembly with the image CRC, inherent), on-access prune 101 (4%: hints, `satisfies_vacuum`, `repair_fragmentation`,
`log_prune`), btree insert 52, the rest the front end and session (P5-41). The write path was not the gap.

What changed:

- `heap_update` (HOT and the old/new page pair), `heap_delete`, `heap_lock_tuple`'s and heap_update's
  `XLOG_HEAP_LOCK`, speculative insert / confirm / abort, `heap_inplace_update` and the prune's page changes go
  through `Pool::held_mut` (P5-59's design note in bufmgr.rs): no 8 kB copy as of hand-out per changed page. The
  two-page update still locks both pages in block order (`put_anywhere`'s `other`), unchanged.
- Read-only looks under the lock use `Pool::lock_page`, which never copied: `clear_all_visible`'s and `vm_clear`'s
  flag/bit tests (held_mut only when a bit really clears, so the record registers exactly the pages changed),
  `only_tuple` (XLOG_HEAP_INIT_PAGE test, also on every insert since P5-59: it was taking a copy after the in-place
  insert), `log_update`'s LSN test, the prune's plan and `log_prune`'s LSN.
- The prune plan's root and heap-only offset lists are sized once (8 of 80 prune samples were `Vec` growth).

WAL: a mixed workload (3000-row table with a primary key and an index on another column; HOT updates, updates of the
key, updates too big for the page, updates of an indexed column, deletes, FOR UPDATE / SHARE / KEY SHARE / NO KEY
UPDATE locks then updates, repeated updates for on-access pruning, ON CONFLICT DO UPDATE / DO NOTHING, a checkpoint,
then more updates/deletes/locks for images) dumped with `pg_waldump` from the insert LSN before to after, normalized
(LSNs, xids, relfilenodes): main and this branch give the identical record list (2792 records); against stock every
record matches in type, count and size except one btree DELETE (Heap: 576 UPDATE, 10 UPDATE+INIT, 65 HOT_UPDATE, 120
DELETE, 746 LOCK, 1 CONFIRM; Heap2: 60 PRUNE_ON_ACCESS; 3 FPI_FOR_HINT). Differences, both as on main: the first HOT_UPDATE after the checkpoint
has `XLH_UPDATE_PREFIX_FROM_OLD` set in stock's flags but not ours (it carries an image, so the flag is unused on
replay), and one btree bottom-up deletion removes a different set of items (98+21 vs 81), which shifts the
following INSERT_LEAF offsets.

Left: the on-access prune still copies the page once (`Pool::get`) to re-test it before the cleanup-lock check,
because a hold counts as a pin there (0.1% of samples, not worth the reorder). Measuring a few % needs a quiet host or
the Linux container.

## P5-52 tpcb baseline after P5-59/P5-60, and backend eviction writes (Linux container)

Linux container, 2026-12-17 (main 21e8c1c1), host load 1.5-12.5 (the lead's batch check on the Mac). pgbench tpcb
scale 100, 20 s runs, a `CHECKPOINT` before each, stock / ours / stock with `bgwriter_lru_maxpages=0` alternating, 3
rounds; stock with `track_io_timing=on` for its write times. CPU per transaction as linux-bench.sh (stock = its
backends, ours = the whole server). Best tps and min CPU of 3:

| | stock tps | ours tps | ours/stock | stock CPU us/xact | ours CPU us/xact | ours/stock | stock, no bgwriter: tps / CPU |
|---|---|---|---|---|---|---|---|
| c=1 | 1083 | 860 | 0.79 | 310 | 468 | 1.51 | 867 / 288 |
| c=8 | 4158 | 3894 | 0.94 | 338 | 454 | 1.34 | 2618 / 314 |
| c=32 | 10911 | 6120 | 0.56 | 249 | 466 | 1.87 | 11132 / 252 |

Very noisy: the same server's tps swung 1.5-2x between rounds (stock c=32 6508-10911, ours c=32 3682-6120, stock
c=8 2786-4158, stock without bgwriter c=8 1334-2618); the container's fsync latency sets tps. CPU per transaction
is steadier (+-10%). The c=8 ratio is within that noise of P5-38's 0.81-0.83; c=32 is lower than its 0.69-0.72.

Dirty-page writes per transaction (`pg_stat_io`, object relation, context normal), range over 3 rounds:

| | c=1 | c=8 | c=32 |
|---|---|---|---|
| stock backends | 0.20-0.74 | 0.88-1.01 | 0.87-0.91 |
| stock bgwriter (`buffers_clean`) | 0.28-0.35 | 0.09-0.15 | 0.04-0.08 |
| stock backend write time, us/xact | 2.2-6.4 | 9-17 | 14-20 |
| stock without bgwriter: backends | 0.48-0.76 | 0.71-1.06 | 0.92-0.94 |
| ours backends (all evictions) | 0.56-0.86 | 1.05-1.26 | 0.89-0.97 |

Evictions per transaction are the same (stock 1.67-1.69, ours 1.66-1.76); checkpointer writes are ~0.01 (the
`CHECKPOINT` before each run). Stock's bgwriter takes 27-58% of the dirty writes at c=1 but only 4-15% at c=8/32:
its LRU scan cleans up to `bgwriter_lru_multiplier` x the recent allocations ahead of the clock hand, and in tpcb
the frames ahead of the hand are mostly re-dirtied hot pages with usage counts left (skipped), so backends still
write ~0.9 per transaction themselves.

Share of ours' session time writing dirty victims:

| | c=8 | c=32 |
|---|---|---|
| wall: `DataFileWrite` samples of active sessions (`FERRO_PROFILE_MODE=waits`; ours wraps the whole `evict`, WAL flush included) | 0.55% (85 / 15498) | 0.66% (404 / 61404) |
| stock, same (`smgrwrite` only) | 0.54% (77 / 14239) | 0.34% (214 / 62491) |
| on-CPU: `Shared::evict` inclusive (`FERRO_PROFILE=tpcb:N`, cpu-clock) | 2.20% | 2.25% |
| of which `write_page` (pwrite 8 kB, checksum 0.12-0.15%) | 1.99% | 2.16% |

The WAL flush before a victim write doesn't show (the victims' LSNs are long flushed). So backend eviction writes
are ~2.2% of session CPU and under 1% of session wall time at c=8 and c=32, and a stock-like bgwriter would move
4-15% of them, i.e. ~0.1-0.3% of session CPU, to another thread. Stock with and without its bgwriter is the same
within the noise (c=32 10911 vs 11132 tps, CPU 249 vs 252). Not built: task closed under the ~5% bar.

Seen on the way, not chased: in the waits profile (the reused, older bench data dir of linux-profile.sh, port 54393)
ours had `DataFileRead` in 19% of active samples at c=8 against stock's 4%; the fresh dirs of the bench above do
the same evictions (reads) per transaction as stock, so this looks like the stale, bloated data dir (as in P5-38),
worth a check on a fresh dir. At c=32 stock's sessions wait on `LWLock WALWrite` 67% / `WalSync` 3%, ours
`WalSync` 45%: the flush pipeline as in P5-38.

## P5-63 tpcb CPU per transaction as clients grow (Linux container)

Linux container, 2026-12-17, pgbench tpcb scale 100, 20 s runs. Host load 25-50 (other containers and agents),
and in the last runs the Docker VM was swapping (2.6 of 3 GB swap used, I/O pressure 50%), so tps swung 2-4x and
CPU per transaction 30-100% between rounds of the same server: the benchmarks below can't show a 10% change. The
profiles (shares of one run) are the evidence.

What grew from c=1 to c=32 (`FERRO_PROFILE=tpcb:N`, cpu-clock, inclusive share; and `FERRO_PROFILE_MODE=offcpu`):

| c=32, main | on-CPU | off-CPU (of all server threads' time) | c=1 |
|---|---|---|---|
| WAL flush waiters copying the unwritten WAL (`take_chunk` 3.6%, its `realloc` 3.2%, under the WAL lock) | ~7% | WAL lock waits 5.5% (flush 1.9%, inserts 3.6%), `munmap` of the copies | <1% |
| kernel softirq / IRQ (wakeups, scheduler) | 6.9% | | <1% |
| futex: every xact end woke every row-lock waiter; every page put-back woke every page waiter (one mutex) | 2.2% | page-wait mutex 1.5% | <1% |
| backend eviction writes (`evict`; P5-52: same count as stock, depends on the dirty pool, not on clients) | 4.2% | | <1% |

Every commit copied everything inserted but not yet written (`Wal::take_chunk`) under the WAL insert lock before
it even tried the write lock, and again after each wake while another flush held it. At c=32 about 17 sessions
wait per flush, each copying tens of kB two or three times; copies over 256 kB were mapped and unmapped by the
allocator. Stock's waiters copy nothing (`LWLockAcquireOrWait`, then the holder writes up to `insertpos`).
Not growing with clients: snapshot building (`snapshot_for` 0.5-0.8% self), `ProcArrayLock` waits (<0.2% of
off-CPU), the lock manager (fast path, not in the profiles), buffer mapping partitions (not in the profiles).

Landed:

- WAL flush (xlog.c XLogFlush shape): the write lock is taken under the WAL lock only if free, and only its
  holder copies the WAL, everything inserted so far; a busy lock means wait for its next release, then check the
  flushed LSN without any lock (`Take::Busy`). The copy goes into a buffer kept with the write lock (no
  map/unmap per flush). WAL-before-data and flush-before-ack unchanged: a commit returns only once `flushed`
  covers its record.
- `XactLockTableWait`: 16 condvars by xid, each with a waiter count; an end wakes only the shards of its xids and
  skips shards nobody waits on (stock waits on the xid's own lock).
- bufmgr page waits (`WaitIO`, cleanup-lock pins, frameless blocks): 16 mutex/condvar shards by frame, so a
  put-back takes no global mutex and wakes only its shard's waiters.

After, c=32: `take_chunk`/`realloc` gone from the profile, `flush_upto` 7.7% -> 4.3% (now the leaders' write and
fdatasync), softirq 6.9% -> 1.7%, `do_futex` 2.2% -> 1.7%; off-CPU: WAL lock waits 5.5% -> 0.2%, page-wait mutex
1.5% -> 0. Off-CPU at c=32 is now 45% commit flush wait, 28% client, 7% row lock (stock in P5-38: 51/26/11).

CPU us per transaction (stock = its backends, ours = the whole server), min of 3-4 rounds:

| run | stock c=1 / c=8 / c=32 | ours c=1 / c=8 / c=32 | ratio c=1 / c=8 / c=32 |
|---|---|---|---|
| main, linux-bench | 287 / 367 / 325 | 466 / 678 / 536 | 1.62 / 1.85 / 1.65 |
| branch, linux-bench, 30 min later | 199 / 265 / 227 | 280 / 558 / 325 | 1.41 / 2.11 / 1.43 |
| branch, linux-bench, Mac tests running | 306 / 352 / 273 | 494 / 533 / 456 | 1.61 / 1.51 / 1.67 |
| main, linux-bench, right after | 484 / 373 / 242 | 825 / 543 / 347 | 1.70 / 1.46 / 1.43 |
| one container, stock / main / branch rotating, VM swapping | 450 / 442 / 399 | main 942 / 636 / 557, branch 736 / 668 / 541 | branch 1.64 / 1.51 / 1.36 |

So within the noise; the ratio no longer rises from c=8 to c=32 in most runs, but that needs a quiet Linux box to
confirm. Left: the c=1 gap itself (front end, P5-36/P5-41), WAL inserts still under one mutex (stock: 8 insertion
locks; its waits are now 0.2% of off-CPU, so not urgent), on-access prune recomputes the horizon from every slot on
each check (`horizon` 0.5% self at c=32; stock's GlobalVisState keeps bounds per snapshot).

## P5-49 Parallel Hash batch files (shared tuplestore)

Linux container (6 CPUs), 2026-12-17, `FERRO_BENCH='tpch 5 9 21 18 13' scripts/linux-check.sh bench`, best of 5,
before = main (56401259) and after = p5-49 in two runs; ours/stock (ours seconds). Output md5 identical to stock
in every run. The host was busier in the after run (stock's own serial times rose 10-30%): read the ours seconds too.

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q9 | 1.16 (1.37) | 1.11 (1.54) | 0.95 (0.77) | 0.77 (0.69) |
| Q21 | 1.69 (0.78) | 1.63 (0.83) | 1.66 (0.35) | 1.58 (0.37) |
| Q18 | 1.31 (1.21) | 1.28 (1.27) | 1.72 (1.72) | 1.45 (1.43) |
| Q13 | 1.71 (1.03) | 1.56 (1.23) | 1.93 (0.65) | 1.96 (0.67) |

On Linux Q9 default was never 3-4x (that was macOS, P5-48): our default plan differs from stock's (the `p_name like
'%green%'` estimate, P5-53) and puts a Parallel Hash of 8 batches (stock's plan has none) over orders; it moved
0.77 -> 0.69 s. Synthetic: `hb_inner` (1M rows: id, `md5(id)`, `id % 100`) joined to `hb_outer` (2M rows),
`parallel_workers = 4` on both, `select sum(length(i.t)), sum(o.x), sum(i.v) ...`, best of 5, seconds, same
container, before and after back to back:

| work_mem, workers | batches | stock | before | after |
|---|---|---|---|---|
| 4MB, 2 | 16 | 0.24 | 0.73 (3.1) | 0.35 (1.6) |
| 4MB, 4 | 16 | 0.16 | 0.59 (3.5) | 0.24 (1.5) |
| 64MB, 4 | 1 | 0.20-0.22 | 0.26 (1.3) | 0.24 (1.1) |

Buckets/Batches/Memory Usage as stock's in every case (16 batches: 5984kB and 6016kB). The spilling join now costs
ours about what the 1-batch one does; stock's gets faster with batches (cache). What's left in its profile is not
the batch files (encode 1.4%, decode 2.5%, building a batch's table 0.8%): `length(text)` 24% (the builtin, P5-48),
row clones and frees, the scans. Q9 off-CPU (20 s, `FERRO_PROFILE_MODE=offcpu`): no batch file lock left, `open(2)`
only where a participant creates its file of a batch (8 ms); Parallel Hash waits are the barriers (~180 ms over
~28 runs) and the state lock per 32kB chunk while loading
a batch (119 ms).

What landed:

- `storage::buffile::SharedStore` (sharedtuplestore.c): each participant writes its own file per batch through a
  `StoreWriter` (a `BufFile`, so the session's 64kB/8kB buffering, `MAX_OPEN` and `temp_file_limit` apply; no lock),
  cut into ~32kB chunks at record ends (`STS_CHUNK_PAGES`); `finish` (`sts_end_write`) hands the file and its chunk
  ends to the store. A `StoreReader` takes the next chunk under the store's lock and preads it (one lock per chunk,
  `sts_parallel_scan_next`). The store deletes its files when the last participant drops it. `SharedFile` stays for
  logical replication's spool only.
- phj.rs: inserts take the state lock only for a new 32kB chunk or a later batch's preallocation, as stock's
  `ExecParallelHashTupleAlloc`/`TuplePrealloc`; batch 0's rows collect per participant chunk; counters are kept per
  participant and merged (`ExecParallelHashMergeCounters`). Growing the batches is a grow barrier for the
  participants still hashing: each ends its writes and hands over its rows (ELECT), the last to arrive reallocates,
  then all repartition together, batch 0's chunks from a shared queue and the old files by chunks, records copied
  without decoding (inner records now carry their size) (REPARTITION), and the last decides (DECIDE). A
  participant that joins mid-repartition helps. Loading a batch and reading outer rows go by chunks too.

Left: a batch's table is built by the participant that ends its load, alone, while the others wait (stock
inserts into the shared buckets as it loads; 0.8% here). macOS not re-measured (shared Mac, load ~21).

## P5-50 Hash target lists (columns needed above the join)

Linux container, 2026-12-16, `FERRO_BENCH='tpch 5 1 2 9 12 21 3' scripts/linux-check.sh bench`, best of 5, before =
main (d4498e06) and after = p5-50 run back to back; ours/stock (ours seconds). Output md5 identical to stock in every
run. The host was busy (stock's own times moved by up to 10% between the runs; Q12 has no hash join and moved 6%).

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q1 | 1.49 (3.59) | 1.52 (3.58) | 1.24 (1.02) | 1.24 (1.02) |
| Q2 | 1.24 (0.205) | 1.17 (0.190) | 1.35 (0.187) | 1.22 (0.187) |
| Q9 | 1.13 (1.55) | 1.23 (1.55) | 1.09 (0.92) | 1.04 (0.90) |
| Q12 | 1.32 (0.82) | 1.52 (0.87) | 1.12 (0.25) | 1.15 (0.27) |
| Q21 | 1.85 (0.92) | 1.87 (0.94) | 1.79 (0.39) | 1.67 (0.37) |
| Q3 | 1.39 (0.60) | 1.56 (0.66) | 1.57 (0.30) | 1.49 (0.28) |

No speed change beyond the noise: the batch files and the table got smaller, not the per-row work. What it fixes
is EXPLAIN ANALYZE: Buckets/Batches/Memory Usage of every Hash in the TPC-H queries (macOS SF1, serial, Q15 not
run) now match stock, e.g. Q2 5547kB -> 4543kB (stock 4543kB), Q21 47kB -> 34kB (34kB), Q9's lineitem Hash 8
batches -> 4 (6232kB, as stock); only Q9's part Hash prints `Buckets: 16384` where stock's grew to it from 8192
(the row estimate below). On Linux Q2 and Q21 match in both modes; Q9 doesn't, for another reason: `p_name like
'%green%'` is estimated at 16162 rows against stock's 6061 (macOS: 12121 vs 8081), so the planner sizes that Hash
for 8 batches from the start and the default plan differs. Same width estimate (31); a LIKE selectivity or ANALYZE
sample question, not this task's.

What landed:

- `Plan::Hash` has `cols`: the inner columns the table keeps, in stock's target list order. The planner
  (`Builder::hash_cols`, at create_hashjoin_plan time) keeps a column of the inner scan or join if it is needed above
  the inner relation (`attr_needed`, build_joinrel_tlist's test; for a scan also its reltarget) or the hash join's
  own clauses read it; the order is a join's relation order (`JoinOrder::order`, what EXPLAIN prints) or the scan's.
  Other inner plans (unique-ified, subquery, function scans) keep everything.
- The executor projects each inner row to those columns before it is hashed (own table, skew buckets, Parallel
  Hash, batch files) and puts a matched row's values back at their positions in the joined row (the others NULL):
  the join's layout stays outer ++ inner, so nothing above changes.
- `attr_needed` gap: a WHERE (or inner join) clause over Vars an outer join nulls is needed at that join's
  relations, not just its own (stock: the `ojrelid` in its required relids). It said `{t2}` for `coalesce(t2.b, 0)
  < 10` above `t1 full join t2`, so the Hash dropped `t2.b` (partitionwise_join caught it). An outer join's own ON
  clause keeps going by its scope (it can commute below the join that nulls it: join_tlist).
- Stock test `hash_tlist`: Memory Usage/Batches with filter-only and lower-join-only inner columns, a partitioned
  inner side, batches with skew, outer joins' unmatched rows, a full join's WHERE clause, Parallel Hash.

Not so: the P5-46 note that `count(*)` and Q1 deform all 16 lineitem columns. `count(*)` is an index-only scan in
both servers, and Q1's seq scan deforms its 7 columns (`scan_cols` are the columns the query reads, P5-42's stages).

Left:

1. Joins still return every column of both inputs (`Plan::layout` = outer ++ inner), and scans their qual-only
   columns (last in `cols`). Only the Hash drops them now; a Sort, Material (the nested loop's inner tuplestore),
   Memoize or Agg above a join still stores the wider rows, so their EXPLAIN memory can differ (Q12's Sort over the
   orders/lineitem join: 2221kB vs 1737kB, part of that is our accounting). The next step: a join output list
   (`needed_above(c, join rels)`, as `hash_cols` without the scan case) as a `Plan::Project` over the join at build
   time, which EXPLAIN already prints as the join with that list (`with_phvs` does it for PlaceHolderVars), and the
   executor fusing a Project over a join into the join (quals over outer ++ inner, the output picked from the
   candidate row) so it costs no extra node. Watch the positional consumers built over the join's layout (Sort and
   Gather Merge keys, LockRows copies, ModifyTable's row layout, partitionwise children's Projects to the parent
   join's columns): they must be built over the narrowed layout.
2. `attr_needed` is still trusted for join inputs (EXPLAIN VERBOSE prints the same lists, so regress checks them);
   one gap was fixed here, others would show as a Hash dropping a column read above.

## P5-48 in-memory hash join table (macOS)

macOS, shared Mac (load 13-37 during the runs: read the ratios, not the seconds), 2026-12-16, SF1 as loaded by
`scripts/bench-tpch.sh`. Stock, before (main at P5-45/47) and after run interleaved query by query, best of 5,
wall seconds, ours/stock in brackets; output md5 identical to stock in every run. Synthetic: `hb_inner` (1M rows: id,
`md5(id)`, `id % 100`) hash-joined to `hb_outer` (2M rows, each matching one inner row), serial;
`syn` = `select sum(length(i.t)), sum(o.x), sum(i.v) ...`, `syn2` = the same with `count(i.t)` (no `length`).

| query | stock | before | after |
|---|---|---|---|
| syn, 1 batch (256MB) | 0.68 | 1.26 (1.87) | 1.23 (1.81) |
| syn, 16 batches (4MB) | 0.62 | 1.17 (1.87) | 1.10 (1.76) |
| syn2, 1 batch | 0.62 | 0.90 (1.45) | 0.86 (1.39) |
| syn2, 16 batches | 0.58 | 0.74 (1.26) | 0.67 (1.15) |
| Q9 serial | 1.36 | 1.59 (1.17) | 1.65 (1.21) |
| Q9 default | 0.69 | 2.07-3.3 (3-4.4) | 2.3-3.0 (3.3-4) |
| Q13 serial | 0.63 | 1.51 (2.39) | 1.07 (1.70) |
| Q13 default | 0.31 | 0.63 (2.06) | 0.58 (1.91) |
| Q21 serial | 0.64 | 1.13 (1.76) | 1.07 (1.66) |
| Q21 default | 0.29 | 0.50 (1.70) | 0.48 (1.64) |

Server CPU seconds per run (serial, min of 4-6) agree: Q13 1.59 -> 1.06-1.14 (stock 0.67), syn2 16 batches
0.75 -> 0.61-0.65, the rest within noise.

What landed (hashjoin.rs, phj.rs): stock's table shape. A power-of-two bucket array of chain heads; each row a
record packed into one arena (dense, in 32kB-chunk accounting as before): chain link, then the batch file's record
(hash value, `HJTUPLE_OVERHEAD + t_len` with the match flag in its top bit, the row in the spill format). A probe
reads the bucket and the record's hash value (stock's two misses) and decodes the row only on a match; rows from the
inner plan are encoded on insert, rows read back from a batch file go in as read. No `HashMap`, no `Vec` per chain or
per row; growing the batches copies the surviving records into a fresh arena (`ExecHashIncreaseNumBatches`), more
buckets relinks in place. The Parallel Hash table's chains are arrays (`next` per row, bucket heads) too. Memory
accounting is unchanged: Buckets/Batches/Memory Usage as before (synthetic and Q13 identical to stock).

Why the 1-batch synthetic barely moves: the cache misses moved, they didn't go away. Before, they were spread over
the `HashMap`, the chain `Vec`, the row `Vec` and the clone in the join qual; now they're the bucket and the record,
as in stock, but decoding a matched row allocates its by-reference values again (md5 text: an `Arc` per match),
where a kept `Row` was cloned by refcount. Keeping plan rows decoded (index in the record) measured no faster on the
synthetic and slower on Q13 (its 150k-row table no longer fits in cache); moving the outer row into the joined row
for its last candidate measured slower (realloc of an exactly sized scan row). Both dropped. Of what is left in
`syn2` (1 batch, profile): probe misses ~25%, decode + alloc/free ~25%, the two seq scans ~28%; `syn` adds
`length(text)` (~0.3 s vs stock's ~0.1, builtin, not the join).

Left:
1. Hash rows still carry every column of the Hash's input layout (joins don't project; Q2 15 vs 8 columns, Q21's
   supplier/nation Hash 47kB vs 34kB, Q9's lineitem Hash 8 batches vs stock's 4). Fixing it needs the planner's
   per-node output columns (`build_joinrel_tlist`/`attr_needed`, which EXPLAIN reads from the planner levels) in
   the plan; the executor doesn't know what a join's parent reads. Not done here.
2. Q9 default (3-4x) is the Parallel Hash spilling: `SharedFile::append` takes one lock per record for all
   participants and reopens the OS file per 8kB flush (crates/storage/buffile.rs), and the batch growth
   repartitions alone while the others wait (phj.rs ponytail). Profile: ~45% of the join waiting on the file lock or
   in `open(2)`. Storage work, outside this task.

## P5-45 hash join batches (macOS)

macOS, shared Mac, 2026-12-16, SF1 loaded by `scripts/bench-tpch.sh`, stock and ours side by side, best of 5,
seconds, output md5 identical to stock in every run. Before = main at P5-36c's merge, after = p5-45. Synthetic =
`hb_inner` (1M rows: id, md5 text, int) hash-joined to `hb_outer` (2M rows, each matching one inner row),
`work_mem = 4MB`, 16 batches, serial.

| query | stock | before | after | ratio before / after |
|---|---|---|---|---|
| Q2 serial | 0.191 | 0.346 | 0.233-0.244 | 1.81 / 1.22-1.28 |
| Q2 default | 0.182 | 0.333 | 0.217-0.230 | 1.83 / 1.19-1.26 |
| synthetic, 16 batches | 0.61 | 1.73 | 1.33-1.40 | 2.8 / 2.2 |
| synthetic, 1 batch (256MB) | 0.73 | 2.19 | 2.14-2.19 | 3.0 / 3.0 |

Q2's profile before: 27% of the session in `write(2)` of batch files (macOS writes 8kB blocks ~6x slower than
64kB ones), `encode_row` 6%, reading back 6%, `Table::reset` 2%. Q2 wrote 42 MB of temp files per run, stock 27 MB.
What landed: a compact spill row format (by-value words without high zero bytes, short values without a length
word: 32 MB now; all spill users share it); rows are encoded straight into the BufFile's buffer; an inner batch is
read back into one arena as written (hash value and tuple size in the record) and a row is decoded only when first
matched, so Q2's batches (747 probes against 159k rows) decode almost nothing and free the arena at once; BufFile
writes and reads up to 64kB at a time while the session has few temp files (1 MB between them; a block each
under `temp_file_limit`, which stock checks per block), with pread.

Left: our Hash rows carry every column the scans read (15 in Q2), stock's only the Hash's target list (8): the rest
of the 32 vs 27 MB and part of the memory accounting (Q2 Memory Usage 5547kB vs 4543kB). The in-memory table
(`HashMap<u32, Vec<usize>>` chains, a `Vec` row per tuple) makes a 1-batch join of 1M rows slower than the same join
in 16 batches (cache misses); stock's bucket array over dense chunks is the model.

EXPLAIN ANALYZE: loops of a nested loop's unparameterized inner side (read once per run of the join and replayed)
now scale by outer rows per run of that inner side, not by all outer rows: under Q2's SubPlan they were squared
(1456849 = 1207^2); stock test `explain_subplan_loops`.

## P5-42 tuple deform (seq scan stages)

Linux container, 2026-12-16, `FERRO_BENCH='tpch 5 12 21 3' scripts/linux-check.sh bench`, best of 5, before = main and
after = p5-42 run back to back; ours/stock (ours seconds). Output md5 identical to stock in every run. The host was busy
(load 12-15): stock's own times moved by up to 20% between runs, so read the ours seconds too.

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q12 | 2.27 (1.50) | 2.09 (1.14) | 1.89 (0.40) | 1.58 (0.35) |
| Q21 | 2.89 (1.37) | 2.52 (1.15) | 2.69 (0.58) | 2.35 (0.50) |
| Q3 | 1.97 (0.83) | 2.13 (0.86) | 2.16 (0.42) | 2.00 (0.38) |

The scans alone (`count(*)` with the query's quals, serial, best of 7, stock in brackets): Q12's lineitem filter
0.91 -> 0.78 s (0.41), Q21's `l_receiptdate > l_commitdate` 0.74 -> 0.61 s (0.27), Q3's orders filter 0.16 -> 0.14 s (0.06).
Q3 doesn't move: its deform is 9% (mostly the index scans' heap rows) and its costs are btree descent and heap fetch (P5-43).

The scan was already lazy: per qual it deformed only the columns that qual reads first (P5-10/P5-17). What cost was
the shape of it: each stage walked the tuple and recorded starts, then went back over the wanted flags to read
values through `value_at` / `varlena::parse` (out of line, `Result` per value), and a later stage that only reads
by-value columns the walk had passed was another call per row. Now:

- One pass per stage (`slot_deform_heap_tuple`'s loop): the walk reads the wanted columns as it reaches them; values
  for columns an earlier stage walked past come from the kept starts.
- By-value, fixed-width and short-varlena values are read inline (`fetch`); compressed/external/4-byte-header ones
  and the encoding conversion stay out of line.
- `scan_stages` moves a by-value column to the first stage whose walk passes it (one load there against another
  deform call later; stock's slot has every value up to `tts_nvalid`). Q12's five quals and its output column are
  now one deform call per row (was three), Q21's qual and outputs one (was two).

Borrowing varlena bytes from the page was not done: every column these queries read is at most 15 bytes, which
`Datum::Inline` already copies without an allocation (P5-26 measured a refcounted page slice no faster).

Left, from the scan profiles after (q21 scan: deform 20%, `seq_next` 15%, `qual_n` 13%, `HeapScan::advance` 7.5%):

1. The walk itself (stepping 9-15 columns of lineitem per row) is most of what deform costs now; stock does the same
   walk, ours is ~1.4x per column. Removing the loop's bounds checks (slices of the walked length) measured no
   different; a compact per-column descriptor (len/align mask, not the 40-byte `Attr`) is untried.
2. Per-row executor overhead around the scan: `HeapScan::current` rebuilds the tuple header view each row,
   per-row block/prune counter checks in `seq_next`, the indirect call per qual into the builtin (`FuncLeaves`
   clones both args and calls through the fn pointer; a comparison of two by-value leaves could compare inline,
   as `exec::compare` does for sort keys).
3. Index scans deform their heap rows in one go before the filter (`HeapCols::row`), no stages; small in these
   queries (Q3: 620k rows) next to the fetch itself.

## P5-46 per-row scan overhead: qual leaves, deform walk (macOS)

macOS, shared Mac (load 25-45), 2026-12-16, SF1 from `scripts/bench-tpch.sh`, serial
(`max_parallel_workers_per_gather=0`), wall seconds, best of 5, ours/stock in brackets (stock of the same run); before =
main (f36b0bb6) and after run back to back. `count Qn` = `count(*)` from lineitem with Qn's lineitem quals. Output md5
identical to stock in every run. Not measured on Linux (the container was busy with P5-44).

| query | stock | before | after |
|---|---|---|---|
| Q1 | 2.18 | 2.36 (1.09) | 2.20 (1.01) |
| Q6 | 0.42 | 0.44 (1.01) | 0.35 (0.82) |
| Q12 | 0.73 | 0.81 (1.13) | 0.68 (0.93) |
| Q21 | 0.66 | 0.98 (1.44) | 0.85 (1.27) |
| count Q1 | 0.43 | 0.50 (1.05) | 0.42 (0.99) |
| count Q6 | 0.44 | 0.46 (1.04) | 0.37 (0.84) |
| count Q12 | 0.61 | 0.61 (0.97) | 0.47 (0.77) |
| count Q21 | 0.47 | 0.50 (1.06) | 0.41 (0.89) |

With default shared_buffers both servers read lineitem from the OS cache (pread on macOS is slow, which squeezes the
ratios). The same counts over `li` (lineitem's first 1.5M rows, 220 MB) with shared_buffers 1GB on both (all hits,
CPU only), best of 11: count Q1 1.32 -> 1.11, Q6 1.19 -> 1.03, Q12 1.10 -> 0.85, Q21 1.24 -> 1.08.

What landed:

- Quals compare inline (expr.rs `Cmp`): a strict comparison of two leaves (column or constant) whose built-in is one
  of int2/int4/int8/oid/date/timestamp, date vs timestamp, numeric, text (bytewise) or bpchar equality compares the
  two values in place: no argument clones, no call through the fn pointer, no Datum result (`qual_n` tests it
  itself). Matched by function pointer against `types::builtin`'s, so the result is the builtin's by construction.
  The same for a ScalarArrayOp over a plain built-in (`l_shipmode in ('MAIL', 'SHIP')`: no clones per item).
- Deform walk (heap.rs): a 4-byte column descriptor (`Col`: attlen, align mask, byval; stock's `CompactAttribute`)
  kept in `DeformPos`, in place of the 40-byte `Attr` and a match per column for the alignment; the walk is
  monomorphized on "tuple has NULLs" and "only some columns wanted" (`walk::<NULLS, SOME>`), the null bitmap slice
  hoisted, columns past the tuple's natts after the loop.
- `check_conflict_out` inline for its usual no-op answer (it was a call with a big frame per row).

Tried and dropped: `HeapScan::advance`/`step` inline into `seq_next` measured slower (count Q1 0.116 -> 0.129 s).

Left (profile of count Q21 over `li` after; stock's in brackets: `tts_buffer_heap_getsomeattrs` 31%,
`ExecInterpExpr` 37%):

1. The scan builds every column of its physical tlist: under `count(*)` or Q1's Agg all 16 lineitem columns are
   deformed into the row, `l_shipinstruct`/`l_comment` (over 15 bytes) as an allocation each, and dropped by the
   parent. Stock's slot deforms only up to the last attribute the parent's expressions fetch. Same root cause as
   P5-48's item 1 (the executor doesn't know what a node's parent reads); needs the planner's per-node output
   columns. It is most of what is left of the deform gap and the `Option<Datum>` drop glue (~6%).
2. The seq scan copies each page out of the buffer (`copy_pinned`, ~4%); stock reads tuples in place under the pin.
   Buffer manager territory.
3. `seq_next`'s per-row bookkeeping and `HeapScan::advance` (~20% together vs ~15% for stock's
   heapgettup_pagemode/ExecStoreBufferHeapTuple/heap_getnextslot): a view returned by `advance` instead of
   `current()` copying the header again was not tried.

## P5-43 index scan heap fetch and btree rescans

Linux container, 2026-12-16, `FERRO_BENCH='tpch 5 18 21 3' scripts/linux-check.sh bench`, best of 5, before = main
(932229a3) and after = p5-43 run back to back; Q18 again alone (`tpch 7 18`, best of 7: as the first query of a run
its times jumped by 50%). ours/stock (ours seconds). Output md5 identical to stock in every run.

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q18 | 2.12 (1.84) | 1.76 (1.51) | 2.46 (2.59) | 1.75 (1.89) |
| Q21 | 2.51 (1.17) | 2.18 (1.01) | 2.17 (0.47) | 1.92 (0.42) |
| Q3 | 2.00 (0.77) | 1.74 (0.67) | 1.86 (0.35) | 1.53 (0.30) |

What changed:

- Heap fetch in place (`heapam_index_fetch_tuple`/`heap_hot_search_buffer`): the index scan's row is deformed from the
  pinned frame under its share lock (`IndexFetch::hot_search_in_place`, `Transaction::fetch_hot_with`), no copy of the
  tuple. The copying path stays for what can't be decided there: a HOT chain to walk or a redirect, a visibility check
  that would set hint bits (`satisfies_mvcc_no_hints`; set_hint_bits takes the frame lock again), TOAST pointers or
  text conversion (they read other buffers), SSI. Q18's `hot_search_chain` (10% self: moving `Result<HeapTuple>`
  chains around) and `hot_chain` (4%) are gone.
- Btree rescans start on the last leaf (`BtScan::near`): a nested loop's rescans in key order mostly land on the leaf
  the previous scan ended on, so the leaf is tried first, read in place, and kept when the key surely starts there (a
  live leaf, the key past its first item and not past its high key); otherwise the usual meta + root descent. Not in
  stock, whose `_bt_first` always descends (it only saves the metapage read, rd_amcache). Q21: `BtScan::first` 17.9%
  -> 12.6% (descents 17% -> 4%, the hinted leaf's binary search 7%).
- Btree comparisons inline btint4cmp/btint8cmp/date/timestamp(tz) (as `exec::compare` does since P5-40).
- smgr: block reads look up the segment's path (formatted once per segment) and its open file under one fd-cache lock;
  was `format!` of the path on every read (~1% of Q18/Q3). A separate path map behind its own lock measured no better
  (the extra lock is shared with the io workers).
- Index scans deform with `DeformPos` (the fixed-width prefix's offsets kept, attcacheoff), not walking every column.

Left (profiles after):

1. Q3: `IndexFetch::move_to` is 20% of serial, nearly all block reads of lineitem from the OS cache (`pread`); stock reads
   the same pages through 128 MB of shared buffers too, but whether its buffer replacement (clock sweep, bulk-read rings
   for the seq scans) keeps more of them was not checked.
2. Q18 default: still 1.9 s against 1.5 s serial (stock 1.1 against 0.9): the GroupAggregate inner runs in every
   process; buffer pin contention (P5-44).
3. Btree search per rescan: the leaf's binary search (`compare` builds a Datum per column through `AttCursor`) and
   `read_items`' `checkkeys` (deforms the index tuple per item) are 5-7% of Q21/Q3.
4. Q21/Q3 are now led by the seq scans and hash joins (deform, `qual_n`, `Tab::chain`), not the index scans.

## P5-44 parallel index scans colliding

Linux container, 2026-12-16, `FERRO_BENCH='tpch 5 18' scripts/linux-check.sh bench` (best of 5) and
`linux-bench.sh pgbench 15` with `FERRO_BENCH_MODES='select-only:-S:8 select-only:-S:32' FERRO_BENCH_ROUNDS=3`
(best of 3), before = main (adf93831), after = p5-44. ours/stock (ours seconds or tps). Q18 md5 identical to stock.

| | before | after |
|---|---|---|
| Q18 serial | 1.60 (1.59 s) | 1.64 (1.55 s) |
| Q18 default | 2.27 (2.34 s) | 1.77 (1.63 s) |
| select-only c=8 | 0.45 (108.1k tps) | 0.47 (114.8k tps) |
| select-only c=32 | 0.60 (122.3k tps) | 0.63 (135.1k tps) |

(pgbench stock tps moved 5-10% between the two runs, so the select-only gain is at the noise level.)

Where the threads collided: Q18's inner GroupAggregate runs the full lineitem index scan in each of the 3 processes, a
TIDs-only btree scan. Each match got `Itup::default()`, whose `Arc<[u8]>` is std's one static empty slice
(`Arc<[T]>::default` doesn't allocate): every clone and drop of it, two or three per TID, was an atomic add on one
cache line that every thread of the server shares. The default-mode profile had `__aarch64_ldadd8_rel`/`_relax`
(Arc drop/clone) at 28% of all samples, none in serial. `Itup` now holds `Option<Arc<[u8]>>` (`None` for TIDs-only).

Also landed, as stock lays them out: the buffer descriptors (state word + content lock `RwLock<Slot>`) one per 64-byte
line (`BUFFERDESC_PAD_TO_SIZE`; were two `Vec`s, 16 state words and about one and a half slots per line), and the
mapping partitions one per 128-byte line (`LWLockPadded`). No measurable change on Q18 or select-only at this noise
level; they remove false sharing between neighboring frames (consecutive heap blocks get consecutive frames).

Left (profiles after): Q18 default spends 3-4% in the slot `RwLock` of `read_frame` (the 3 processes fetch the same
heap pages; stock takes the same shared content lock per tuple). Off-CPU: only `wait_io` on a block another process is
reading in, under 1% of query time. select-only c=32's remaining shared atomics are outside bufmgr: Arc clones in
`Catalogs::get_or_load` / `CatalogSnapshot::for_snapshot` per statement (1-2% together).

## P5-36c planner CPU per statement (macOS, in process)

`plan_timing` (crates/query/tests/stock.rs), `--profile profiling`, `PLAN_TIMING_N=100000`, 2026-12-16, shared
Mac. us = best of 5 rounds (noisy, +-0.3 us); instructions per iteration = `/usr/bin/time -l` instructions
retired, minus an N=0 run, / N (parse + prepare; the SELECT adds `query::run`, a second prepare plus the
execution). Stable to about +-1k.

| statement | prepare us before / after | instr/iter before / after |
|---|---|---|
| select-only SELECT by aid | 8.66 / 7.71 | 358.1k / 316.4k (-12%) |
| UPDATE pgbench_accounts | 9.69 / 8.75 | 199.5k / 175.8k (-12%) |
| UPDATE pgbench_tellers | 9.77 / 8.69 | 197.5k / 174.8k (-11%) |
| UPDATE pgbench_branches | 9.25 / 8.69 | 193.0k / 170.7k (-12%) |
| INSERT pgbench_history | 5.75 / 5.53 | 145.9k / 135.7k (-7%) |

Parse 1.11 -> 0.98 us (SELECT). Stock's prepare is ~3.5 us. What landed: `Query::exprs` and `Expr::vars` return
lists held in place for the usual few (no allocation per call; together ~4% of prepare), the index paths share
`indrestrictinfo` with the relation's quals, build `create_plan`'s stripped quals only when a filter needs them
and test index-only scans without BTreeSets, bail-outs before work a lone table or a query without ORDER BY,
aggregates or row locks doesn't need (self-join removal, `make_sort_input_target`, `degenerate_sets`, the
grouping quals copy, row marks), an inline `check_stack_depth` fast path, a per-letter keyword table.

Left (sample profiles of prepare, SELECT / UPDATE): malloc/free still ~25-30% of prepare on macOS, spread out.
The biggest single items: the `Query` copy per planning level 2.4-2.6% (half of it range table entries, their
`eref.colnames` strings: `Rc<[String]>` there would also remove `add_relation`'s two copies per column and the
parse state's drop, ~3% of analysis; 300 uses across crates, exec included), UPDATE's full-column target list
(`whole_row_junk` 1.7%, plus the planner's stripping), `collect_needed` 2.3%, dropping `Planner` and `Rel`
(~2.5%), `tree_height`'s SipHash map in storage (0.5%), equivalence classes 3.5% (a `BTreeSet` per member).

## P5-36d planner CPU per statement (macOS, in process)

`plan_timing` as in P5-36c (`--profile profiling`, `PLAN_TIMING_N=100000`, 2026-12-17, shared Mac, load 5-15), but the
query stock test binary now uses the server's allocator (`crates/alloc`), so these are not comparable with the table
above (main at this slice's start: SELECT prepare 7.43 us / 315k instructions with the system malloc, 6.34 us / 250k
with ours). Before = main at the start, after = p5-36d, same allocator; us best of 5 rounds (+-0.3), instructions
per iteration as above (the SELECT row includes `query::run`).

| statement | prepare us before / after | instr/iter before / after |
|---|---|---|
| select-only SELECT by aid | 6.34 / 6.04 | 250.4k / 229.5k (-8.3%) |
| UPDATE pgbench_accounts | 7.42 / 6.92 | 141.2k / 129.1k (-8.6%) |
| UPDATE pgbench_tellers | 7.42 / 6.87 | 140.6k / 128.7k (-8.5%) |
| UPDATE pgbench_branches | 7.16 / 6.68 | 136.7k / 125.6k (-8.1%) |
| INSERT pgbench_history | 4.43 / 3.93 | 109.5k / 98.6k (-10%) |

What landed, biggest first: the statement's `Query` (960 bytes) goes boxed through `prepare_full` and the rewriter
(it was copied ~10 times, 3% of prepare: memmove was the top self-time entry); `Query::for_each_expr(_mut)` visits a
query's expressions without building the list (walk_query and ~20 other walkers; `exprs()` was ~5% of prepare);
`eref.colnames` is `Arc<Vec<String>>` (no copy per planning level or for the parse state); constant folding and
`inline_expr` stop copying every operator's arguments (inline checks for a SQL function first); the planning timer
runs only when statement hooks get a query id (two clock reads, 1.2%); pg_statistic and `tree_height`'s cache keyed
with FxHash; `foreign_final` builds its estimator only when there is a foreign plan to push; UPDATE's plain-copy
target entries skipped by position in `aclchk` / `reads_result`.

Left (sample profiles, SELECT): spread out, no item over ~3%. `best_scan_and_partial` ~19% (index path costing,
`op_selectivity`, `bt_correlation`), `prepare_scans` ~7% (six hash maps per level), analysis ~11% (UPDATE ~13%:
`add_relation`, operator lookup, `whole_row_junk`'s full target list, which stays: the executor reads it), the
rewriter ~5%, `lock_query` + `aclchk::mark` ~6% (the second `lock_query` after rewriting walks the query again; the
second `inline_query` in `plan_one` repeats the rewriter's), `Query::clone` per planning level 1.7%, equivalence
classes 3.4% (no single hot spot: `candidate`, `level0`), the planner's `Planner`/`Estimator` drops ~1.5%, memmove of
`Prepared` (1.6 kB) and `Planner` (2 kB) moves ~1%. No Linux numbers (the container was in use).

## P5-36e planner CPU per statement (macOS, in process)

`plan_timing` as in P5-36d (`--profile profiling`, `PLAN_TIMING_N=100000`, server allocator, 2026-12-17, shared Mac,
load 8-10). Before = main at the start (67e5ab35), after = p5-36e, run alternately; us best of 5 rounds (+-0.3),
instructions per iteration as before (the SELECT row includes `query::run`, a second prepare).

| statement | prepare us before / after | instr/iter before / after |
|---|---|---|
| select-only SELECT by aid | 5.96 / 5.85 | 229.3k / 220.1k (-4.0%) |
| UPDATE pgbench_accounts | 6.90 / 6.63 | 129.3k / 124.1k (-4.0%) |
| UPDATE pgbench_tellers | 6.87 / 6.52 | 128.6k / 123.6k (-3.9%) |
| UPDATE pgbench_branches | 6.73 / 6.41 | 125.3k / 120.4k (-3.9%) |
| INSERT pgbench_history | 3.83 / 3.78 | 97.7k / 97.1k (noise) |

Per step against stock (create_index_paths / cost_index / add_path): ours makes the same paths (seq scan, the index
scan, the bitmap heap scan stock also builds from the index path, no partial paths for a table under
`min_parallel_table_scan_size`), computes the clause's selectivity once (memo, like stock's cached `norm_selec`), and
`btcostestimate` takes the unique-key shortcut like stock. What it did on top: copied the clause sets per index and
per path direction, cloned each matched clause twice (`IClauseData` keeps the clause once now, `quals()`), compared
whole expressions where stock compares RestrictInfo pointers (identity first now), allocated in the selectivity
path for PlaceHolderVar quals and statistics objects a table doesn't have, and searched for a single relation
only extended statistics use. Also: `prepare_scans` counts column uses in one sorted list instead of six hash maps
(18 -> 9 allocations), and the top planning level no longer reruns `null_whole_rows` that prepare ran before folding
(`Env::rows_nulled`). (A SELECT prepare made 156 allocations at the start, counted with a test-only wrapper.)

Left (sample profile, SELECT prepare): `best_scan_and_partial` still ~20% but flat: `relation_info` 2.3% (seven
small Vecs per index; a per-snapshot cache of the quals-independent part would remove most), index path / Rc drops
~1%, `spec`/`create_plan` copies ~1%, `bt_correlation`'s stats array decode 0.6% (stock decodes too). Outside it:
`fold_query` 3.7%, equivalence classes 3-4% (a `BTreeSet` of relids per member: one allocation each), the `Query`
copy per planning level + its drop ~3% (`RelPerm` boxes with BTreeSets per RTE; an `Arc<RelPerm>` would share them,
outside plan/), `collect_needed` 2.5%, `lock_query`'s `lock_rel_indexes` catalog lookups 0.5%. No Linux numbers.

## P5-36f planner CPU per statement (macOS, in process)

`plan_timing` as in P5-36e (`--profile profiling`, `PLAN_TIMING_N=100000`, server allocator, 2026-12-17, shared Mac,
load 5-10). Before = main at the start (f7e2714e), after = p5-36f; us best of 5 rounds (+-0.3), instructions per
iteration as before (the SELECT row includes `query::run`, a second prepare).

| statement | prepare us before / after | instr/iter before / after |
|---|---|---|
| select-only SELECT by aid | 5.63 / 5.48 | 220.3k / 211.7k (-3.9%) |
| UPDATE pgbench_accounts | 6.55 / 6.40 | 124.1k / 119.7k (-3.5%) |
| UPDATE pgbench_tellers | 6.46 / 6.41 | 123.6k / 119.1k (-3.6%) |
| UPDATE pgbench_branches | 6.21 / 6.06 | 120.5k / 116.0k (-3.7%) |
| INSERT pgbench_history | 3.85 / 3.72 | 97.2k / 95.5k (-1.7%) |

Structural changes, each step measured: (1) a per-relation cache on the catalog snapshot,
`CatalogSnapshot::rel_derived(relid, build)` (keyed by relation OID and value type, behind an `RwLock` like
`btree_cached`'s descriptors). The snapshot is immutable and DDL, ANALYZE (pg_statistic), TRUNCATE (relfilenode) and
in-place pg_class updates publish a new one, so a new snapshot is the invalidation, at the same command boundary as
stock's relcache invalidation; another session's DDL arrives with the snapshot it publishes. The planner keeps
`get_relation_info`'s quals-independent part per index there (`IndexDesc`: index list order, keys, opfamilies,
collations, sort options, AM kind, folded index expressions and predicate over range table entry 1, `amcanreturn`);
per statement it still reads what stock reads per statement: block counts (`RelationGetNumberOfBlocks`), the btree
metapage height, BRIN/GIN metapage stats, partial-index tuple estimates, predicate proofs against the quals, and the
btree descriptor through the existing per-snapshot cache. -1.2% (relation_info was 2.2% of a SELECT prepare). Analysis
keeps each relation's column names there too (relcache's `rd_att`; eref shares the `Arc`): -0.8%. (2) `Relids`
(plan/relids.rs, a u64 for range table indexes under 64, sorted Vec above): equivalence-class members and the
per-level FROM-list relation sets (`rels_of` takes any `Extend<usize>`): -1.5%. (3) `RangeTblEntry::perm` is an
`Arc<RelPerm>`, so the `Query` copy per planning level no longer copies three `BTreeSet`s per entry: -0.5%.
Invalidation checked by stock test `planner_relcache_invalidation` (EXPLAIN with costs, identical to stock, across
CREATE/DROP INDEX, expression and partial indexes over a second range table entry, rolled-back CREATE INDEX, ANALYZE,
TRUNCATE + insert, another session's CREATE INDEX / ANALYZE / DROP INDEX).

Left: the profile is still flat. The cache can't take more: stock also reads block counts and metapages per statement.
Allocation is the biggest structural gap left (malloc/free + the allocator's thread-local lookups ~12% of a macOS
prepare; stock's planner pallocs from one memory context it frees at once); ~250 other `BTreeSet<usize>` relid sets
remain, mostly in the join search (no gain for single-table statements); `Perms::rels` still copies each `RelPerm`
(0.1%). No Linux numbers.

## P5-64 allocation in parse/analyze/plan (macOS, in process)

`plan_timing` as in P5-36f (`--profile profiling`, `PLAN_TIMING_N=100000`, server allocator, 2026-12-17, shared Mac,
load 6-10); cycles per iteration = `/usr/bin/time -l` "cycles elapsed", same method as instructions.

**Measured first.** Allocations per statement (`PLAN_TIMING_ALLOCS=1` build of the query stock test: a counting
wrapper around the server allocator, call sites from backtraces; `ALLOC_DUMP=<text>` prints whole backtraces):
parse 14 (SELECT) / 18 (UPDATE) / 20 (INSERT), prepare 123 / 147 / 82. Allocation counts are flat: no call site
makes more than 2 for SELECT; for UPDATE the `Query` copy per planning level (`plan_level`, 11: the target list's
`resname` strings, the range table), `plan_query`'s per-level stacks (7: `levels`, `cte_levels`, `level_ctes`,
`level_dead`, `level_subs`, `plan_names`, `done_levels` each grow from empty), `whole_row_junk`'s column names (4),
`aclchk::mark_query`'s column sets (4-5, `BTreeSet<i16>`), and 1-2 everywhere else. By phase (UPDATE): planner 99
(index paths 27, `prepare_scans` 13), analysis 31, rest 17. In steady state every allocation is the fast path
(counted: no `slow_alloc`, no page created or released per statement; 5-6 `local_free_slow` for a class's sole page).

Cost per allocation: `__rust_alloc` is ~25 instructions (size class, `HEAP` thread-local, page list pop),
`__rust_dealloc` ~30 (segment mask, page head, owner compare, push). On macOS each `HEAP` access is a call to dyld's
`_tlv_get_addr` (8 instructions: descriptor key, `mrs tpidrro_el0`, slot load, offset add). Hot loop (new ignored
test `cargo test --release -p alloc --test stress speed -- --ignored --nocapture`: batches of 128 mixed small
blocks): 2.0-2.1 ns per alloc + free. In context (sample profile, UPDATE prepare): `__rust_alloc` + `__rust_dealloc`
+ `_tlv_get_addr` + std's `__rust_no_alloc_shim_is_unstable_v2` (an empty call std makes per allocation) = 11.5% of
samples, ~4.5 ns per allocation and free; the rest of the gap to the hot loop is cache misses on blocks and page
headers, not instructions.

**Options, by measured gain:**
- (a) Thread-local fast path, tried and not landed: the segment owner became the thread register (`tpidrro_el0` on
  macOS, `tpidr_el0` on Linux; free needs no thread-local at all) and macOS allocation read the heap pointer from the
  pthread key's TSD slot directly (Go's runtime and mimalloc do the same; checked against `pthread_getspecific` at
  heap creation). Instructions -3% (SELECT 211.7k -> 205.4k, UPDATE 119.6k -> 116.3k: ~20 per alloc + free), but
  cycles -2% (SELECT) / +-1% (UPDATE) over three alternating rounds, inside the noise, and the hot loop got slower
  (2.05 -> 2.3 ns; free-only variant equal). Apple cores run the predicted `blr` to `_tlv_get_addr` nearly for free;
  the cost is latency, which the change does not shorten. On Linux the thread-local is already local-exec after
  linking (`mrs tpidr_el0` + offset; not measured here), so nothing to gain there either.
- (b) Fewer allocations, landed where local: `same_level_children` (explain) and its mutable twin in fdw return
  iterators instead of a `Vec` per plan node (the planner walks each level's plan three times: `live_levels`,
  `mark_async_append`, `name_columns`), and a column reference's name parts stay on the stack. Prepare 123 -> 118
  (SELECT), 147 -> 139 (UPDATE). The remaining sites each make 1-2; each allocation + free is ~0.07% of a prepare, so
  even 20 more removed is ~1.5%. Not done: `resname` as `Arc<str>` (104 uses across crates; ~10 allocations per
  UPDATE), `oper_by_key` building a `String` key per operator lookup (catalog crate; 2 per statement), the per-level
  stacks in one `Vec` of a struct (45 uses, 4 allocations), `RelPerm`'s `BTreeSet`s (public, used by exec and fdw).
- (c) A per-statement bump arena: skipped. The planner's data are owned trees (`Expr`, `Plan`, `Query`) that end
  up in `Prepared` and cached plans, mixed with planner-internal ones (paths, equivalence classes, clause sets) that
  point into them. An arena on stable Rust means `&'arena` lifetimes on every planner type (no custom allocator
  for `Vec`/`Box` without the unstable `allocator_api`), and copying out everything that outlives the statement; an
  allocator-level "statement mode" cannot know which blocks outlive it. It is the only option that removes the
  ~10% (no frees, no drop walks), but it is a planner rewrite, not a slice.

| statement | prepare us before / after | instr/iter before / after | cycles/iter before / after |
|---|---|---|---|
| select-only SELECT by aid | 5.41 / 5.45 | 211.7k / 210.5k (-0.6%) | 56.1k / 54.5k (noise) |
| UPDATE pgbench_accounts | 6.34 / 6.45 | 119.7k / 118.5k (-1.0%) | 29.3k / 29.5k (noise) |
| UPDATE pgbench_tellers | 6.21 / 6.27 | 119.1k / 118.0k (-0.9%) | 29.4k / 29.5k |
| UPDATE pgbench_branches | 6.17 / 6.18 | 116.2k / 115.0k (-1.0%) | 28.7k / 28.7k |
| INSERT pgbench_history | 3.73 / 3.76 | 95.6k / 95.2k (-0.4%) | 21.1k / 21.6k (noise) |

(us and cycles: best of 3 alternating rounds, 6 for the first two cycle columns; the machine was shared, +-0.3 us,
cycles +-3%.) Plans unchanged (nothing in plan
choice touched). Conclusion: allocation is ~10% of a macOS prepare because a prepare makes ~140 allocations, not
because each is slow; the allocator's fast path is at its floor. Left for later: the arena (needs a design for
lifetimes), and thin LTO (`--profile dist`) inlines `__rust_alloc` into callers and drops std's per-allocation shim
call (not measured here). No Linux numbers (the container was in use).

## Linux-specific checks against stock

- `io_method`: stock 20 defaults to `worker` (async reads in IO worker processes, `io_combine_limit` 16 = 128 kB reads);
  ours accepts the GUC (shows `worker`) but reads synchronously (seq-scan read-ahead up to 16 blocks per preadv from P5-17,
  nothing for index/bitmap scans). No `io_uring` in either build. No `posix_fadvise` / `O_DIRECT` / `madvise` anywhere in
  `crates/` (stock issues fadvise for bitmap heap prefetch and `effective_io_concurrency` 16).
- Huge pages: `huge_pages=try` on both, but ours reports `huge_pages_status=off` and uses no hugetlb mapping (main.rs
  comment "no huge pages"); stock with 128 MB of shared_buffers gets none either unless the VM has hugepages reserved, so
  not a gap at default settings, only for large `shared_buffers`.
- WAL sync: both `wal_sync_method=fdatasync` on Linux (stock default there), `wal_buffers` 4 MB, `max_wal_size` 1 GB
  (hugetlb and sync flags are the same; tpcb c=1 0.86x, so the commit path is no longer the limit).
- Futex: ours uses std/parking_lot mutexes (futex based on Linux), stock uses its own spinlock + semaphore (`LWLock` over
  sysv sems/futex); select-only c=8 and c=32 are equal in tps, so no lock collapse remains; tpcb c=8/32 0.65 is
  the next place to look for waits (cpu-clock profiles cannot show them: use `perf trace -s` / `offcputime`).
- aarch64 Linux: outlined atomics (see item 3 above); x86_64 has native `lock`-prefixed instructions, so measure there
  before spending time on it.
- Release profile: the workspace has no `[profile.release]` settings (no LTO, 16 codegen units, unwinding panics);
  LTO/`codegen-units=1` is P5-28.

## Build settings (P5-34, absorbs P5-28)

Linux arm64 container (6 CPUs, `cargo build --release -p server -j 6`, clean target dir each), pgbench `-S` scale 10, 10 s runs,
3 alternating rounds with stock, best of 3, ours/stock tps. **Load:** Mac host load average 12-30 (another agent plus a stock
test run), run-to-run spread about +-8%, so differences under about 5% are noise. Stock c=1 25605 tps, c=32 318824 tps.

| build | c=1 | c=32 | clean build, container | clean build, macOS |
|---|---|---|---|---|
| base (no LSE, no LTO, 16 cgu) | 0.66 | 0.52 | 77 s | 93 s |
| +lse | 0.67 | 0.54 | 74 s | n/a (not applied) |
| +lse, thin LTO | 0.67 | 0.54 | 84 s | |
| +lse, codegen-units=1 | 0.68 | 0.55 | 158 s | |
| +lse, thin LTO, codegen-units=1 | 0.71 | 0.56 | 183 s | 215 s |

- `nm`: outlined `__aarch64_*` symbols 32 -> 18 with +lse (16 with thin+cgu1); the rest are unreferenced compiler-builtins stubs.
  LSE is on in `.cargo/config.toml` for `aarch64-unknown-linux-gnu` only (cargo scopes `[target.<triple>] rustflags` to that
  target, so macOS and x86_64 builds are unchanged). Gain about +3% at c=32 (within noise on its own).
- LTO alone gave nothing measurable; codegen-units=1 gave about +1-2%; both together +5-8% over base at 2.4x the build time.
  `[profile.release]` is left as is (build time matters for the dev/bench loop); `cargo build --profile dist` = release +
  thin LTO + codegen-units=1 for benchmarks and releases. Peak memory in the container stayed under 2 GB (no OOM).
- Not measured: TPC-H Q1/Q6 (needs the SF1 data and dbgen kit, local only); fat LTO; x86_64 (confirmed only by config semantics).
- Old arm64 cores without LSE (Cortex-A53/A72): build with `RUSTFLAGS="-C target-feature=-lse"`.

## P5-47 allocator

Linux container (6 CPUs, aarch64, Ubuntu 26.04 distro `libjemalloc2` 5.3 and `libmimalloc3`), 2026-12-16, host load 1.4-6
inside the container. Ours only (stock unchanged), `scripts/alloc-bench.sh` (new): same release binary, `LD_PRELOAD` of
the distro library for jemalloc/mimalloc, nothing for glibc. Server restarted per run (cold shared buffers), pgbench scale
100, 20 s runs, 3 rounds with the variant order rotated each round; best of 3 shown (max tps, min CPU). CPU = whole
server process utime+stime per transaction; RSS = `VmHWM` after the run. tpcb c=1 and c=8 are fsync/steal noisy
(glibc tpcb CPU ranged 247-400 us across rounds, round 1 of every variant was the coldest), so for tpcb read the
same-round pairs: round 2/3 glibc 260/247 us (c=1), 332/335 (c=8); mimalloc 230/237, 335/357; jemalloc 390/357, 437/447.

| workload | glibc | jemalloc | mimalloc |
|---|---|---|---|
| select-only c=1, tps | 12509 | 13405 | 14504 |
| select-only c=1, CPU us/xact | 61 | 52 | 49 |
| select-only c=8, tps | 108451 | 107300 | 135189 |
| select-only c=8, CPU us/xact | 45 | 46 | 38 |
| tpcb c=1, tps | 1490 | 1600 | 2462 |
| tpcb c=1, CPU us/xact | 247 | 357 | 230 |
| tpcb c=8, tps | 9564 | 7072 | 9297 |
| tpcb c=8, CPU us/xact | 332 | 437 | 335 |
| TPC-H SF1 serial, 22 queries, s (3 runs) | 20.1 (20.1-21.1) | 19.6 (19.6-20.3) | 20.7 (20.7-21.0) |
| peak RSS MB (select-only / tpcb c=8 / TPC-H) | 233-259 / 244 / 308 | 290-357 / 363 / 369 | 293-358 / 372 / 370 |

mimalloc cuts select-only CPU per transaction 20% (c=1) and 16% (c=8), tps +16% / +25% by best-of-3 (c=8 glibc runs
were 102-108k, mimalloc 130-135k in the warm rounds). Its tpcb c=1 tps is +60% in rounds 2 and 3 (2.4k vs 1.2-1.5k)
but CPU per transaction is flat (230 vs 247-260 us), so that is fsync timing, not allocation; c=8 CPU is equal.
jemalloc gains less on select-only (c=1 -15% CPU, c=8 nothing) and costs 30-40% more CPU on tpcb in every round
(cause not investigated; likely its per-thread arenas/background purging against our thread-per-connection sessions).
TPC-H serial is a wash (all within +-3%, run-to-run noise), so big scans and hash joins are not malloc bound.
Memory: both add 20-50% peak RSS (+55-120 MB on a 235 MB server; the preloaded allocators keep freed memory).

Recommendation: worth adding, mimalloc, as a `#[global_allocator]` in the server binary only (the `mimalloc` crate,
which vendors the C source and builds it with `cc`, so no system library; it is the one small dependency, a few
thousand lines of C). The win is on the short-statement, planning-heavy path (select-only: 16-20% less CPU, the
same malloc share P5-41 measured), none on TPC-H and none on fsync-bound tpcb. Not jemalloc: no better, and tpcb CPU
is worse. Stock was not re-measured here; the gain is the cheapest 15-20% left on the front-end path. It does not cover the macOS planning-time share: `LD_PRELOAD`
measurements were Linux only, and macOS needs the crate (or the zone allocator) to test. Caveat: the crate's build
is a C compile, and RSS rises about 25%.

## P5-51 our own allocator (crates/alloc)

`crates/alloc` (740 lines with comments plus a 120-line OS file), the server binary's `#[global_allocator]` behind
the default-on `alloc` feature (`--no-default-features` builds, the embedded library and WASM keep the system
allocator). After mimalloc: 4 MiB segments aligned to their size (block -> segment by masking), split into 64 KiB
slices; pages of 1-16 slices hold one size class (8 B - 256 KiB, 4 classes per doubling); per-thread heaps with
per-class page lists, so alloc/free of a thread's own block is a list pop/push with no atomics; other threads' frees
go to the page's atomic remote list (plus a per-segment counter so the owner knows which segments to sweep); at
thread exit (pthread key destructor) the segments are abandoned and adopted by the next thread that needs a page;
larger blocks are their own mappings (`mremap` on Linux for realloc). Memory: empty pages return to their segment,
and their memory to the OS (`MADV_DONTNEED`) once a heap holds more than 2 MiB of such slices; empty segments are
unmapped except one spare per heap (purged).

RSS fix during the task: the first version kept the freed pages resident and used 8-block pages for every class
(a 256 KiB class page was 2 MiB); tpcb c=8 peak RSS was 400-430 MB (mimalloc 372-406). A per-heap heap dump showed
the session heaps' segments fully resident but only ~16 MB of each in live blocks (the 8 KiB buffer pages); after
purging free slices past 2 MiB per heap, 4-block pages above 8 KiB and keeping only 1-slice pages as a class's last
page, 296-316 MB.

Linux container (6 CPUs), `scripts/alloc-bench.sh` (now ours = default build, glibc = build without `alloc`,
mimalloc = that build + `LD_PRELOAD`), 20 s runs, scale 100, server restarted per run. The host was shared with
another agent's stock tests for most of the runs, so CPU per transaction varied 50-100% between rounds for every
variant (e.g. glibc select-only c=1 53-87 us). Best of 6 (two passes of 3 rounds), RSS = range of `VmHWM`:

| workload | ours | glibc | mimalloc |
|---|---|---|---|
| select-only c=1, tps | 13811 | 14571 | 14419 |
| select-only c=1, CPU us/xact | 52 | 53 | 48 |
| select-only c=8, tps | 126181 | 131934 | 122904 |
| select-only c=8, CPU us/xact | 40 | 39 | 42 |
| tpcb c=1, tps | 1772 | 2133 | 2305 |
| tpcb c=1, CPU us/xact | 267 | 281 | 250 |
| tpcb c=8, tps | 9469 | 7829 | 9406 |
| tpcb c=8, CPU us/xact | 327 | 398 | 346 |
| TPC-H SF1 serial, 22 queries, s (2 runs) | 17.9 (17.9-18.3) | 18.4 (18.4-18.4) | 17.3 (17.3-18.6) |
| peak RSS MB select-only / tpcb / TPC-H | 265-316 / 296-312 / 322 | 233-256 / 238-243 / 276 | 293-385 / 360-406 / 343-351 |

The end-to-end differences are inside the noise. Two measurements that are not:
- perf, select-only c=1 (`linux-profile.sh`, same build both ways): allocator self time `__rust_alloc` +
  `__rust_dealloc` 1.7% of server CPU, against glibc `malloc` + `free` + `free@plt` 3.1% (plus unnamed libc
  internals). Malloc is a small share of this workload now (P5-47's -20% for mimalloc did not reproduce: glibc
  itself measured 53 us here vs 61 then).
- In-process planning, `plan_timing` (crates/query/tests/stock.rs, built twice with and without a temporary
  `#[global_allocator]` in the test file; 40000 repetitions, best of 3 alternating runs), us per statement:

| | Linux glibc | Linux mimalloc | Linux ours | macOS system | macOS ours |
|---|---|---|---|---|---|
| SELECT prepare / run | 7.48 / 11.02 | 7.47 / 10.99 | 7.19 / 10.60 | 7.81 / 11.05 | 6.53 / 9.46 |
| UPDATE accounts prepare | 9.28 | 8.92 | 8.59 | 9.12 | 7.72 |
| UPDATE branches prepare | 9.02 | 8.82 | 8.44 | 8.75 | 7.38 |
| INSERT history prepare | 5.47 | 5.23 | 5.16 | 5.52 | 4.59 |

Linux: ours 4-7% below glibc and 1-4% below mimalloc. macOS: 14-17% below the system allocator (its malloc is
the slow one, P5-36c). Peak RSS sits between glibc and mimalloc. Safety: Miri (stacked borrows, data races; the OS
layer swaps mmap for `System` under `cfg(miri)`) runs all the crate's tests clean, the stress tests (16 threads,
cross-thread frees, threads exiting with live blocks, adoption: a test checks abandoned segments come back)
and the fuzz target `alloc_ops` (shadow model, alignments to 1 MiB, frees from another thread and after a
thread's exit; ~580k runs with coverage and overflow checks) found nothing; the whole stock binary passes with it.
Not done: a quiet-host rerun of the pgbench table; purge is count-based (2 MiB per heap), not time-based like
mimalloc's, so an idle session keeps up to 2 MiB of free pages plus its spare segment's header.

## P5-15 data-page reads and eviction writes at tpcb c=1 (macOS)

macOS (36 GB, load 8-16 from other work), 2026-12-16, pgbench tpcb scale 100, c=1, 25 s runs, stock and ours alternating,
same `postgresql.conf` (initdb default, `wal_sync_method=open_datasync`, data checksums on, `shared_buffers=128MB`).
`sample` of the session (ours) / backend (stock) for 18 s of each run; per-transaction counts from `pg_stat_io` and
`pg_stat_wal`. "Warm" runs: `max_wal_size=16GB`, `checkpoint_timeout=30min`, a `CHECKPOINT` and a `cat` of both data
folders right before each run, so no checkpoint falls in the window and the data files are in the OS cache.

| warm run | stock 1 | ours 1 | stock 2 | ours 2 |
|---|---|---|---|---|
| tps | 3250 | 2366 | 3726 | 1055 (WAL flush 60% of the session) |
| reads / xact | 1.672 | 1.747 | ~1.67 | 1.757 |
| backend writes / xact (+ bgwriter) | 0.933 (+0.156) | 0.917 | ? (+0.133) | 0.645 |
| extends / xact | 0.0105 | 0.0090 | | 0.0084 |
| WAL bytes / FPI per xact | 8327 / 0.987 | 8399 / 0.993 | | 8959 / 1.061 |
| `pread` per read (samples / reads in window) | 1.24 us | 1.40 us | 1.25 us | 2.1 us (70 samples) |
| read path, share of session time | `pread` 0.9%, `StartReadBuffer` 5.5% (incl. victim writes) | `read_block` 0.9% | 1.0%, 6.2% | 0.6% |
| eviction writes, share of session time | `FlushBuffer` 3.7% | `write_page` 3.2% | 4.0% | 0.7% |

So the data-page read is no longer significant: one `pread` of 8 kB on a cached descriptor per block (no open per read,
no seek, no readahead hint; stock has none on macOS either), about the same time per read as stock, and 4.5% more reads
per transaction (not chased). P5-2's "slow reads" were the OS cache: in runs where the host had dropped the data files
from its cache, both servers paid 0.1-0.4 ms per read (stock 661 tps with `pread` 62% of the backend, stock 1711 tps 38%,
ours 574 tps 50%); a `cat` of the files brings them back to ~1.3 us.

Extends: in runs with a checkpoint's sync phase in the window, ours spent 9.5% of the session in `Smgr::zero_extend`
(about 1.4 ms per extend), against 0-0.4% without. APFS makes a write that extends a file wait while another thread or
process fsyncs that file (Python microbenchmark on this Mac: extend mean 6 ms, p99 64 ms under a concurrent fsync loop;
an overwrite or a read of the same file 14-16 us). Stock is exposed the same way (its checkpointer fsyncs each file once
in the sync phase, as ours does: `sync files=10-44, longest=0.03-0.5 s` in both logs).

Eviction writes and the bgwriter: stock's bgwriter takes 0.13-0.55 of 0.78-1.09 dirty-page writes per transaction at c=1,
yet stock's backend still spends 3.7-4.0% in `FlushBuffer`; ours writes every dirty victim itself in 0.7-3.2% of the
session. A bgwriter would move at most ~3% of c=1 session time to another thread: not worth it at c=1 (proposed task below
for c>=8 on Linux, where it was not measured).

Fixed here: `pg_stat_wal.wal_fpi`/`wal_fpi_bytes` were always 0 (the per-session `WalUsage` counted images, the cluster's
`WalStats` did not; now counted at insert like xlog.c `XLogInsertRecord`), and EXPLAIN (ANALYZE, WAL) printed no WAL lines
(now each node's records, fpi, bytes, fpi bytes as explain.c `show_wal_usage`; stock test `wal_stats`). Gaps:
`wal_buffers_full` stays 0 (ours writes the WAL tail at a fixed 1 MB, not by `wal_buffers`); parallel workers' WAL is not
added to their nodes' WAL lines.

## P5-35 TPC-H Q22 (macOS)

macOS, SF1, 2026-12-17, both servers on the same stock-loaded data dir (copied), default `postgresql.conf`; best of 5
per run, two runs alternating before/after, ms (ours/stock). Load average ~15 (other agents). Output md5 identical to
stock in both modes.

| mode | stock | before | after |
|---|---|---|---|
| serial | 57.1 | 73.3 (1.28x) | 74.5 (1.28x) |
| default | 29.4 | 43.6 (1.48x) | 33.3 (1.17x) |

The 13.2x/7.6x of the last full baseline was gone before this task (P5-32a's index-only fix, P5-39's plans, P5-40's
`= ANY` decode): `EXPLAIN (COSTS OFF)` of Q22 already matched stock in both modes (the anti join runs in the workers
under Gather Merge, GroupAggregate on top), and `SubPlanState::eval`'s 28% was the InitPlan's one run (its own scan of
customer), not a per-row cost: the per-row compare against the cached value is ~1% of samples. No `format!` is left on
the path. What was left in the default mode: the InitPlan ran again in each worker (EXPLAIN ANALYZE `Finalize
Aggregate loops=3`, `Partial Aggregate loops=5`: every worker scanned customer serially before its first row). Now a
Gather evaluates the InitPlans its plan reads in the leader before it launches workers and hands them the values
(execParallel.c `ExecInitParallelPlan`'s `initParam`); EXPLAIN ANALYZE of Q22 is stock's line for line in both modes.
Q2, Q4, Q16 plans and results still match stock.

Left (serial 1.28x; per query from `sample`, ours vs stock): btree probes 11.5 vs 5.5 ms (a new `BtScan` per rescan:
`BtIndex` clone with its Strings/Vecs and an `Arc<Cluster>` clone per probe, the matching items copied into a
`VecDeque` of `Itup`s; under parallel these probes are half of each worker's time, buffer pins contending; the index
only scan also pins 3.7 buffers per probe against stock's 3.0), the outer scan's deform and heap walk ~5 ms more, the
quals themselves (bpchar to text, substring, `= ANY` memcmp) and the InitPlan's scan cost the same as stock. All of
that is in storage (nbtree scan reuse, deform), not this task's crates.

## P5-54 btree rescans (macOS)

macOS, SF1, 2026-12-17, both servers on one stock-loaded data dir (copied), default `postgresql.conf`; each cell best
of 5, best of two rounds alternating stock / before (main 77ec2af4) / after, ms (ours/stock). Load average 12-28 (other
agents). Output md5 identical to stock for all four queries in both modes.

| query | stock serial | before | after | stock default | before | after |
|---|---|---|---|---|---|---|
| Q22 | 50.4 | 71.9 (1.43) | 63.3 (1.26) | 27.4 | 32.9 (1.20) | 26.8 (0.98) |
| Q21 | 536.6 | 775.0 (1.44) | 732.0 (1.36) | 241.8 | 317.4 (1.31) | 284.4 (1.18) |
| Q18 | 778.9 | 1130.3 (1.45) | 1102.6 (1.42) | 884.7 | 1186.2 (1.34) | 1234.3 (1.40) |
| Q2 | 143.9 | 187.3 (1.30) | 166.2 (1.15) | 152.9 | 159.5 (1.04) | 158.2 (1.03) |

(Q18's index scan is one full scan per process, not probes: unchanged, the default-mode spread is noise.)

What changed:

- An index scan keeps its `BtScan` across rescans (`BtScan::rescan`, nbtree.c `btrescan`): no `BtIndex` clone,
  `Arc<Cluster>` clone or key/insertion-key `Vec`s per probe; the killed items of the page it was on are marked first,
  as stock does.
- Matches are plain `(tid, place, len, offset)` items (`so->currPos.items`); the matched tuples are copied into one
  page-sized room (`so->currTuples`), reused while no returned `Itup` holds it, instead of an 8 KB `Arc` copy of every
  page read plus an `Arc` clone and drop per TID. No boxed iterator per page.
- `_bt_readpage`'s high-key check: a forward scan whose last item still matched stops when the high key shows no
  match can be on the right sibling, instead of reading it.
- The heap block stays pinned across rescans and at the end of a scan (upstream's `heapam_index_fetch_reset` is a
  no-op): a nested loop whose consecutive probes land on the same heap page reads it once.
- NestLoop rescans the inner index scan under EXPLAIN ANALYZE too (it built a new node per loop there, which re-read
  the visibility map page per probe), and the last-leaf hint (`BtScan::near`, P5-43) is off under EXPLAIN ANALYZE, so
  Buffers count stock's descents.

EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF), serial, shared hit+read of the inner index scans:

| | stock | before | after |
|---|---|---|---|
| Q22 Index Only Scan orders_o_custkey_idx (19000 loops) | 57001 | 69696 | 57001 |
| Q21 Index Scan lineitem l3 (156739 loops) | 556027 | 629244* | 556027 |
| Q21 Index Scan lineitem l2 (13859 loops) | 54705 | 55489* | 54705 |

(* not main: this branch before the heap block stayed pinned across rescans.)

Q22 parallel: 57003 against stock's 57005. Q18's and Q2's index scan totals match stock too, except Q2's correlated
SubPlan (below).

Left:

1. Key comparisons are half of the probe now (`compare` building a `Datum` per column through `AttCursor`, the
   `support_cmp` lookup per call): ~22 ns per compare against stock's ~10 (from `sample`). The hint saves descents but
   each probe still costs about 1.4x stock's.
2. A correlated SubPlan builds its plan's nodes again per run instead of rescanning them: Q2's `nation_pkey` probes
   under the `min(ps_supplycost)` SubPlan read the heap page again per SubPlan run (6035 hits against stock's 4829).
3. `IndexKeys::key_sets` evaluates the keys into new `Vec`s per probe and clones the `Support` (an `Arc` shared by
   all workers) per key: ~8% of the probe.

## P5-55 btree key comparison, correlated SubPlan rescan (macOS)

macOS, SF1, 2026-12-17, both servers on one stock-loaded data dir (copied), default `postgresql.conf`; each cell best
of 5, best of four rounds alternating stock / before (main 7e3fcbc9) / after, ms (ours/stock). Load average 8-33
(other agents). Output md5 identical to stock for all five queries in both modes, every run.

| query | stock serial | before | after | stock default | before | after |
|---|---|---|---|---|---|---|
| Q22 | 58.4 | 60.2 (1.03) | 57.8 (0.99) | 29.0 | 25.3 (0.87) | 23.9 (0.82) |
| Q21 | 575.1 | 710.7 (1.24) | 673.9 (1.17) | 246.7 | 266.2 (1.08) | 254.1 (1.03) |
| Q2 | 163.8 | 160.3 (0.98) | 157.5 (0.96) | 144.6 | 153.2 (1.06) | 138.3 (0.96) |
| Q17 | 401.5 | 579.5 (1.44) | 593.0 (1.48) | 405.3 | 597.6 (1.47) | 587.1 (1.45) |
| Q20 | 125.2 | 165.2 (1.32) | 133.7 (1.07) | 135.1 | 167.0 (1.24) | 133.6 (0.99) |

A probe-only query (nested loop of 79k index-only probes of `lineitem (l_partkey, l_suppkey)` from `partsupp`,
serial): stock 61 ms, before 112, after 92.

What changed:

- Btree comparisons (`_bt_compare`, `_bt_checkkeys`): each key's comparison proc is resolved once (`Fast`, the
  `ScanKey`'s `sk_func`): btint2/4/8cmp, date_cmp, btoidcmp, timestamp(tz)_cmp compare the stored bytes in place,
  others call the `Support` as before. The insertion key keeps the leading integer columns with their offset in a
  tuple without NULLs (`attcacheoff`) and their value as a word (`ScanInsert::inline`), so `compare` reads them
  straight from the item: no `AttCursor`, no `Datum`, no lookup per call. `checkkeys` does the same when the
  columns up to the last key are fixed-width (no `deform_into`). Fixed-width loads instead of a copy of a variable
  length (was a `memmove` call per value, in `AttCursor::next` too). From `sample`: about 10 ns per compare, was ~22.
- Rescans set only the key arguments (`IndexKeys::eval_args`, `BtScan::rescan_args`): when the key set's layout
  can't change between probes (no array keys, no row-typed arguments: learned from the first `key_sets`), a probe
  evaluates the arguments into a reused `Vec` and writes them into the scan's keys; no `Vec<Vec<ScanKey>>`, no
  `Support` (`Arc`) clone per key, no `set_keys`.
- Correlated SubPlans rescan their plan (nodeSubplan.c `ExecScanSubPlan`) instead of building it again per run:
  one plan state per SubPlan in the `ExecCx` (`es_subplanstates`: the hash join evaluates Q2's SubPlan from its
  hash key and from its hash clause, and stock runs one plan for both). `ExecReScan` for SeqScan (`heap_rescan`),
  BitmapHeapScan, Result, SubqueryScan, plain/sorted Agg and NestLoop (an unparameterized inner side read again
  into a new tuplestore; not under Memoize), besides the index scans P5-54 did; any other node in the tree (hash
  join, sort, CTE scan, ...) and the plan is built again as before. A run that filled an uncorrelated SubPlan's
  cache (an InitPlan inside the SubPlan) builds it again next time too: that answer may depend on the parameters
  and stock would recompute it (`extParam`).

EXPLAIN (ANALYZE, BUFFERS, COSTS OFF, TIMING OFF) of Q2, serial, the `min(ps_supplycost)` SubPlan (shared hit+read):

| | stock | before | after |
|---|---|---|---|
| Aggregate (1207 loops) | 25361 | 26656 | 25361 |
| Index Scan partsupp_pkey (1207 loops) | 4841 | 4930 | 4841 |
| Index Scan supplier_pkey (4828 loops) | 14484 | 14484 | 14484 |
| Index Scan nation_pkey (4828 loops) | 4829 | 6035 | 4829 |

Loops identical. The rest of Q2's plan matches stock's counts too, except the Hash's temp buffers (stock's 8
batches spill; ours don't), the Sort's memory and 9 hits stock's Sort adds over its input. Q20's SubPlan (Aggregate over an index scan, 8508 loops) matches
stock, before and after.

Left:

1. Q17 (1.45x) is its lineitem seq scan and hash join, not the SubPlan (17% of the profile). Its SubPlan's Bitmap
   Heap Scan builds the bitmap with a new `BtScan` per run (`BitmapTree::Index`), and the Bitmap Index Scan has no
   Buffers line (stock: `shared hit=18194 read=231`; the Bitmap Heap Scan total is 6249 short).
2. Probes are still ~1.5x stock in the probe-only query: index-only scans check the visibility map through
   `read_frame` per tuple (`VmBuffer::all_visible`, ~8%; stock keeps the VM buffer pinned), `IndexCols::row` deforms
   with `dbenc::from_disk`'s per-column check, and the per-probe executor bookkeeping (`IndexScanNode::next`, stats).
3. Nodes without a rescan (Hash Join, Sort, Limit, Material over a parameter-free side, CTE scans) still make a
   correlated SubPlan build its whole plan per run.

## P5-56: hot text builtins (macOS, 2026-12-17)

2M-row table of md5 strings (`x`, 32 ASCII), `m` (md5 + 2 spaces + `é日` x3, 70 bytes / 40 chars), `mix` (half with a
leading `Ünï`), `c` (comments with `special ... requests` in 1 of 5); `max_parallel_workers_per_gather=0`, psql wall
time, best of 5, ours release build against stock, same machine. Cause: `textlen` (`mbstrlen_with_len`) went through
`mb::encoding_mblen("UTF8", ..)` per character (a string compare, a 4-byte copy and a bounds check for every
character), and `substring`, `strpos`, `btrim`, `concat` and LIKE had the same kind of per-character or per-call
overhead (a second counting pass, windows() compares, two Vec allocations per trim, `typeio::output` Strings and a
cloned argument row in `concat`). Everything above that used `length()` (upper/lower/`||` rows) was mostly length.

| query (2M rows) | stock ms | ours before | ratio before | ours after | ratio after |
|---|---|---|---|---|---|
| sum(length(x)) | 172 | 512 | 2.98 | 188 | 1.07 |
| sum(length(m)) (multibyte) | 195 | 607 | 3.11 | 212 | 1.02 |
| sum(length(mix)) | 202 | 543 | 2.69 | 200 | 0.96 |
| substring(x from 3 for 10) | 222 | 553 | 2.49 | 261 | 1.13 |
| substr(m, 5, 8) | 215 | 530 | 2.47 | 261 | 1.12 |
| position('ab' in x) | 240 | 352 | 1.47 | 244 | 0.97 |
| strpos(m, 'é') | 284 | 382 | 1.35 | 216 | 0.74 |
| upper(x) | 233 | 578 | 2.48 | 263 | 1.12 |
| lower(m) | 272 | 676 | 2.49 | 300 | 1.09 |
| x \|\| m | 287 | 1005 | 3.50 | 292 | 1.03 |
| concat(x, m) | 345 | 1279 | 3.71 | 400 | 1.15 |
| x like '%ab%cd%' | 197 | 221 | 1.12 | 218 | 1.03 |
| m like '%ab%cd%' | 213 | 237 | 1.11 | 224 | 0.99 |
| x not like '%ab%cd%' | 219 | 265 | 1.21 | 254 | 1.11 |
| x like 'ab%' | 129 | 139 | 1.08 | 151 | 1.14 |
| cm not like '%special%requests%' | 177 | 237 | 1.34 | 210 | 1.10 |
| btrim(x, 'a') | 316 | 741 | 2.34 | 238 | 0.73 |
| left(m,5) \|\| right(m,5) | 369 | 458 | 1.24 | 333 | 0.89 |
| left(x, 5) | 176 | 330 | 1.88 | 212 | 1.16 |

Floor for the scan itself: `count(x)` 0.14 s ours vs 0.10 s stock on this table, so ratios near 1.1 are scan overhead
(not text functions). TPC-H Q13 (customer/orders only, SF1, serial): 0.56 s vs 0.35 s (1.6x); the NOT LIKE alone is
now 0.254 s vs 0.234 s, so the rest is the outer join and the aggregate, not text.

## P5-73: create/drop table loop, catalog snapshot updates (macOS, 2026-12-18)

The P5-20d loop (100x `create table t (a int primary key, b text); drop table t`, one psql session, best of 5,
stock and ours on their own ports and stock-initdb data dirs, `--profile profiling` builds), before = main at
bb8019c8, after = p5-73, runs alternating; load average 17-21 throughout.

| run | stock s | before s | ratio | stock s | after s | ratio |
|---|---|---|---|---|---|---|
| 1 | 0.145 | 0.200 | 1.38 | 0.152 | 0.146 | 0.96 |
| 2 | 0.151 | 0.212 | 1.41 | 0.156 | 0.161 | 1.03 |

Server CPU for 1000 iterations: before 1.68 s, after 1.29 s.

Profile before (`sample`, session threads): `CatalogSnapshot::new` 7% (indexes rebuilt for pg_class, pg_type,
pg_constraint, pg_index on every DDL step; the type I/O maps rebuilt with SipHash on every snapshot, ~3%), whole-catalog
`Vec` copies 3.5% (`Arc::make_mut` on pg_class/pg_constraint/pg_type/pg_index), `Rows::clone` 1.4% (pg_proc's 55 SQL
bodies, 136 kB, and the ACL map deep-copied per step), `CatalogSnapshot::proc` 1.6% (pgstat comparing all ~3400
pg_proc rows of two snapshots at commit), dropping the copies ~1.5%. After: the snapshot work is below 1% together;
what is left is file creation (`open` 28%, stock pays it too), the commit's WAL write, catalog btree inserts.

- pg_class, pg_type, pg_constraint and pg_index are kept like pg_attribute already was (`Split`): the rows of
  initdb's objects and the rest in two shared `Cat`s with their own indexes, so DDL on user objects copies and
  reindexes only the user part. Iteration is system rows first; VACUUM/ANALYZE without a table list now takes
  pg_class's heap order from a scan (`get_all_vacuum_rels`), as the snapshot never kept that order reliably.
- `Cat::retain` leaves rows shared when nothing goes (DROP retained over a dozen catalogs, copying each).
- The ACL map and the SQL bodies are shared until changed; the type I/O maps are cached with pg_type's user part
  per pg_proc and system part, the built-in share keyed by the system part (no fingerprint); FxHash for them, the
  native function maps and DROP's sets.
- pgstat's end-of-transaction object comparison skips pg_proc when both snapshots share it.

After the loop plus CHECKPOINT: pg_class/pg_attribute/pg_type/pg_depend/pg_constraint/pg_index counts equal stock's
(421/3259/637/1770/194/163); the database directory has stock's files except `pg_internal.init` (300 vs 301, the same
52 empty ones), none outside pg_class on either. No Linux figure (the container was in use by P5-69). Left: the
buffer pool's `(RelFileLocator, Fork, u32)` map scan at DROP (`Pool::forget` -> `unmap_where`, ~1.4%; stock looks up
each block of a small relation instead, `BUF_DROP_FULL_SCAN_THRESHOLD`), storage's crate.

## P5-20d: create/drop table loop (macOS, 2026-12-17)

100x `create table t (a int primary key, b text); drop table t` in one psql session, best of 5, the machine loaded
(load average 21-29 from other agents), stock / before (main 1cf9a313) / after side by side in the same run:

| run | stock s | before s | ratio | after s | ratio |
|---|---|---|---|---|---|
| 1 | 0.156 | 0.349 | 2.24 | 0.215 | 1.38 |
| 2 | 0.154 | 0.350 | 2.28 | 0.231 | 1.50 |
| 3 | 0.155 | 0.385 | 2.49 | 0.276 | 1.78 |

CPU seconds of the serving process for 500 iterations: stock 0.54-0.68, before 1.58-1.62, after 0.79-1.04.

- DROP TABLE leaves tombstones like md.c (`mdunlinkfork`, `register_unlink_segment`): the main fork's first segment is
  truncated to 0 and unlinked after the next checkpoint (`SyncPreCheckpoint`/`SyncPostCheckpoint` cycle counter);
  other forks and segments go at once. Redo, temp relations and binary upgrade unlink at once. A tombstone keeps its
  relfilenode from being handed out again (`GetNewRelFileNumber`), DROP DATABASE forgets its tombstones, DROP
  TABLESPACE checkpoints and retries when not empty, CREATE DATABASE's file copy skips them. A crash before the
  checkpoint replays the drop (the WAL is unchanged), which removes the file; stock test `drop_table_crash_tombstones`.
- Catalog updates by OID (pg_class stats, in-place updates, the shared catalog snapshot's reread) probe the oid
  index instead of scanning the catalog.
- pg_attribute rows are split into system and user parts, so DDL copies only the user part; pg_class/pg_type name
  lookups use a hash-keyed index (no name copies per snapshot).

After the loop plus CHECKPOINT: catalog row counts (pg_class, pg_attribute, pg_type, pg_depend, pg_constraint,
pg_index) equal stock's; files in the database directory 300 vs stock 301, the same 52 empty files, no file outside
pg_class on either. Left: the open() of each new file (~26% of samples, as in stock), commit's WAL write, and catalog
btree inserts (nbtree insert, P5-59's area).

## P5-58 TPC-H per-query gaps: hash join rows, int4 keys (Linux, 2026-12-17)

Linux container, `FERRO_BENCH='tpch 5 6 17 13 21 10 8' scripts/linux-check.sh bench`, best of 5, before = main at
73b5c47c and after = p5-58 run back to back; ours/stock (ours seconds). Output md5 identical to stock in every run. Mac
load average 15-21 the whole time: stock's own times moved by up to 25% between the two runs (Q13 serial 0.62 -> 0.65,
default 0.27 -> 0.34), so read the ours seconds too.

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q6 | 1.42 (0.340) | 1.41 (0.355) | 1.14 (0.147) | 1.11 (0.147) |
| Q17 | 1.82 (0.611) | 1.67 (0.545) | 1.87 (0.636) | 1.61 (0.580) |
| Q13 | 1.87 (1.161) | 1.65 (1.073) | 2.16 (0.580) | 1.88 (0.648) |
| Q21 | 1.51 (0.677) | 1.31 (0.660) | 1.35 (0.294) | 1.29 (0.286) |
| Q10 | 1.77 (0.733) | 1.53 (0.730) | 1.29 (0.251) | 1.33 (0.291) |
| Q8 | 0.97 (0.258) | 1.01 (0.292) | 1.28 (0.171) | 1.28 (0.187) |

Re-measured start (main, same day): the 1.88 for serial Q6 in the table above was a noisy run; it is 1.29-1.43 now, and
with shared_buffers 1GB (no reads, CPU only) the Q6 scan over lineitem's first 1.5M rows is 1.25-1.28 (macOS: 1.03).

Profiles (`FERRO_PROFILE=tpch:Q[:serial] scripts/linux-check.sh profile`, plans identical to stock's):
- Q6 serial: deform 23%, `qual_n` 18%, `seq_next` 11%, `HeapScan::advance` 10% (session), io worker pread + checksum 12%
  on its own thread; the session is on CPU 99% of the window, so reads don't wait. Against stock's profile (system-wide
  perf, scaled per run) our deform and scan bookkeeping are 2-3x its `tts_buffer_heap_getsomeattrs` and
  `heapgettup_pagemode` + `ExecStoreBufferHeapTuple`; no single hot spot (annotations spread over the loop).
- Q17 serial: lineitem seq scan (deform 15%, `seq_next` 11%, advance 7%) and the hash join probe of all 6M rows
  (`HashJoin::next` 11%, hashing 9%, a row alloc/free per outer row ~5%).
- Q13 serial: probe misses in the 7 MB customer table (`HashJoin::next` + `Tab::find` ~25%; stock has the same misses
  in `ExecScanHashBucket`), dropping rows (~15%: `o_comment`, read only by the NOT LIKE, is an `Arc` per row carried
  through the join), hash aggregation ~10%, LIKE 6% (stock's `UTF8_MatchText` is 21% of a faster run).
- Q10 serial: the lineitem scan with `l_returnflag = 'R'` (walks 9 columns per row: deform 24%, `seq_next` 8%).

What landed (crates/query/src/exec):
- Hash join row lifecycle: an outer row it is done with goes back to the outer node (`Node::recycle`: a seq scan
  reuses the buffer, no alloc/free per row); joined rows the parent hands back are reused; the last candidate of an
  outer row takes the outer row itself (no clone of its values, no new Vec), put back when the join quals fail so a
  LEFT/ANTI row can still be NULL-extended.
- `hashint4` and `int4eq` inline (`tuplehash::hash_datum`, `Keys::new`): hash join keys and hashed grouping keys of
  int4 hash and compare without the call through the `Support` (TPC-H's keys are all int4); a column key is hashed
  where it is (no clone). Test `int4_keys_inline` checks the answers against the built-ins.
- Small: a seq scan stage's need flags stop at its last wanted column (the deform searched all of them per call), and
  simplehash insert computes its "sparse" ratio (a float division) only where it is used.

Left:
1. Seq scan per-row cost on Linux (Q6, Q10, Q17's scan; 1.25x CPU-only on Linux against 1.03x on macOS): the page copy
   (`copy_pinned`, memcpy ~3%) where stock reads tuples in place under the pin (needs the buffer manager to promise a
   pinned page isn't rewritten under a reader: bufmgr design, not this slice); `advance` + `current()` rebuilding the
   header per row and `seq_next`'s per-row checks (sample, stats, conflict-out) could fuse into one per-page loop.
2. Q17 deforms `l_quantity` and `l_extendedprice` for all 6M lineitem rows; stock's slot deforms only `l_partkey` for
   the hash key and the rest for the 6k matches. Needs a lazily deformed scan row (slot-like) for join probes.
3. Q13: qual-only columns (`o_comment`) ride along in the scan's output row and get allocated per row (> 15 bytes);
   the plan doesn't mark which scan columns only its own quals read (`scan_cols` appends them), so the executor can't
   drop them early. Hash aggregation keeps the whole first row per group plus a `Vec<Group>` (three pointer hops per
   row against stock's two).

## P5-62 TPC-H Q13/Q17: filter-only scan columns, lazy probe deform (Linux, 2026-12-17)

Linux container, `FERRO_BENCH='tpch 5 13 17 5 9 18' scripts/linux-check.sh bench`, best of 5, before = main (378d2b0f,
code as 23d785f0) and after = p5-62 run back to back; ours/stock (ours seconds). Output md5 identical to stock in every
run. Very noisy host: stock's own times moved by up to 22% between the two runs (Q13 serial 0.533 -> 0.648, Q17 serial
0.359 -> 0.410), so the table is followed by two more alternating rounds (main, p5-62, main, p5-62; best of 9, Q13/Q17).

| query | serial before | serial after | default before | default after |
|---|---|---|---|---|
| Q13 | 1.85 (0.986) | 1.79 (1.158) | 1.96 (0.584) | 2.02 (0.638) |
| Q17 | 2.09 (0.751) | 1.65 (0.675) | 2.05 (0.754) | 1.59 (0.684) |
| Q5 | 0.94 (0.753) | 0.95 (0.696) | 1.15 (0.350) | 1.03 (0.345) |
| Q9 | 1.09 (1.437) | 1.13 (1.455) | 0.77 (0.640) | 0.76 (0.635) |
| Q18 | 1.56 (1.469) | 1.45 (1.366) | 1.36 (1.333) | 1.31 (1.316) |

Alternating rounds, ours seconds (ours/stock): Q17 serial main 0.632 (1.53), 0.705 (1.93); p5-62 0.653 (2.07), 0.636
(1.78); Q13 serial main 0.966 (1.81), 1.085 (1.94); p5-62 1.072 (1.83), 0.900 (1.75); Q13 default main 0.647, 0.541;
p5-62 0.611, 0.559. Across all runs the best of ours: Q17 serial 0.632 main vs 0.604 p5-62, Q13 serial 0.966 vs 0.900,
Q13 default 0.541 vs 0.559. So: Q17 a few percent, Q13 serial a few percent, Q13 default nothing measurable; the noise
(10-20% run to run) is bigger than the change. Profiles (cpu-clock, Q17 serial): deform 14.8% -> 12.7% of samples
(the key column only: `begin` + one fetch from the fixed prefix, per row, is most of what is left); Q13 serial: row
drops 10.8% -> 9.0%, allocations 3.1% -> 1.7%.

What landed:
- `Plan::SeqScan::qual_only`: how many of `cols`, at the end, only the scan's own quals read. The planner sets it
  (`Planner::qual_only`) for a column in `scan_only`, not in the reltarget, and not read by what the scan computes
  (`virt`: VIRTUAL columns, PlaceHolderVars at the scan, e.g. a lateral `ROW(i4.f1, i8.q1, i8.q2)` that
  join_wholerow_scoping checks; `scan_only` alone missed those, the reltarget alone missed a scan-level PHV's inputs,
  dml_pullup). The executor deforms them for the quals and returns them NULL: Q13's `o_comment` (an `Arc` per row)
  is dropped in the scan's buffer at the next tuple instead of riding through the join into the aggregate. Plans and
  EXPLAIN are unchanged (the field is executor-only; EXPLAIN reads the reltargets).
- `Node::defer` / `Node::fill`: a hash join whose outer keys are plain columns asks its outer seq scan (direct mode,
  no TABLESAMPLE; through `Instr`) to deform only the key columns in the last stage; the rest of the current tuple is
  deformed into the row (`DeformPos` keeps the walk) at the first candidate of the probe, for an unmatched or
  NULL-keyed row returned (LEFT/FULL), and before a row goes to a batch file or a Parallel Hash partition. Rows read
  back from batch files are whole already. Q17's 6M probes deform `l_partkey`; `l_quantity` and
  `l_extendedprice` only for the rows that find a candidate.
- Hashed grouping with one `int4` key (`int4eq`) keeps the key in the group entry (`Keys::int4_key`) and compares it
  there: the bucket's group no longer reads the group's first row (one hop fewer per input row).
- Stock test `hash_lazy`: filter-only columns, Q13/Q17 shapes, LEFT/FULL/SEMI/ANTI, NULL keys, a column added with a
  default (missing values), batches, EXPLAIN ANALYZE, Parallel Hash, a scan-level PlaceHolderVar, and UPDATE/DELETE/
  MERGE/FOR UPDATE/partitioned UPDATE with filter-only columns.

Left:
1. Q13: between the inner HashAggregate and the join our executor runs a `Result` projection (the join's output list,
   P5-50's "Left 1": fusing the projection into the join) and the rows cycle through three `recycle` hops; the
   profile shows row drops at ~9% (Vec drops in `Node::recycle` and at the end of the probe loop). The hash table's
   group still holds a `Vec<Group>` (a second allocation per group, one more hop than stock's pergroup states next to
   the first tuple), and spilled batches write the whole input row (stock writes only the needed columns).
2. Q17: what's left of the probe deform is per-call overhead (`deform_some`'s setup, `Vec::resize` of the deform
   buffer) for one column; stock's `slot_getattr` of a column at a cached offset is a few instructions. A per-scan
   fast path for "one fixed-offset column" would live in the storage crate.
3. Only seq scans defer; index and bitmap heap scans (and a Project over a scan) return whole rows.

## P5-61 seq scan per-row and per-page cost: TPC-H Q6 on Linux (2026-12-18)

Setup: `ferro-linux` container (arm64, 6 CPUs, cpu-clock perf only). "CPU-only": table `li` = lineitem's first 1.5M
rows, `shared_buffers=1GB`, every page cached, serial, stock and ours alternating, best of 7, md5 equal. Host load 2-4
during the final runs; the same binary moved up to 5% between phases, and a change to one function's code
(`seq_next`) without any runtime effect moved `count(*)` by up to 20% (see below).

Profiles, Q6 CPU-only before the change. Stock: `tts_buffer_heap_getsomeattrs` 24.8%, `ExecInterpExpr` 21.9%,
`heap_prepare_pagescan` 6.2%, `heapgettup_pagemode` 5.1%, `ExecStoreBufferHeapTuple` 3.2%. Ours: `deform_some` 30.3%,
`qual_n` 20.6%, `seq_next` 15.1%, `HeapScan::advance` 9.0%, the 8 kB page copy (glibc memcpy) 4.6%. Quals cost the
same; per-row scan bookkeeping (~27 ms vs ~12 ms) and deform (~28 vs 16 ms) were the gap. macOS (`sample`, after):
the same shape (`seq_next` with the inlined quals 45%, `deform_some` 32%, page copy 6.5%, `take_copy` 4.6%); macOS was
at 1.03x before and is 0.89x after, so the Linux-only part was the bookkeeping, not the page copy. TPC-H Q10 serial
(default `shared_buffers`, Linux): `deform_some` 16.5% + 3.2%, `seq_next` 11.5%, the io worker's kernel copy 8.7%,
hash join `find` 5.6%, `bpchar_eq` 3.6%.

What was tried:
1. Reading in place under the pin (no page copy): built (d33b8f5e) and measured; no gain on Linux or macOS (serial
   Q6 71.9/72.7 in place vs 72.8 ms copying; parallel 26.4/27.5 vs 27.1): the copy's cache misses move to the deform.
   Dropped; the design and what it needs (VACUUM's defrag must ask `Pool::cleanup_ok` with the page held, else only
   change line pointers) is in `crates/storage/src/bufmgr.rs`'s module doc.
2. Codegen: `+lse` is already on (`.cargo/config.toml`). The `dist` profile (thin LTO, codegen-units=1): Q6 slower
   (91.4 vs 79 ms), build 219 s. `-C target-cpu=native`: no change (80.1 vs 79.1 ms), build 89 s. Kept as is.

What landed:
- `HeapScan` parses a page's line pointers and tuple headers once, when the page is taken (`collect`: an `Item` per
  LP_NORMAL tuple, with offset, length, infomasks, xmin/xmax/cid/ctid; a corrupt one is reported where the old walk
  reported it); `advance` is a counter bump for a raw (executor) scan, `current` a slice of the copied page. The
  on-access prune hint comes from the same pass (`take_copy`).
- A later qual stage whose columns the first stage's walk passed reads each at the start `DeformPos` kept
  (`HeapTuple::walked_value`) instead of another `deform_some` call; `expr::qual_one` for the one qual a stage has;
  `#[inline]` on the per-row accessors (no LTO in release, so cross-crate small fns weren't inlined);
  `ExecCx::filtered` returns early without instrumentation.

CPU-only, ms (ours/stock):

| query | main | after |
|---|---|---|
| Q6 | 79.8 (1.21) | 66.2-66.7 (0.99-1.02) |
| `count(*) where l_returnflag='R'` | 77.2 (1.28) | 68.7 (1.15) |
| Q1 | 660 (1.12) | 658-670 (1.11-1.12) |
| `count(*)` | 60.3 (1.55) | 54.0-54.8 (1.40) |

TPC-H sf1, default settings, seconds (ours/stock), best of 5, after/before/after back to back:

| query | after | before (main) | after |
|---|---|---|---|
| Q6 serial | 0.311 (1.12) | 0.322 (0.96) | 0.309 (0.93) |
| Q10 serial | 0.684 (1.49) | 0.703 (1.28) | 0.640 (1.26) |
| Q1 serial | 2.758 (1.14) | 2.797 (1.12) | 2.785 (1.13) |
| Q17 serial | 0.574 (1.56) | 0.539 (1.38) | 0.602 (1.36) |
| Q6 default | 0.123 (0.98) | 0.142 (1.02) | 0.147 (1.03) |
| Q10 default | 0.302 (1.32) | 0.293 (1.34) | 0.318 (1.44) |
| Q1 default | 0.949 (1.20) | 0.944 (1.19) | 0.966 (1.20) |
| Q17 default | 0.589 (1.57) | 0.589 (1.45) | 0.654 (1.55) |

Stock's own Q6 serial moved 0.278-0.337 s between phases; at default `shared_buffers` Q6 reads lineitem through the io
workers (kernel copy 8-14% of samples), which this task didn't touch, so the end-to-end change is within the noise.

Left:
1. `count(*)` (no quals, no columns) is still 1.40x: what's left is `seq_next`'s fixed per-row cost (the visibility,
   predicate-lock and stats checks, the stage loop, the `Vec` row return through `next_node` and the aggregate). Its
   codegen is fragile: the same source with one call un-inlined ran 54 vs 64 ms. Splitting a no-qual, all-visible
   fast loop out of `seq_next` would make it stable.
2. Deform: `deform_some`'s per-call setup (closure, `begin`, need-flag scan) for one or two columns; stock's
   `slot_getsomeattrs` with a cached `tts_nvalid` is a few instructions.
3. Q10/Q17 serial gaps are in the joins (hash `find`, probe deform), not the scan.

## P5-53 Q9 `p_name like '%green%'` estimate (macOS, 2026-12-17)

No bug: the gap P5-50 saw (ours 12121/16162 rows vs stock 8081/6061) is ANALYZE's random sample, one draw each.
The estimate is histogram_selectivity's matches among the 99 inner bounds of p_name's histogram (no fixed prefix,
101 bounds, no MCVs, nullfrac 0): 6061 = 3/99 x 200000, 8081 = 4/99, 12121 = 6/99, 16162 = 8/99. True count: 10664.

- Selectivity code: `selfuncs.rs patternsel` follows like_support.c patternsel_common and selfuncs.c
  histogram_selectivity (min_hist_size 10, n_skip 1, hist_size < 100 blend, clamp, MCV part, nullfrac).
- Stats, table sampled whole (part_small, 20000 rows): pg_stats for p_name (null_frac, n_distinct, avg_width,
  histogram_bounds, correlation) byte-identical to stock.
- Sampling, full part (200000 rows, 30000 sampled), 100 ANALYZEs each: green bounds (of 101) mean 5.31 sd 2.01
  stock, 5.67 sd 2.21 ours; p_partkey median bound mean 100006 sd 494 stock, 99944 sd 554 ours. Same distribution.
  Single draws ranged 2..10 on stock (4040..20202 rows); one check had stock at 12121 and ours at 6061.
  acquire_sample_rows (Knuth S block sampler, Vitter X/Z reservoir) matches analyze.c/sampling.c step by step.
- Q9 at SF1 with both servers re-ANALYZEd until the part estimate was 8081: EXPLAIN (COSTS OFF) identical; costs
  differ in the last digits from the other tables' samples (rows 101024 vs 101013); serial EXPLAIN ANALYZE prints
  `Buckets: 16384 (originally 8192)` for part's Hash on both. Only diff left: the final Sort's
  `external merge  Disk: 19512kB` vs stock's 20808kB (spill file format, not this task).

Stock seeds ANALYZE from pg_global_prng_state (random per backend), so a fixed-seed match isn't possible; compare
Q9 plans after pinning the estimate (re-ANALYZE part until both agree), not across one random draw.

## P5-69 per-statement work outside the planner (Linux, 2026-12-18)

pgbench select-only (`-S`, simple protocol), `-S -M prepared` (P) and `SELECT 1` (one), scale 100, in the Linux
container. CPU per statement = server CPU (stock: postmaster cutime+cstime of exited backends; ours: process
utime+stime) / transactions; 10 s runs, stock / main (base) / this branch taking turns in rotating order, base and
ours on one data dir. The host was busy (other agent, VM swapping), so S rounds spread 40-90 us; read medians.

Syscalls per statement (strace -f, c=1, N=20000; busiest thread), same before and after:

| | stock S | ours S | stock one | ours one |
|---|---|---|---|---|
| recvfrom | 1.00 | 1.00 | 1.00 | 1.00 |
| sendto | 1.00 | 1.00 | 1.00 | 1.00 |
| pread64 | 1.76 | 1.77 | - | - |
| lseek | 2.00 | - | - | - |
| epoll_pwait | 0.00 | 1.00 | 0.00 | 1.00 |
| total | 5.77 | 4.78 | 2.01 | 3.00 |

Ours waits in epoll before each read; stock under strace never sees EAGAIN, but without strace it reads, gets
EAGAIN, then waits, so ours is no worse when idle. No clock_gettime, sigprocmask, setitimer, futex or kill on
either side per statement (clocks are vDSO).

What was per-statement work and is gone:

- GUC reads: 42 by-name lookups and 52 `Guc::memo` calls per simple statement -> about 4 and 0. `Guc::changes()`
  is now a values id new on every change, and the session keeps the settings the protocol loop, logging, timeouts,
  and the query context read (`tcop::Hot`) and rebuilds them only when the id moves. The same for
  `DateTimeConfig` (built when a setting changes, lent to the query context instead of cloned 3x per statement).
- Clock reads: 5 per simple statement -> 3 (stock 4). Query/Execute read the clock once at dispatch and use it as
  statement_timestamp() and pg_stat_activity.query_start/xact_start, as stock does; log_duration is
  now - statement start (postgres.c check_log_duration).
- Shared counters bumped by every session: the committed catalogs are read without the shared RwLock while the
  catalog generation holds; the catalog and cluster `Arc`s are borrowed or set only when changed.
- One query context (and one snapshot) for a simple query's prepare and its permission check (stock takes 2
  snapshots per simple SELECT; so do we now).
- SaveTransactionCharacteristics only for AND CHAIN; command tags and compute_query_id without allocating;
  FxHash for smgr's open-file map and the shared catalog map.

CPU per statement, us (median of 5 rounds at c=1, of 3 at c=8; tps in brackets):

| | stock | base (main) | this branch |
|---|---|---|---|
| one c=1 | 15.1 (29.3k) | 25.0 (22.7k) | 23.4 (23.9k) |
| S c=1 | 52.7 | 66.1 | 63.5 |
| P c=1 | 27.4 | 35.6 | 32.3 |
| one c=8 | 4.7 (863k) | 17.5 (287k) | 10.9 (438k) |
| S c=8 | 47.9 | 45.7 | 47.0 (best 40.5 vs base 44.8) |

An earlier run of the same kind (before the last commit) gave one c=1 base 25.0 / ours 20.3. At c=8 the
shared-`Arc` and shared-lock removals matter most: `SELECT 1` +53% tps.

Left, by profile share of select-only (c=1 and c=8, perf --no-inline):

- prepare ~30% (planner 17%, analyze 5%): P5-67.
- executor startup ~7% (`exec::init`: index keys, expression compile, catalog lookups through SipHash maps and a
  proc scan): catalog crate, P5-73.
- dropping plan trees ~2%: P5-64 (arena).
- commit/start of the implicit transaction ~5%: P5-70.
- smgr `block_file` takes a shared RwLock, a shared clock `fetch_add` and a shared `Arc<File>` count per block
  read (0.6% at c=8, and contention grows with clients): storage, not done here.
- the lock-wait context (`LockWait`) is still rebuilt per transaction (its catalog-accepted state resets).
- c=8 kernel time: `copy_to_user` 6.7% and spinlock 6% from pread of data pages (stock reads from shared buffers).

## P5-70 tpcb syscalls and commit path per transaction (Linux, 2026-12-18)

pgbench tpcb (simple protocol, `BEGIN; 5 statements; END;`), scale 100, the Linux container. Scripts kept in the
worktree's `build/scratch` (strace.sh, bench.sh, profstock.sh, buckets.sh, sub.sh, walstats.sh).

Syscalls per transaction (`strace -f -c` on every server process/thread, c=1, 4000 transactions after a warm-up):

| | stock | ours before | ours after |
|---|---|---|---|
| recvfrom | 7.01 | 7.00 | 7.00 |
| sendto | 7.00 | 7.00 | 7.00 |
| epoll_pwait | 0.02 | 7.00 | 7.00 |
| lseek | 8.02 | - | - |
| pread64 | 1.86 | 1.85 | 1.86 |
| pwrite64 (WAL, one per commit, 16-24 kB) | 1.01 | 1.01 | 1.01 |
| fdatasync | 1.00 | 1.00 | 1.00 |
| futex | 0.00 | 1.03 | 0.04 |
| total | 26.01 | 25.97 | 24.98 |

No kill, setitimer, sigprocmask or clock syscalls per transaction on either side (clocks are vDSO); the WAL goes
out in one pwrite per commit on both. The one extra was a futex wake after every flush: releasing the WAL write
lock always called `notify_all` (Rust's condvar does the syscall even with no waiter). Stock's epoll_pwait is
missing only under strace (the slowed server never finds the socket empty); without strace it reads, gets
EAGAIN and then waits, so our epoll-then-read is one syscall fewer per statement.

Where the CPU goes (`perf record -F 499 --call-graph fp` on our server and on stock's backends; each sample put
in the deepest bucket on its stack; us per transaction = samples / 499 / transactions in the window):

| bucket | stock c=1 | ours c=1 | stock c=8 | ours c=8 |
|---|---|---|---|---|
| total | 198 | 244 | 259 | 322 |
| plan | 25.6 | 36.8 | 34.2 | 40.2 |
| analyze (+ lock_query) | 9.6 | 16.1 | 18.7 | 24.9 |
| parse | 7.0 | 9.9 | 15.3 | 13.9 |
| rewrite | 1.5 | 3.4 | 1.7 | 5.3 |
| prepare, outside those (fold_query, aclchk::mark, walks) | - | 10.8 | - | 13.2 |
| executor startup (stock: + ExecutorEnd) | 8.1 | 15.8 | 10.0 | 20.1 |
| executor run (heap/btree/WAL insert, no I/O) | 26.5 | 37.2 | 28.6 | 45.7 |
| data page pread | 26.2 | 22.0 | 12.9 | 15.1 |
| eviction writes | 14.6 | 9.4 | 10.7 | 10.6 |
| commit WAL write + fdatasync | 21.1 | 20.1 | 28.7 | 24.1 |
| commit, the rest | 3.3 | 3.2 | 5.4 | 4.9 |
| start transaction command | 0.4 | 1.5 | 1.3 | 2.3 |
| send (kernel wakeup of the client) | 26.4 | 25.5 | 47.9 | 46.0 |
| recv / wait | 13.8 | 12.3 | 28.7 | 22.7 |
| tcop simple query, outside the above | 3.3 | 13.4 | 6.8 | 18.6 |
| protocol loop / other | 10.8 | 6.2 | 7.7 | 14.1 |

So the syscalls and the commit path cost what stock's do (kernel time is a smaller share of ours only because
our user time is larger). The gap is user time in front-end and executor work: plan +6-11, prepare outside
parse/analyze/plan +11-13, executor startup +8-10, executor run +11-17, analyze +6, tcop's own +10-12 (dropping
the plan and parse trees ~3.2, unnamed statement/portal map ~1.3, utility hooks for BEGIN/END ~1.4, statement
snapshot ~1.2, datetime config ~0.9, per-statement clock reads). Executor startup per DML statement: index scan
init 5.4 (IndexKeys compile 1.8, btree_cached 0.7), `open_indexes` 2.2-2.7 (index_info rebuilt per statement:
quoted column names, constraint scan), target-list compile 2.3. Our growth from c=1 to c=8 (+32%) matches
stock's (+30%): nothing contended shows. The lock-wait context rebuild is 0.1 us per transaction
(`set_lock_wait`), left as is.

WAL: record types per transaction = stock (HOT_UPDATE x3, INSERT, COMMIT, with FPI_FOR_HINT / PRUNE_ON_ACCESS
where a page needs it), for 3 transactions at c=1 and 8000 at c=8 (`pg_waldump --stats=record`: the same record
types; counts of FPI_FOR_HINT / PRUNE_ON_ACCESS depend on each data dir's history and checkpoint timing).

Landed:

- WAL write lock (`WalIo`): waiters counted under its mutex; the release wakes only if someone waits (no futex
  per commit at c=1). Flush order unchanged.
- `SyncRepWaitForLSN`: no synchronous standbys defined -> return before taking the sync-rep mutex and cloning
  the interrupt closures (syncrep.c reads `sync_standbys_status` unlocked the same way); was a global mutex per
  commit with the default `max_wal_senders`.
- END / COMMIT save the transaction characteristics only for AND CHAIN (3 GUC reads + 3 Strings per commit).
- ModifyTable startup: the RLS check layout only with RLS checks, RETURNING's OLD/NEW layout only with
  RETURNING, the stored-generated layout only with stored generated columns; the per-statement "rows changed by
  me" set uses the fast hasher (no RandomState / SipHash per row).

CPU per transaction, us (bench.sh: stock / main / branch taking turns, 10 s runs, median of 5 rounds; stock =
its backends + live background processes, ours = the whole process; tps medians in brackets):

| | stock | main | branch |
|---|---|---|---|
| c=1 | 219 (1146) | 231 (2375) | 229 (2329) |
| c=8 | 294 (4900) | 351 (7509) | 342 (6486) |

The host was busy (load 1.3-4.9, other agent); rounds spread 10-30%, so the branch's 1-3% is within the noise.
Ours/stock CPU per transaction was 1.05 (c=1) and 1.16-1.19 (c=8) in these runs, 1.23-1.24 by the profiles;
the 1.4x of P5-32c no longer shows. (Stock's tps is lower at c=1 in these runs: time spent waiting, not on
CPU, not looked into.)

Left (outside server/storage): planner and analyzer CPU; prepare work outside them (fold_query 2.9, aclchk::mark
2.4 us/xact); executor startup per DML statement (index_info per statement -> cache it with the catalog
snapshot; IndexKeys / target list compile); executor run (btree descent and heap fetch per statement: stock
26.5 vs ours 37.2 us/xact at c=1); dropping plan/parse trees (P5-64 arena).

## P5-74 select-only c=8: block reads and per-block shared state (Linux, 2026-12-18)

pgbench `-S` (simple protocol), scale 100 (`pgbench_accounts` 1281 MB + pkey 214 MB), `shared_buffers` 128MB on
both (default config, stock-initdb data dirs, `show shared_buffers` checked on each), Linux container. Scripts in
the worktree's `build/scratch` (run.sh = linux-check's `cmd` on a private volume `ferro-p574`, reads.sh, prof.sh,
bufcat.sh, grow.sh, bench.sh = P5-70's rotation with `-S`).

**The premise was wrong: stock reads the same blocks.** P5-69 took the kernel copy in our c=8 profile for reads
stock serves from shared buffers; stock's profile has it too (`__arch_copy_to_user` 12.1% of stock's samples, 5.6% of
ours). Both pools hold 128MB of a 1.5GB working set, so both miss on 1.67 of the 4 blocks a statement touches
(btree root + inner + leaf, heap) and read them from the page cache, at every client count:

| per statement | stock c=1 | stock c=8 | ours before c=1 | ours before c=8 | ours after c=1 | ours after c=8 |
|---|---|---|---|---|---|---|
| blks_read (pg_stat_database) | 1.668 | 1.668 | 1.667 | 1.667 | 1.667 | 1.668 |
| blks_hit | 2.34 | 2.33 | 2.33 | 2.33 | 2.33 | 2.33 |
| pread64 (strace -f) | 1.677 | 1.668 | 1.666 | 1.668 | 1.666 | 1.667 |
| lseek (strace -f) | 2.00 | 2.00 | - | - | - | - |

Same pool size, same hit/miss split, same clock sweep result; our pool is shared (one per cluster, like stock's),
pages stay in it after a read, and no miss path is taken where stock hits.

**Where c=8 really differs** (perf cpu-clock 499 Hz on stock's backends / our server, 15 s; samples split by
whether a buffer-manager frame is on the stack, us per statement; "buf" = ReadBuffer..smgr/md/pgaio for stock,
`storage::bufmgr`/`smgr`/`pin_hit`/`IndexFetch::move_to` for ours; ours' buf user includes the btree key
compares run inside `read_with`, ~0.5):

| us/statement | stock c=1 | ours c=1 | stock c=8 | ours c=8 | stock c=32 | ours c=32 |
|---|---|---|---|---|---|---|
| total | 36.2 | 48.6 | 23.1 | 35.2 | 25.5 | 30.4 |
| buffer manager, kernel (pread; stock + lseek) | 8.7 | 6.9 | 4.1 | 3.2 | 3.7 | 2.8 |
| buffer manager, user | 4.5 | 4.4 | 4.3 | 4.9 | 4.2 | 4.5 |
| rest, kernel (socket send/recv) | 5.4 | 5.7 | 2.2 | 3.0 | 2.3 | 2.3 |
| rest, user (parse, plan, execute, protocol) | 17.6 | 31.5 | 12.5 | 24.2 | 15.4 | 20.8 |

The buffer manager costs what stock's does (user) or less (kernel: no lseek). The whole c=8 gap is user CPU outside
it: 24 vs 12.5 us per statement. That gap is ~1.8x at c=1 too, but c=1 also pays ~20 us of wakeup/idle kernel time
per statement on both sides, which hides it (CPU ratio 1.34 at c=1, 1.52 at c=8).

Shared state that grows with clients (self us/statement of ours at c=1 -> c=8 -> c=32, main): `Transam::claim`
0 -> 0.29 -> 0.26 (every transaction CAS'd each taken xmin slot, an exclusive cache line per other session, under
the slot list's lock), `LockTable::claim_fast` 0.04 -> 0.26 -> 0.22 (same for fast-path lock slots, unpadded so
neighbours shared cache lines), `bufmgr::Shared::lookup_pin` 0.19 -> 0.46 -> 0.43 (partition lock + pin CAS on the btree
root's frame: stock's same design, `LWLockAcquire` grows 0.07 -> 0.15 there), `Shared::alloc` 0.13 -> 0.35 (miss
path, two partition write locks: as stock's `BufferAlloc`), `Shared::nblocks` 0.07 -> 0.15 (the pool-wide size
map's read lock, taken by the planner and by every index heap fetch), `Smgr::block_file` 0.40 -> 0.46 (fd cache
RwLock + LRU clock `fetch_add` + `Arc<File>` clone per block read). Outside storage: `CatalogSnapshot::btree_shared`
0.07 -> 0.31, `indxpath::Rel::relation_info` 0.07 -> 0.19, `rel_derived` 0.03 -> 0.13.

Landed (storage only):

- Block reads find their segment file in the session's own cache (`smgr::LocalCache`, 8 files; stock: each backend's
  VFD cache) while the shared fd cache's generation holds (bumped under its write lock, i.e. whenever an entry may
  go): no shared lock, clock or `Arc` count per read. A segment is emptied before it is removed (md.c
  `do_truncate` in `mdunlinkfork`/`mdtruncate`), so an idle session's cached handle holds no disk space.
- Fork sizes are a cell per fork; sessions keep the cells they read (16) while the size map's generation holds
  (bumped when cells are dropped), so the planner's sizes and each index heap fetch read no shared lock.
- A transaction takes its session's last xmin slot and fast-path lock slot first (a backend keeps its `PGPROC`);
  scans pass taken slots with a load instead of a failed CAS; `FastSlot` padded to its own cache line.
  `Transam::claim` 0.82% -> 0.12% of samples, `claim_fast` 0.75% -> 0.08%, `block_file` 1.30% -> 0 (`read_block_in`
  0.20%), `nblocks` 0.41% -> 0.19% (`LocalCache::with`).

Not changed: the hit path (`BufTableLookup` under the partition's shared lock, then the pin CAS and the frame's share
lock) already matches stock's `BufferAlloc`/`PinBuffer`; its cost and growth equal stock's.

CPU per statement and tps (bench.sh: stock / main / branch taking turns, 10 s, median of 5 rounds; stock = backends
+ live children, ours = whole process). The host was busy (load average 14-33, another agent), rounds spread
20-40% (one c=1 round each of stock and branch fell to ~4k tps):

| | stock | main | branch |
|---|---|---|---|
| c=1 us/statement (tps) | 45 (14.9k) | 53 (13.5k) | 52 (13.5k) |
| c=8 | 26 (191k) | 39 (128k) | 39 (125k) |
| c=32 | 29 (179k) | 34 (157k) | 35 (152k) |

An earlier, quieter 3-round run (load 7) gave c=8 stock 22 (230k) / main 31 (166k) / branch 33 (157k), c=32 27
(197k) / 28 (191k) / 28 (190k). The profiles put the change at ~1 us per statement at c=8 (35.2 -> 34.0); the
rounds can't resolve that. Ours/stock tps: c=1 0.91, c=8 0.65-0.72, c=32 0.85-0.97.

Left (outside storage): user CPU per statement in parse/analyze/plan/execute/protocol, 2x stock's at c=8 (the
P5-67/P5-73/P5-75 line of work); catalog-side shared state per statement (`btree_shared`, `relation_info`,
`rel_derived` grow 3-4x from c=1 to c=8: shared `Arc`/lock traffic in the catalog crate). In storage: per-xact
`new_owner` (`fetch_add` on one counter) and `forget_owner` (sharded mutex) are left; `lookup_pin`'s hashing
(`TagHasher` over the 6-field tag, twice: partition and map) ~0.2 us per statement.

## P5-75 executor startup, prepare extras, shared catalog caches (Linux, 2026-12-18)

pgbench tpcb and `-S` (simple protocol), scale 100, the Linux container on a private volume. Scripts in the
worktree's `build/scratch` (prof3.sh = perf profiles of stock / main / branch taking turns, table.sh = P5-70's
buckets per server, syms.sh = self time of chosen symbols, bench.sh / benchS.sh = P5-70's CPU-per-xact rotation).
The host was very busy throughout (load average 20-30 from other work, container load 2-10): stock's own
CPU per transaction swung from 198 (P5-70) to 270-410 us between runs, so only columns from the same
interleaved run compare.

Landed:

- `ExecOpenIndices` without `BuildIndexInfo` per statement: a user table's ready btree indexes' catalog-derived
  part (`IndexDesc`: the btree descriptor, key column names and types, exclusion operators, parsed expressions
  and predicate) is kept per catalog snapshot through `rel_derived` (relcache.c's `rd_indexlist` + index entries);
  only index expressions/predicates are compiled per statement, and only when there are some. Other access
  methods (they read their metapages), catalogs (their locators move with the relation map) and btrees on
  user-defined comparison functions are built per statement as before (`rel_derived_if` lets a build say so).
- Index scan startup shares the snapshot's `Arc<BtIndex>` (was two deep copies per scan: `btree_cached` and
  `BtScan::shared`; storage's `BtScan::shared` takes the `Arc`).
- The snapshot's `btree_shared` and `rel_derived` caches are split by thread (`PerThread`: 32 cache-line
  aligned shards, picked by an FxHash of the thread id): a session reads and fills its own shard, with its own
  lock word and its own copies of the values and their `Arc` counts, as each backend has its own relcache.
- Function lookup (`implementation_in`: proc row, a dozen name lists, SipHashed builtin tables) kept per snapshot
  and function.
- Prepare: one constant-folding `ExecCx` per statement (was two); `RTEPermissionInfo` column sets are bitsets
  (`aclchk::Cols`, a `Bitmapset`), not `BTreeSet`s built, cloned and freed per statement; the
  `RelationIsScannable` walk over the whole statement runs only when the snapshot has an unpopulated
  materialized view.
- The per-transaction TOAST info map uses the fast hasher (every DML statement's ModifyTable startup removed
  its table's entry with SipHash).

Per-transaction buckets, tpcb c=1, us/xact (perf cpu-clock 499 Hz, P5-70's buckets; each sample in the deepest
bucket on its stack). Left: P5-70's quieter run. Right: this task's interleaved run (stock / main / branch taking
turns, 2 rounds x 20 s, means); stock was profiled in the busier slots there:

| bucket | P5-70 stock | P5-70 ours | stock | main | branch |
|---|---|---|---|---|---|
| total | 198 | 244 | 414 | 313 | 299 |
| executor startup (stock: + ExecutorEnd) | 8.1 | 15.8 | 16.1 | 17.4 | 15.4 |
| prepare outside parse/analyze/rewrite/plan | - | 10.8 | - | 13.9 | 14.4 |
| tcop simple query, outside the above | 3.3 | 13.4 | 8.7 | 16.4 | 16.4 |
| plan | 25.6 | 36.8 | 58.5 | 41.5 | 43.7 |
| analyze | 9.6 | 16.1 | 26.7 | 23.3 | 22.4 |
| parse | 7.0 | 9.9 | 28.5 | 14.3 | 14.4 |
| rewrite | 1.5 | 3.4 | 2.8 | 4.9 | 6.4 |
| executor run | 26.5 | 37.2 | 60.1 | 53.8 | 51.5 |

(The branch profiled there had everything above but the bitsets.) Inside executor startup, ModifyTable's target
setup went 5.6 -> 1.3-3.0 us/xact (`open_indexes` 2.5 -> 0) and `IndexKeys::new` 3.5 -> 1.4-2.9; the rest is
compiling target lists and quals (layout maps, `compile`).

Shared caches at c=8 (`-S`, self us/statement, 2 rounds each, main -> branch): `btree_shared` 0.257 -> 0.096,
`relation_info` 0.174 -> 0.063, `rel_derived` (index list + column names) 0.188 -> 0.028 + the shard lookup
0.073 (`thread::current`, hash, uncontended mutex), `find_relation` 0.041 -> 0; together 0.66 -> 0.26 us, about
what they cost at c=1.

What is left in tcop's simple-query handling (server crate; branch profile, us/xact at c=1, 2 rounds): dropping
the plan and query trees (`Prepared`) 2.3-3.8 and the raw parse trees 0.6-1.3 (P5-64's arena), `stream_plan`'s own
code 2.2-3.5, `send_notices` 0.7-0.8 (taking the buffer manager's damaged-page list, the GUC and xact notice
lists), `session_cx` 0.5-1.2, `sync_datetime_config` 0.5-0.7, the unnamed statement/portal maps 0.2-0.8
(SipHash `HashMap<Vec<u8>, _>`), utility hooks for BEGIN/END 0.4-0.6, the statement snapshot 0.3-0.6. Stock's
3.3 is `exec_simple_query`'s own bookkeeping; ours carries tree drops stock frees with a memory context reset.

Left in prepare: `aclchk::mark` + `gather` + `collect_funcs` (x2) + `null_whole_rows` + `prune_subquery_outputs` are
separate walks over the statement where stock marks permissions while analyzing and folds inside the planner;
folding (`fold_query`, 2.2-2.6) is the same work as stock's `eval_const_expressions` (counted in stock's plan
bucket). Merging those walks into the analyzer is a larger change than this task's.
