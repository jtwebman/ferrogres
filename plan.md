# postgres-rs plan

## Goal

Rewrite PostgreSQL in Rust. Almost all of it.

Done means:
- **100% compatible.** Passes all of upstream's tests (`check-world`): 245 regression files, 141 isolation specs, 301 TAP test files.
- **Same on-disk format.** A stock `postgres` 19 server can open our data folder, and we can open its folder.
- **Same speed or faster** on pgbench, TPC-H, and the time it takes to run the test suite.
- **Things C Postgres can't do:** many connections as threads in one process, an embedded library like SQLite, and WASM.

## Scope (Postgres 19.0, lines of C)

| Area | Lines | Notes |
|---|---|---|
| src/backend | 1,186K | The server. Biggest: utils 299K, access 166K, commands 114K, optimizer 99K |
| src/include | 168K | Headers |
| src/pl | 55K | PL/pgSQL and other languages |
| src/common, src/port | 39K | Shared helpers |
| contrib | 121K | Extensions. check-world tests them too |
| src/bin, interfaces, fe_utils | 231K | psql, pg_dump, libpq, and other client tools |
| **Total** | **~1.8M** | |

59K lines of the backend are generated Snowball stemmers. We can translate those with a script.

## Strategy: port in place

We port Postgres one piece at a time, starting with the pieces nothing else depends on. Rust code gets linked into the real C build. **Every commit must still pass all of check-world.** The fish shell used this same method to go from C++ to Rust.

Why not start from a blank page: we would get no test signal until the whole thing ran. Porting in place gives us a passing test suite every day.

The C code also acts as our oracle. For any function we port, we can run the C version and the Rust version on the same inputs and compare the results.

## Phases

0. **Baseline.** Build stock 19.0 with meson. Run check-world. Record pgbench and TPC-H numbers on this Mac (M4 Max). Set up CI.
1. **Rust in the build.** A Rust staticlib linked into `postgres`. Use bindgen for the headers. Build the two bridges described under Hard parts.
2. **Leaves.** src/port, src/common, then the data types in utils/adt (numeric, date and time, text, json). Fuzz each one against the C version.
3. **Middle.** nodes, parser, catalog, commands, then the optimizer and executor.
4. **Storage core.** Buffer manager, heap, btree and the other index types, WAL, transactions and MVCC, then replication.
5. **The top.** postmaster, tcop, libpq server side, PL/pgSQL. At the end of this phase the C backend is gone.
6. **Threads.** Switch from one process per connection to threads. Then build the embedded library mode, then WASM.
7. **Speed.** Profile it and beat the baseline.
8. **Clients and contrib.** psql, pg_dump, libpq, and the contrib extensions.

## Hard parts

- **Error handling.** Postgres uses `longjmp` for errors. If a C error jumps over a Rust stack frame, that Rust code never gets to clean up. So we need two bridges: Rust calling C catches the error and turns it into a Rust error, and C calling Rust catches a Rust panic and turns it into `ereport`. pgrx already solves this, so we can learn from it.
- **Memory contexts.** All C code allocates with `palloc` inside memory contexts. While the code is half C and half Rust, Rust has to use those contexts too.
- **Node structs.** Parse and plan trees are shared C structs. During the port, Rust versions must have the exact same memory layout (`#[repr(C)]`).
- **Globals.** Postgres has thousands of globals. Rust code never adds a new global. Per-connection state lives in a context struct, so the switch to threads in phase 6 is mostly done before we get there.
- **Speed.** Bounds checks and missed inlining can slow down hot loops. We check pgbench on every phase, not just at the end.

## Our own tests (finding bugs in theirs)

- Differential fuzzing: the C and Rust versions of each function get the same inputs.
- SQLancer and sqlsmith to find wrong-answer bugs in queries.
- Crash tests: kill -9 while writing, then recover and check the data.
- Bugs that exist in upstream too get reported to pgsql-bugs.

## Estimate

Porting about 1.45M lines of server code at 500 to 1,000 tested lines per AI hour comes to **1,500 to 3,000 AI hours**. Threads, speed work, and clients add more, for a total of about **2,000 to 4,000 AI hours**. Running agents in parallel cuts the calendar time a lot. The rate is a guess. Phase 2 will give us a real number, and we will update this then.

## Open questions

1. **Strategy?** a) Port in place, all tests green on every commit (recommended) b) Start from a blank page
2. **Tracking upstream?** a) Finish on 19, pull in 19.x bug fixes as we go, move to 20 after (recommended) b) Follow upstream master as it moves
3. **Clients (psql, pg_dump, libpq)?** a) Last, and libpq keeps its C API so existing drivers still work (recommended) b) Leave them in C c) Port them alongside the server
4. **`unsafe` rules?** a) Allowed only in bridge and FFI modules, with a CI check (recommended) b) Allowed anywhere during the port, cleaned up later
5. **Name?** "Postgres" is a trademark of the PostgreSQL community. a) Keep postgres-rs for now and check the trademark policy before any public launch (recommended) b) Choose a new name now
6. **Repo visibility?** It's private right now. a) Stay private until phase 2 works b) Make it public now
