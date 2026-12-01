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
