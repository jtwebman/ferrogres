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
