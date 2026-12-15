# TPC-H baseline — stock Postgres 19.0

Scale factor 1, official TPC-H kit 2.14 (`dbgen`/`qgen`, default substitutions), kept in
`build/tpch` under the TPC EULA, never committed. Script: `scripts/bench-tpch.sh [port] [host] [sf]`.
Stock server with default config (`shared_buffers` 128MB, `work_mem` 4MB, parallel query on).
Spec PKs/FKs plus indexes on FK columns, then `VACUUM ANALYZE`.

**Provisional:** run while three agents were compiling; redo on an idle machine (P0-6).
Not an official TPC-H result (no power/throughput test, no refresh functions).

load (copy + keys + indexes + vacuum analyze): 62s
| query | seconds |
|---|---|
| Q1 | 1.293 |
| Q2 | .393 |
| Q3 | .636 |
| Q4 | .811 |
| Q5 | 1.995 |
| Q6 | 5.917 |
| Q7 | 1.582 |
| Q8 | .651 |
| Q9 | 1.852 |
| Q10 | 1.352 |
| Q11 | .155 |
| Q12 | 1.774 |
| Q13 | .603 |
| Q14 | .765 |
| Q15 | 33.924 |
| Q16 | .313 |
| Q17 | 2.873 |
| Q18 | 1.117 |
| Q19 | 1.037 |
| Q20 | .373 |
| Q21 | 6.469 |
| Q22 | .237 |
| total | 66.122 |

## ours vs stock (2026-12-14)

Same machine, both release builds (ours: `cargo build --release -p server`, started with
`scripts/ferro-server.sh start 54392`; stock: `scripts/stock-server.sh start 54391`), both on
a stock-initdb data dir with the same default `postgresql.conf` (`shared_buffers` 128MB,
`work_mem` 4MB, `fsync` on, `max_parallel_workers_per_gather` 2, `jit` off, data checksums on).
Queries: `TPCH_SKIP_LOAD=1 TPCH_TIMEOUT=30 scripts/bench-tpch.sh <port>`, two passes each,
alternating stock/ours, best of 2. Load average 12-16 during all runs (another agent's TAP
tests and the usual background load on a 14-core machine): small queries are noisy, but
the ratios below are far outside the noise. Results of all 22 queries are identical
(`psql -A` output compared byte for byte; Q3/Q9/Q16/Q22 on ours with parallel query off).

| query | stock s | ours s | ours/stock | note |
|---|---|---|---|---|
| Q1 | 0.756 | 4.201 | 5.6x | numeric agg (P5-11) |
| Q2 | 0.398 | 0.299 | 0.75x | |
| Q3 | 0.297 | error | | `variable not found in subplan target list`; 2.49 s with parallel off (8x) (P5-4) |
| Q4 | 0.160 | 0.759 | 4.7x | |
| Q5 | 0.426 | 0.852 | 2.0x | |
| Q6 | 0.179 | 1.130 | 6.3x | same plan; scan/deform/qual (P5-10) |
| Q7 | 0.452 | 3.396 | 7.5x | serial nested loops vs stock's parallel hash joins (P5-12) |
| Q8 | 0.184 | 0.467 | 2.5x | |
| Q9 | 0.774 | error | | `index out of bounds: the len is 17 but the index is 17`; 5.25 s parallel off (6.8x) (P5-4) |
| Q10 | 0.265 | 0.839 | 3.2x | |
| Q11 | 0.103 | 0.223 | 2.2x | |
| Q12 | 0.274 | 1.676 | 6.1x | Sort over Gather vs stock's Gather Merge (P5-12) |
| Q13 | 0.325 | 1.173 | 3.6x | |
| Q14 | 0.177 | 1.217 | 6.9x | same plan (P5-10) |
| Q15 | 0.345 | 2.348 | 6.8x | |
| Q16 | 0.160 | error | | `missing support function 1(1043,1043) in opfamily 1994`; 0.90 s parallel off (5.6x) (P5-4) |
| Q17 | 0.508 | 2.254 | 4.4x | |
| Q18 | 1.216 | 7.672 | 6.3x | no Incremental Sort / Merge Join, different join order (P5-12) |
| Q19 | 0.075 | 0.104 | 1.4x | |
| Q20 | 0.173 | 0.406 | 2.3x | |
| Q21 | 0.284 | 2.814 | 9.9x | different join order (P5-12) |
| Q22 | 0.080 | error | | `index out of bounds: the len is 3 but the index is 3`; 1.01 s parallel off (13x) (P5-4) |
| total (18 that ran) | 6.30 | 31.83 | 5.1x | |

**Load.** Stock: 40 s for the whole load. Ours did not finish: `ALTER TABLE PARTSUPP ADD
FOREIGN KEY (PS_SUPPKEY)` ran its validation query as a nested loop over a materialized
supplier (8e9 comparisons; profile: `ri_triggers::initial_check` → `NestLoop::next`, per-row
`Vec` clones) and was cancelled after 6 minutes, although the same SQL run on its own plans
a Hash Anti Join (P5-5). The remaining FKs were added `NOT VALID` and marked validated in
`pg_constraint` by hand, then the indexes (15 s) and `VACUUM ANALYZE` (2 s). Separately:
`\copy` of orders (1.5M rows) 4.46 s vs stock 3.79 s (1.2x), a unique 2-column btree
build on lineitem 4.82 s vs 2.82 s (1.7x): COPY and index builds are not the load problem.

**Profiles** (`sample`, ours, Q6 and Q1 looped). Q6 (same plan as stock): heap deform 31% of
executor time (all 16 columns deformed, each varlena through `dbenc::from_disk` and a fresh
allocation; stock deforms only up to the last needed column), qual evaluation 25%, a
`Vec<Option<Datum>>` allocated and dropped per row (drop alone 8%), malloc/free ~25% of busy
samples, pread 7% (128MB pool, lineitem ~900MB: stock reads the same). Q1: numeric
arithmetic 30% (`numeric_sub`/`numeric_mul` each ~10%, converting `Num` ↔ var form per
operation), `NumericAggState::accum` 10%, `AggNode::advance` collecting each row's
arguments into a new `Vec` (44% inclusive with evaluation).
