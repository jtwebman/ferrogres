//! Run queries against a folder made by stock 19.0 `initdb` and compare
//! results and errors (code, message, detail, hint, position) with what a
//! stock server on the same folder says, over the wire. Skips (passes with
//! a message) when the stock binaries aren't built: `scripts/build-upstream.sh`,
//! or set `PG_BIN`.

// the server binary's allocator, so plan_timing measures what it runs
#[global_allocator]
static GLOBAL: Counting = Counting;

/// P5-64: built with `PLAN_TIMING_ALLOCS=1` in the environment, plan_timing
/// also prints the allocations of one parse and prepare by call site (the
/// first frame outside std; build with `CARGO_PROFILE_PROFILING_DEBUG=2` for
/// inlined frames), and with `ALLOC_DUMP=<text>` at run time the whole
/// backtrace of sites containing it. Compiled out otherwise.
const COUNT_ALLOCS: bool = option_env!("PLAN_TIMING_ALLOCS").is_some();
static TRACK: AtomicBool = AtomicBool::new(false);
thread_local! {
    static SITES: std::cell::RefCell<HashMap<String, usize>> = Default::default();
    static IN_TRACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Counting;

fn track() {
    if !COUNT_ALLOCS || !TRACK.load(Ordering::Relaxed) || IN_TRACK.get() {
        return;
    }
    IN_TRACK.set(true);
    let bt = format!("{:?}", std::backtrace::Backtrace::force_capture());
    // the first frame past the allocator and std/alloc/core/hashbrown
    let site = bt
        .split("{ fn: \"")
        .skip_while(|f| !f.starts_with("__rustc::"))
        .map(|f| f.trim_start_matches('<'))
        .find(|f| {
            !["alloc::", "core::", "std::", "hashbrown::", "__rustc::"]
                .iter()
                .any(|p| f.starts_with(p))
                && !f.contains("/rustc/")
                && !f.contains("rustlib")
        })
        .map_or("?".to_string(), |f| {
            let name = f.split('"').next().unwrap_or("");
            let line = f
                .split("line: ")
                .nth(1)
                .map_or("", |l| l.split(' ').next().unwrap_or(""));
            let file = f
                .split("file: \"")
                .nth(1)
                .and_then(|l| l.split('"').next())
                .unwrap_or("");
            format!(
                "{name} {}:{line}",
                file.rsplit("crates/").next().unwrap_or("")
            )
        });
    if std::env::var("ALLOC_DUMP").is_ok_and(|d| site.contains(&d)) {
        eprintln!("{bt}");
    }
    SITES.with_borrow_mut(|m| *m.entry(site).or_default() += 1);
    IN_TRACK.set(false);
}

unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
        track();
        unsafe { alloc::Alloc.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
        unsafe { alloc::Alloc.dealloc(p, l) }
    }
    unsafe fn alloc_zeroed(&self, l: std::alloc::Layout) -> *mut u8 {
        track();
        unsafe { alloc::Alloc.alloc_zeroed(l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: std::alloc::Layout, n: usize) -> *mut u8 {
        track();
        unsafe { alloc::Alloc.realloc(p, l, n) }
    }
}

/// Runs `f` once with allocation tracking on; prints the total and the top sites.
fn print_alloc_sites(what: &str, f: &mut dyn FnMut()) {
    if !COUNT_ALLOCS {
        return;
    }
    SITES.with_borrow_mut(|m| m.clear());
    TRACK.store(true, Ordering::Relaxed);
    f();
    TRACK.store(false, Ordering::Relaxed);
    let mut v: Vec<_> = SITES.with_borrow_mut(std::mem::take).into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    eprintln!(
        "  {what}: {} allocations",
        v.iter().map(|x| x.1).sum::<usize>()
    );
    for (site, n) in v.iter() {
        eprintln!("    {n:4} {site}");
    }
}

use catalog::CatalogSnapshot;
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use storage::Cluster;
use wire::{BackendMessage as B, FrontendMessage as F};

/// Each must give the same answer from us and from stock.
const QUERIES: &[&str] = &[
    // Built-in SQL-language functions (P1-22).
    "select 'x' || 1, 2 || 'y', quote_nullable(5), quote_literal(5), quote_nullable(null::int)",
    // constants, operators, output
    "select 1+1",
    "select 2.5::float8 * 2",
    "select 'a' || 'b'",
    "select relname from pg_class where relname like 'pg_am%'",
    "select 'abc'",
    "select null",
    "select null::int4",
    "select 1 as a, 'x' as b, true, false",
    "select 10 / 3, 10 % 3, -5, - (2 + 3)",
    "select 10000000000, -2147483648",
    "select 1::float8 / 3, 0.1::float8 + 0.2::float8, 3.0::float4",
    "select '12'::int4 + 1, int4 '7', '1e3'::float8",
    "select 'x'::char(3), 'abcdef'::varchar(3), 'abc'::name, 'abc'::bpchar",
    "select 1::bool, true::int4, 'yes'::bool, 'abc'::text = 'abc', 'a' < 'b'",
    "select -1::int2, (-32768)::int2, 7::int8 * 3::int2",
    "select int4(12), int8('42'), float8(2), text('x')",
    "select abs(-3), abs(-2.5::float8)",
    "select 1.5, 1.5 + 2, 10.0 / 3, 2.5::int4, 1e400::float8",
    "select 1, 1e400000",
    // CASE, COALESCE, NULLIF, boolean logic, tests
    "select case when 1 = 1 then 'yes' else 'no' end",
    "select case 2 when 1 then 'one' when 2 then 'two' end, case when false then 1 end",
    "select coalesce(null, 2, 3), coalesce(null::text, 'z')",
    "select nullif(1, 1), nullif(1, 2)",
    "select 1 is distinct from null, null is not distinct from null, 1 is distinct from 1",
    "select true and null, false or null, not true, null and false, null or true",
    "select (1 = 1) is true, null::bool is unknown, false is not false",
    "select 1 is null, null is not null",
    "select 3 between 1 and 5, 3 not between 1 and 2, 3 between symmetric 5 and 1",
    "select 1 in (1, 2, 3), 4 in (1, 2, 3), null::int in (1, 2), 1 not in (2, 3), 1 in (null, 1)",
    "select 1 where false",
    "select 1 where 1 = 1",
    // catalog scans
    "select relname from pg_class where relkind = 'r' order by 1",
    "select oid, typname from pg_type where typlen = 4 order by oid limit 5",
    "select * from pg_namespace order by oid",
    "select * from pg_am order by oid",
    "select oid, relname from pg_class where oid < 1260 order by oid desc limit 3 offset 1",
    "select relname from pg_class order by relname desc limit 3",
    "select relname, relnatts from pg_class where relname in ('pg_class', 'pg_type') order by 1",
    "select typname from pg_type where oid in (16, 23, 25) order by 1",
    "select attname, atttypid, attnum from pg_attribute where attrelid = 'pg_namespace'::regclass order by attnum",
    "select 'pg_class'::regclass, 'pg_class'::regclass::oid, 'pg_catalog.pg_type'::regclass",
    "select ctid, xmin, tableoid, cmin from pg_namespace where nspname = 'pg_catalog'",
    "select proname, proargtypes, prorettype from pg_proc where oid = 177",
    "select typname, typinput, typoutput from pg_type where typname = 'bool'",
    "select oprname, oprcode from pg_operator where oid = 551",
    "select relacl from pg_class where relname = 'pg_class'",
    "select relname, relnatts * 2 as twice from pg_class where relname = 'pg_proc'",
    "select relname from pg_class where relnatts > 30 order by relnatts desc, relname",
    "select nspname, oid from pg_namespace order by 2 desc",
    "select relname as n from pg_class where relkind = 'v' order by n limit 4",
    "select relname from pg_class order by relnatts, oid limit 3",
    "select relname, reltuples from pg_class where relname = 'pg_type' and reltuples > 0",
    "select amname from pg_am order by amname nulls first",
    // joins
    "select t.typname, n.nspname from pg_type t join pg_namespace n on t.typnamespace = n.oid where t.typname = 'int4'",
    "select relname from pg_class c, pg_type t where c.reltype = t.oid and t.typname = 'pg_class'",
    "select c.relname, a.attname from pg_class c left join pg_attribute a on a.attrelid = c.oid and a.attnum = 100 where c.relname = 'pg_class'",
    "select n.nspname, c.relname from pg_class c right join pg_namespace n on n.oid = c.relnamespace and c.relname = 'pg_type' order by 1",
    "select * from pg_am a join pg_am b using (oid) order by 1",
    "select * from pg_am natural join pg_am order by 1",
    "select oid, amname from pg_am full join pg_am x using (oid, amname) order by oid",
    "select a.amname, b.amname from pg_am a cross join pg_am b where a.oid = 2 and b.oid < 404 order by 2",
    "select count from (select oid as count from pg_am) s order by 1",
    // VALUES
    "values (1, 'a'), (2, 'b') order by 1 desc",
    "values (1), (null), (3)",
    "select * from (values (1, 'one'), (2, 'two')) as v(n, s) where n > 1",
    "select v.column2 from (values (1, 'one')) v",
    // errors: names
    "select nosuchcol from pg_class",
    "select relnamee from pg_class",
    "select pg_class.relname from pg_class c",
    "select x.relname from pg_class",
    "select oid from pg_class c join pg_type t on c.reltype = t.oid",
    "select 1 from pg_class c join pg_class c on true",
    "select *",
    "select * from nosuch",
    "select * from nosuch.nosuch",
    "select c.nosuch from pg_class c",
    "select nspname from pg_namespace n join pg_class c on n.oid = c.relnamespace where c.relname = 'pg_type' and oid > 0",
    "select a.b.c.d.e from pg_class",
    // errors: operators, functions, types
    "select 1 + 'x'::text",
    "select 'abc'::int4",
    "select int4pl(1)",
    "select relname from pg_class where relname = 1",
    "select 'a' + 'b'",
    "select abs('x')",
    "select nosuchfunc(1)",
    "select length(1)",
    "select 1::nosuchtype",
    "select 'x'::int4(3)",
    "select 'x'::varchar(0)",
    "select 1 + true",
    "select - 'a'::text",
    "select true::text::int4",
    "select pg_catalog.nosuch(1)",
    "select nosuchschema.f(1)",
    "select 1 is true",
    "select 1 and true",
    "select case when 1 then 1 end",
    "select case when true then 1 else 'x' end",
    "select coalesce(1, 'x'::text)",
    "select coalesce(1, true)",
    "select relname from pg_class where relnatts",
    "values (1), (2, 3)",
    "values (1), ('x'::text)",
    // errors: runtime
    "select 2147483647 + 1",
    "select 9223372036854775807 + 1",
    "select 1 / 0",
    "select 1e300::float8 * 1e300::float8",
    "select relname from pg_class where 1 / (relnatts - relnatts) = 1",
    // ORDER BY and LIMIT
    "select 1 order by 2",
    "select 'a' order by 'b'",
    "select relname from pg_class limit -1",
    "select relname from pg_class offset -1",
    "select relname from pg_class limit relnatts",
    "select relname from pg_class limit 'x'",
    "select relname from pg_class order by 1 desc limit null offset 400",
    "select relname, relname from pg_class order by relname limit 1",
    "select relname as x, relnatts as x from pg_class order by x",
    "select 1 order by 1 using <",
    "select 1 order by 1 using =",
    // more resolution and coercion
    "select relname from pg_class where relname::text = 'pg_am'",
    "select typname::text || '!' from pg_type where oid = 16",
    "select 'abc'::varchar = 'abc', 'a'::char = 'a', 'a'::\"char\" = 'a', true = 't'",
    "select 1::int2 + 1, 1.5::float4 + 1, 10::oid, oid::int8 from pg_am order by 4 limit 1",
    "select 'pg_class'::regclass = 1259",
    "select 'abc' = 'abc', null = null",
    "select '  12  '::int4, float8 '1e-400'",
    "select 1::float4 / 3",
    "select x from (select 1 as x) s",
    "select * from (select relname, oid from pg_class where oid = 1259) s",
    "select case when relnatts > 30 then relname end from pg_class where relname = 'pg_class'",
    "select relname from pg_class order by relnatts desc, relname limit 2",
    "select relname from pg_class order by -relnatts, 1 limit 2",
    "select relkind in ('r', 'v') from pg_class where oid = 1259",
    "select x.* from pg_am x where amname = 'heap'",
    "select pg_am.* from pg_am order by oid limit 1",
    "select * from pg_am, pg_am",
    "select * from pg_am a, pg_namespace a",
    "select xmin from pg_am a, pg_am b",
    "values (1), (null), (2) order by 1",
    "values (1), (null), (2) order by 1 desc",
    "values (1), (null), (2) order by 1 nulls first",
    "select amname from pg_am where amname = 'heap' or amname = 'btree' order by amname desc",
    // aggregates (P1-17)
    "select count(*) from pg_class",
    "select count(*), count(relname), count(reltoastrelid) from pg_class",
    "select count(*) from pg_class where false",
    "select count(*)",
    "select count(*) where false",
    "select sum(relnatts), avg(relnatts), min(relnatts), max(relnatts) from pg_class",
    "select sum(relnatts), avg(relnatts), min(relname), max(relname) from pg_class where false",
    "select relkind, count(*) from pg_class group by relkind order by relkind",
    "select relkind, count(*) as n from pg_class group by 1 order by n desc, 1",
    "select relkind, relpersistence, count(*), max(relnatts) from pg_class group by relkind, relpersistence order by 1, 2",
    "select relkind, count(*) from pg_class group by relkind having count(*) > 10 order by 1",
    "select relnatts % 3, count(*) from pg_class group by relnatts % 3 order by 1",
    "select relnatts % 3 + 1, count(*) from pg_class group by relnatts % 3 order by 1",
    "select count(*) from pg_class having count(*) > 1000",
    "select 1 having true",
    "select count(distinct relkind), count(distinct relnamespace) from pg_class",
    "select relkind, count(distinct relnatts) from pg_class group by relkind order by 1",
    "select string_agg(amname, ',' order by amname) from pg_am",
    "select string_agg(amname, ', ' order by amname desc) from pg_am",
    "select string_agg(amname, ',' order by oid) from pg_am where amname > 'z'",
    "select string_agg(distinct relkind::text, '' order by relkind::text) from pg_class",
    "select sum(oid::int8), avg(oid::int8), sum(relpages::int2), avg(relpages::int2) from pg_class",
    "select sum(reltuples), avg(reltuples), max(reltuples) from pg_class where relkind = 'r'",
    "select stddev(relnatts), variance(relnatts), stddev_pop(relnatts), var_pop(relnatts), var_samp(relnatts), stddev_samp(relnatts) from pg_class",
    "select stddev(relnatts::float8), variance(relnatts::float8), stddev_pop(relnatts::float4), var_pop(relnatts::float4) from pg_class",
    "select stddev(oid::int8), variance(relnatts::int2) from pg_class",
    "select stddev(1), variance(1.5), stddev_pop(1)",
    "select bool_and(relhasindex), bool_or(relhasindex), every(relisshared) from pg_class",
    "select relkind, bool_or(relisshared) from pg_class group by relkind order by 1",
    "select min(oid), max(oid), min(nspname), max(nspname) from pg_namespace",
    "select max(relname) from pg_class where relkind = 'r'",
    "select count(*) + 1, sum(relnatts) * 2 from pg_class",
    "select relkind, sum(relnatts) / count(*) from pg_class group by relkind order by 1",
    "select oid, relname from pg_class group by oid order by oid limit 3",
    "select c.oid, c.relname, count(a.attnum) from pg_class c join pg_attribute a on a.attrelid = c.oid where c.relname between 'pg_a' and 'pg_b' group by c.oid order by 2",
    "select n.nspname, count(*) from pg_class c join pg_namespace n on n.oid = c.relnamespace group by n.nspname order by 1",
    "select count(*) from (select relkind from pg_class group by relkind) s",
    "select sum(x) from (values (1), (2), (null)) v(x)",
    "select sum(x), avg(x), count(x), count(*) from (values (null::int), (null)) v(x)",
    "select avg(x), sum(x) from (values (1.5), (2.25), (3)) v(x)",
    "select avg(x) from (values (1::int8), (2), (4)) v(x)",
    "select sum(x) from (values (9223372036854775807), (1)) v(x)",
    "select sum(x) from (values (2147483647), (1)) v(x)",
    "select sum(x), avg(x), max(x) from (values ('1e308'::float8), ('1e308')) v(x)",
    "select max(x), min(x) from (values ('b'), ('a'), (null), ('c')) v(x)",
    "select count(*) from pg_class group by relkind having relkind = 'r'",
    "select 1 from pg_class group by relkind order by 1 limit 1",
    "select relkind from pg_class group by relkind order by count(*) desc, 1",
    "select count(*) from pg_class order by count(*)",
    "select relkind, count(*) from pg_class group by relkind order by relkind using >",
    "select relkind, max(relnatts) from pg_class group by relkind order by max(relnatts) + 1, 1",
    "select relnamespace, relkind, count(*) from pg_class group by relkind, relnamespace order by relkind desc, relnamespace",
    "select * from pg_am group by oid order by oid",
    "select case when count(*) > 0 then 'y' end, coalesce(max(relname), 'none') from pg_class",
    "select a.amname, count(*) from pg_am a left join pg_opclass o on o.opcmethod = a.oid group by a.oid order by 1",
    "select count(*) filter (where relkind = 'r'), sum(relnatts) filter (where relnatts > 20) from pg_class",
    "select relkind, count(*) filter (where relhasindex), max(relname) filter (where false) from pg_class group by relkind order by 1",
    "select string_agg(amname, ',' order by amname) filter (where amtype = 'i') from pg_am",
    // aggregate errors
    "select abs(1) filter (where true)",
    "select count(*) filter (where count(*) > 1) from pg_class",
    "select count(*) filter (where relname) from pg_class",
    "select abs(1) over ()",
    "select abs(1) within group (order by 1)",
    "select count(*) within group (order by 1) from pg_class",
    "select rank() from pg_class",
    "select sum(relnatts) ignore nulls from pg_class",
    "select abs(1) ignore nulls",
    "select * from pg_am group by amname",
    "select a.amname, count(*) from pg_am a, pg_opclass o group by o.opcmethod",
    "select count(distinct xmin) from pg_class",
    "select count(*) from pg_class where count(*) > 1",
    "select relname from pg_class group by relkind",
    "select relname, count(*) from pg_class",
    "select count(*) from pg_class group by count(*)",
    "select count(*) as c from pg_class group by c",
    "select count(*) from pg_class group by 1",
    "select count(*) from pg_class group by 2",
    "select count(*) from pg_class group by 'x'",
    "select sum(sum(relnatts)) from pg_class",
    "select sum(relnatts + count(*)) from pg_class",
    "select count() from pg_class",
    "select sum(*) from pg_class",
    "select sum(relname) from pg_class",
    "select abs(*) from pg_class",
    "select abs(distinct relnatts) from pg_class",
    "select abs(relnatts order by relnatts) from pg_class",
    "select percentile_cont(0.5) from pg_class",
    "select percentile_cont(0.5) within group (order by relnatts) from pg_class",
    "select count(*) from pg_class group by rollup(relkind)",
    "select relkind from pg_class group by relkind having relnatts > 1",
    "select relkind from pg_class group by relkind order by relnatts",
    "select count(*) from pg_class limit count(*)",
    "select 1 from pg_class c join pg_am a on count(*) > 0",
    "values (count(*))",
    "select string_agg(distinct amname, ',' order by oid) from pg_am",
    "select relkind, count(*) from pg_class group by relkind order by count(*), relnamespace",
    "select relkind || relname from pg_class group by relkind",
    // INSERT errors that stock raises before touching anything
    "insert into nosuch values (1)",
    "insert into pg_am (nosuchcol) values (1)",
    "insert into pg_am (amname) values (1, 2)",
    "insert into pg_am (amname, amtype) values ('x')",
    "insert into pg_am (amtype) values (1.5::float8)",
    "insert into pg_am (amname, amname) values ('a', 'b')",
    "insert into pg_am (amname, amtype) values ('a', 'i'), ('b')",
    "insert into pg_am (amtype) values ('a'), (1.5::float8)",
    "insert into pg_am (amname) select 1, 2",
    // set-returning functions in FROM (P1-33)
    "select * from generate_series(1, 3)",
    "select * from generate_series(1, 10, 3) g",
    "select g from generate_series(5, 1, -2) g",
    "select x from generate_series(1, 3) as g(x)",
    "select * from generate_series(1, 3) with ordinality",
    "select * from generate_series(1, 3) with ordinality as t(a, n)",
    "select * from generate_series(1::int8, 3::int8)",
    "select * from generate_series(9223372036854775806, 9223372036854775807)",
    "select * from generate_series(2147483646, 2147483647)",
    "select * from generate_series(-2147483647, -2147483648, -1)",
    "select * from generate_series(1.5, 3.5)",
    "select * from generate_series(0.1, 0.35, 0.1)",
    "select * from generate_series(1, 3, 0)",
    "select * from generate_series(1, 'NaN'::numeric)",
    "select * from generate_series(1, null)",
    "select * from generate_series(3, 1)",
    "select * from rows from (generate_series(1, 2), generate_series(1, 4)) with ordinality",
    "select * from rows from (generate_series(1, 2), generate_series(10, 11)) as r(a, b)",
    "select * from generate_series(1, 2) a, generate_series(1, 2) b order by 1, 2",
    "select a, b from generate_series(1, 3) a, generate_series(1, a) b",
    "select count(*), sum(g) from generate_series(1, 1000) g",
    "select g % 3, count(*) from generate_series(1, 10) g group by 1 order by 1",
    "select * from abs(-3)",
    "select * from abs(-3) as x",
    "select * from abs(-3) as x(y)",
    "select * from generate_series(1, 2) as g(a, b)",
    "select * from generate_series(1, generate_series(1, 2))",
    "select * from abs(generate_series(1, 2))",
    "select * from string_to_table('a,b,,c', ',')",
    "select * from string_to_table('a,b,,c', ',', '')",
    "select * from string_to_table('abc', null)",
    "select * from string_to_table('abc', '')",
    "select * from string_to_table('', ',')",
    "select * from string_to_table(null, ',')",
    "select * from count(*)",
    "select * from generate_series(1, 2) g where g > 1",
    "select relname from pg_class c, generate_series(1, 2) g where c.oid = 1259 order by g",
    "select * from pg_input_error_info('42', 'int4')",
    "select * from pg_input_error_info('x', 'int4')",
    "select * from pg_input_error_info('99999999999', 'int4')",
    "select message, sql_error_code from pg_input_error_info('1e400', 'float8')",
    "select * from pg_input_error_info('abcd', 'varchar(3)')",
    "select * from pg_input_error_info('x', 'nosuchtype')",
    "select * from pg_input_error_info('x', '')",
    "select * from pg_input_error_info('x', 'int4 int4')",
    // set-returning functions in the target list
    "select generate_series(1, 3)",
    "select generate_series(1, 3) as g, 'x'",
    "select generate_series(1, 3), generate_series(1, 2)",
    "select generate_series(1, 2), generate_series(1, 0)",
    "select generate_series(1, 0)",
    "select generate_series(1, 3) + 1",
    "select generate_series(1, generate_series(1, 3))",
    "select generate_series(1, generate_series(1, 3)), generate_series(1, 2)",
    "select generate_series(1, 3) order by 1 desc",
    "select generate_series(1, 5) limit 2",
    "select generate_series(1, null::int)",
    "select g, generate_series(1, g) from generate_series(1, 3) g",
    "select relname, generate_series(1, 2) from pg_class where oid = 1259",
    "select count(*), generate_series(1, 2) from pg_class",
    "select generate_series(1, count(*)::int) from pg_am",
    "select generate_series(1, 3) where false",
    "select * from (select generate_series(1, 3) as x) s where x > 1",
    "select string_to_table('a b', ' ')",
    // misplaced set-returning functions
    "select 1 where generate_series(1, 2) > 1",
    "select count(generate_series(1, 2))",
    "select case when true then generate_series(1, 2) end",
    "select coalesce(generate_series(1, 2), 0)",
    "select 1 from pg_am a join pg_am b on generate_series(1, 2) = 1",
    "select 1 limit generate_series(1, 2)",
    "select 1 from pg_am having generate_series(1, 2) > 1",
    "values (generate_series(1, 2))",
    // NULL-aware and variadic functions
    "select concat('a', 1, null, true, 2.5), concat(null), concat_ws('-', 'a', null, 1), concat_ws(null, 'a')",
    "select num_nulls(1, null, 'a', null), num_nonnulls(1, null, 'a'), num_nulls()",
    "select quote_nullable(null), quote_nullable('it''s')",
    "select scale(1.250), scale('NaN'::numeric), min_scale(1.250), min_scale('Infinity'::numeric)",
    "select format('%s and %s', 'a', 1), format('%I %L', 'Foo', null), format(null), format('x')",
    "select format('%*s|', 5, 'ab'), format('%-5s|', 'ab'), format('%2$s %1$s', 'a', 'b')",
    "select format('%s')",
    "select format('%z', 1)",
    "select pg_typeof(1), pg_typeof('a'::text), pg_typeof(null), pg_typeof(1.5)",
    "select similar_escape('a%b', null), similar_escape(null, '#'), similar_escape('a#%b', '#')",
    "select concat(variadic 1)",
    "select format('%s', variadic 1)",
    "select greatest(1, 3, 2), least(1, 3, 2), greatest(null, 2), least(null::int, null), greatest('a', 'b'), least(1.5, 2)",
    "select greatest(1, 'x')",
    "select greatest(relnatts, 30) from pg_class where oid = 1259",
    // session and catalog functions
    "select current_database(), current_schema(), current_schemas(true), current_schemas(false)",
    "select current_user, session_user, current_role, user, current_catalog, current_schema",
    "select current_setting('search_path'), current_setting('nosuch.x', true), current_setting('extra_float_digits')",
    "select current_setting('nosuch')",
    "select current_setting('nosuch.x')",
    "select set_config('extra_float_digits', '2', false), current_setting('extra_float_digits')",
    "select set_config('nosuch', 'x', false)",
    "select set_config(null, 'x', false)",
    "select set_config('my.var', 'v', false), current_setting('my.var')",
    "select pg_input_is_valid('42', 'int4'), pg_input_is_valid('x', 'integer'), pg_input_is_valid('1e400', 'float8'), pg_input_is_valid('abc', 'varchar(2)')",
    "select pg_input_is_valid('1', 'nosuch')",
    "select setseed(0.5), random(), random(), random(1, 6), random(-5::int8, 5)",
    "select setseed(2)",
    "select random(2, 1)",
    "select setseed(0.5), random(-1e30, 1e30), random(-0.4, 0.4), random(0, 1 - 1e-30), random(3.14, 3.14), random(1.5, 99)",
    "select random(-2.0, -3.0)",
    "select random('NaN'::numeric, 10), random(0, 'Inf'::numeric)",
    "select random(0, 'Inf'::numeric)",
    "select setseed(0.1), random_normal(), random_normal(10, 0)",
    "select pg_backend_pid() > 0",
    "select pg_get_userbyid(10), pg_get_userbyid(1)",
    "select version() like 'PostgreSQL 19.0 on %'",
    // arrays (P1-20)
    "select '{1,2,3}'::int[], '{1,NULL,3}'::int4[], '{}'::text[], '[0:1]={a,b}'::text[]",
    "select '{\"a b\", \"c\\\"d\", null, \"NULL\"}'::text[], '{{1.5,2},{3,4}}'::numeric[]",
    "select '{1,2'::int[]",
    "select '[1:]={1}'::int[]",
    "select '{{1},{{2}}}'::text[]",
    "select '{1,zed}'::int[]",
    "select array[1,2], array[[1,2],[3,4]], array['a', null], array[1, 2.5]",
    "select array[]",
    "select array[1, 'x']",
    "select ('{1,2,3}'::int[])[2], ('{1,2,3,4}'::int[])[2:3], ('{{1,2},{3,4}}'::int[])[2][:1]",
    "select ('{1,2,3}'::int[])['x']",
    "select (1)[1]",
    "select array[1,2,3]::text[]::float8[], array['abcd']::varchar(2)[], null::int[]::text[]",
    "select array['1','x']::int[]",
    "select 2 = any('{1,2}'), 3 = all(array[3,3]), null::int = any('{}'), 1 = any('{2,null}')",
    "select 1 * any('{1}')",
    "select 1 = any(1)",
    "select '{1,2}'::int[] < '{1,3}', array[1] = array[1], '{1,2}'::int[] @> '{2}', '{1}'::int[] && '{2}'",
    "select array[1] || 2, 0 || array[1], array[1] || array[[2]], array[1.5] || array[2]",
    "select array_length(array[[1,2]], 2), array_dims('[2:3]={1,2}'::int[]), cardinality(array[[1],[2]])",
    "select array_position(array['a','b'], 'b'), array_positions(array[1,2,1], 1), array_remove(array[1,2,1], 1)",
    "select array_to_string(array[1,null,3], ',', '*'), string_to_array('a,b,,c', ',', '')",
    "select array_fill(0, array[2,2], array[0,0]), trim_array(array[1,2,3], 1), array_sort(array[3,1,2])",
    "select array_fill(0, array[[1]])",
    "select unnest(array[1,2,3]), unnest(array['a'])",
    "select * from unnest(array[1,2], array['x','y','z']) with ordinality as u(a, b, n)",
    "select array_agg(oid order by oid) from pg_am",
    "select array_agg(array[oid, oid]) from pg_am where oid < 3",
    "select relname, relacl[1] from pg_class where relname = 'pg_class'",
    "select proname, proargtypes[0], array_length(proargtypes, 1) from pg_proc where oid = 177",
    "select concat(variadic array[1, null, 2]), format('%s-%s', variadic array['a', 'b'])",
    "select array_append(array[1], 'x')",
    // DISTINCT (P1-18)
    "select distinct relkind from pg_class order by 1",
    "select distinct relkind, relnatts > 10 from pg_class order by 1, 2",
    "select distinct on (relkind) relkind, relname from pg_class order by relkind, relname",
    "select distinct on (relkind) relkind, relname from pg_class order by relkind, relname desc",
    "select distinct on (relkind, relnatts) relkind, relnatts from pg_class order by relkind, relnatts limit 5",
    "select distinct on (relnatts) relname from pg_class order by relkind",
    "select distinct on (relkind) relname from pg_class order by relname, relkind",
    "select distinct relname from pg_class order by relnatts",
    "select distinct on (1) relkind from pg_class order by 1",
    "select distinct on (3) relkind from pg_class",
    "select distinct * from (values (1), (1), (null), (null), (2)) v order by 1",
    "select count(*) from (select distinct relkind, relnatts from pg_class) s",
    // set operations
    "select 1 union select 2 order by 1",
    "select 1 union all select 1 union all select 2 order by 1",
    "select 1 as a union select 1",
    "select relkind from pg_class union select 'z' order by 1",
    "select 1 union select 'a'",
    "select 1 union select true",
    "select 1, 2 union select 3",
    "select 1.5 union select 2 order by 1",
    "select 'a'::varchar(3) union select 'bb'::varchar(3) order by 1",
    "select 'a'::varchar(3) union select 'bb'::varchar(5) order by 1",
    "select 'a' union select 'b' order by 1",
    "select null union select null",
    "select x from (values (1), (2), (2), (3), (null), (null)) v(x) intersect select x from (values (2), (2), (3), (null), (4)) w(x) order by 1",
    "select x from (values (1), (2), (2), (2), (null), (null)) v(x) intersect all select x from (values (2), (2), (3), (null)) w(x) order by 1",
    "select x from (values (1), (2), (2), (3), (null)) v(x) except select x from (values (2), (null)) w(x) order by 1",
    "select x from (values (1), (2), (2), (2), (3), (null), (null)) v(x) except all select x from (values (2), (3), (null)) w(x) order by 1",
    "(select 1 union select 2) except select 1",
    "select 1 union (select 2 order by 1 limit 1) order by 1 desc",
    "select 3 union all select 1 union select 2 order by 1",
    "select relname from pg_class where relname like 'pg_am%' union select relname from pg_class where relname like 'pg_amop%' order by relname",
    "select 1 as x union select 2 order by x + 1",
    "select 1 as x union select 2 order by y",
    "select 1 as x union select 2 order by 1 desc limit 1",
    "select 1 intersect select 1, 2",
    "select oid, amname from pg_am union all select oid, amname from pg_am order by 2 desc, 1",
    // sublinks
    "select (select 1), (select relname from pg_class where oid = 1259)",
    "select (select relname from pg_class)",
    "select (select 1, 2)",
    "select (select 1 where false)",
    "select exists (select 1), exists (select 1 where false), not exists (select 1)",
    "select 1 in (select 1), 1 in (select 2), null::int in (select 1), 1 in (select null::int), 1 not in (select null::int), 1 not in (select 2 where false)",
    "select 2 = any (select generate_series(1,3)), 2 = all (select generate_series(1,3)), 4 > all (select generate_series(1,3)), null::int = all (select 1 where false), 1 = any (select null::int union all select 1)",
    "select array(select oid from pg_am order by oid), array(select 1 where false)",
    "select array(select array[1,2] union all select array[3,4])",
    "select array(select array[1,2] union all select array[3])",
    "select relname from pg_class c where exists (select 1 from pg_attribute a where a.attrelid = c.oid and a.attname = 'amname') order by 1",
    "select relname, (select count(*) from pg_attribute a where a.attrelid = c.oid) from pg_class c where relname like 'pg_am%' order by 1",
    "select relname from pg_class where oid in (select attrelid from pg_attribute where attname = 'oprname') order by 1",
    "select count(*) from pg_class where oid not in (select attrelid from pg_attribute)",
    "select (1, 2) = (select 1, 2), (1, 3) <> (select 1, 2), (1, 2) = (select 1, null::int)",
    "select (1, 2) in (select 1, 2), (1, null) in (select 1, 2), (3, 4) not in (select 1, 2)",
    "select 1 in (select 1, 2)",
    "select (1, 2) in (select 1)",
    "select relkind, (select max(relnatts) from pg_class d where d.relkind = c.relkind) from pg_class c group by relkind order by 1",
    "select relkind from pg_class c group by relkind having (select count(*) from pg_class d where d.relkind = c.relkind) > 10 order by 1",
    "select (select relname) from pg_class where relname = 'pg_am'",
    "select relkind, (select relname) from pg_class group by relkind",
    "select (select max(relnatts)) from pg_class",
    "select (select max(relnatts) + count(*) from pg_am) from pg_class",
    "select relname from pg_class where (select max(relnatts)) > 0",
    "select relname from pg_class c where relnatts = (select max(relnatts) from pg_class where relkind = c.relkind) order by 1 limit 5",
    "select amname from pg_am where oid = (select 2)",
    "select (select (select 1))",
    "select relname from pg_class c where relname like 'pg_a%' and exists (select 1 from pg_am where exists (select 1 from pg_attribute where attrelid = c.oid and attnum = 20)) order by 1",
    "select x, (select x + y from (values (10)) v(y)) from (values (1), (2)) u(x) order by 1",
    "select (select x from (select u.x) s) from (values (1), (2)) u(x) order by 1",
    "select 1 where 2 > all (select 1 union select null)",
    "select (select 1 from pg_am limit (select 1))",
    "select (select nosuch)",
    // LATERAL
    "select x, y from (values (1), (2)) u(x), lateral (select x * 10 as y) s order by 1",
    "select x, y from (values (1), (2)) u(x) left join lateral (select x * 10 as y where x > 1) s on true order by 1",
    "select * from (values (1)) u(x), (select x) s",
    "select * from (values (1)) u(x) full join lateral (select x) s on true",
    // WITH
    "with t as (select 1 as a) select * from t",
    "with t(a, b) as (select 1, 2) select b, a from t",
    "with t as (select relname from pg_class where relname like 'pg_am%') select * from t order by 1",
    "with t as materialized (select random() as r) select (select r from t) = (select r from t)",
    "with t as (select 1 as a), u as (select a + 1 as b from t) select * from t, u",
    "with t as (select 1), t as (select 2) select 1",
    "with recursive t(n) as (select 1 union all select n + 1 from t where n < 5) select * from t",
    "with recursive t(n) as (select 1 union select n % 3 + 1 from t) select * from t order by 1",
    "with recursive t(n) as (select 1 union all select n + 1 from t) select * from t limit 5",
    "with recursive t(n) as (select 1::int union all select n::bigint from t) select 1",
    "with recursive t(n) as (select n from t union all select 1) select 1",
    "with recursive t(n) as (select 1 union all select t.n + 1 from t, t t2) select 1",
    "with recursive t(n) as (select 1 union all select (select n from t)) select 1",
    "with recursive t(n) as (select 1 intersect select n from t) select 1",
    "with recursive t(n) as (select 1 union all select n from t order by 1) select 1",
    "with t as (select * from u), u as (select 1) select 1",
    "with t(a, b) as (select 1) select 1",
    "with recursive a as (select 1 as x union all select x from b), b as (select x from a) select 1",
    "with recursive t(n, s) as (select 1, 'a'::text union all select n + 1, s || 'a' from t where n < 3) select * from t",
    "with recursive t(n) as (select 'a' union all select n || 'b' from t where length(n) < 3) select * from t",
    "with t as (select 1 as a) select (select a from t), (select count(*) from t t2)",
    "select (with t as (select x) select * from t) from (values (1), (2)) u(x) order by 1",
    // window functions
    "select count(*) over () from pg_am",
    "select amname, row_number() over (order by amname), rank() over (order by amtype), dense_rank() over (order by amtype) from pg_am order by amname",
    "select amtype, amname, count(*) over (partition by amtype), first_value(amname) over (partition by amtype order by amname) from pg_am order by 1, 2",
    "select oid, lag(oid) over w, lead(oid, 2, 0::oid) over w, sum(oid::int8) over w from pg_am window w as (order by oid) order by oid",
    "select x, sum(x) over (order by x rows between 1 preceding and 1 following), avg(x) over (order by x range between 2 preceding and current row) from generate_series(1, 6) x order by x",
    "select x, count(*) over (order by x / 3 groups between 1 preceding and current row exclude group) from generate_series(1, 9) x order by x",
    "select x, ntile(3) over (order by x), percent_rank() over (order by x / 2), cume_dist() over (order by x / 2) from generate_series(1, 7) x order by x",
    "select x, nth_value(x, 2) over (order by x rows between unbounded preceding and unbounded following), last_value(x) over (order by x) from generate_series(1, 4) x order by x",
    "select x, lag(nullif(x, 2)) ignore nulls over (order by x), first_value(nullif(x, 1)) ignore nulls over (order by x) from generate_series(1, 4) x order by x",
    "select relkind, count(*), rank() over (order by count(*) desc, relkind) from pg_class group by relkind order by relkind",
    "select row_number() over (), rank() over ()",
    "select row_number() from pg_am",
    "select amname from pg_am where row_number() over () > 1",
    "select sum(row_number() over ()) from pg_am",
    "select row_number() over (order by rank() over ()) from pg_am",
    "select count(*) over w from pg_am window w as (order by oid), w as (order by oid)",
    "select count(*) over (w order by oid) from pg_am window w as (order by amname)",
    "select count(*) over (w) from pg_am window w as (rows unbounded preceding)",
    "select count(*) over (order by oid range between 1 preceding and current row) from pg_am",
    "select x, count(*) over (order by x range between 1 preceding and current row) from generate_series(1, 3) x order by x",
    "select count(*) over (order by amname, oid range between 1 preceding and current row) from pg_am",
    "select count(*) over (rows between -1 preceding and current row) from pg_am",
    "select ntile(0) over () from pg_am",
    "select rank() ignore nulls over () from pg_am",
    "select sum(oid::int) ignore nulls over () from pg_am",
    // sort tie order (P1-48): equal keys come out in stock's order
    "select * from sort_t order by a",
    "select * from sort_t order by a desc",
    "select * from sort_t order by a nulls first",
    "select * from sort_t order by a desc nulls last",
    "select * from sort_t order by b",
    "select * from sort_t order by b desc",
    "select * from sort_t order by c",
    "select * from sort_t order by c desc nulls last",
    "select * from sort_t order by d",
    "select * from sort_t order by e",
    "select * from sort_t order by e desc",
    "select * from sort_t order by f",
    "select * from sort_t order by g",
    "select * from sort_t order by h desc",
    "select * from sort_t order by i",
    "select * from sort_t order by j",
    "select * from sort_t order by k",
    "select * from sort_t order by a, c",
    "select * from sort_t order by g, b desc",
    "select * from sort_t order by c, a nulls first",
    "select * from sort_t order by d, e",
    "select * from sort_t where id < 6 order by a",
    "select * from sort_t where id < 30 order by a",
    "select * from sort_t where id < 39 order by c",
    "select * from sort_t where id < 41 order by c",
    "select * from sort_t where id < 300 order by b",
    "select * from sort_t where id <= 7 order by b",
    "select * from sort_t where id <= 8 order by c",
    "select * from sort_t where id <= 40 order by e",
    "select * from sort_t where id <= 41 order by a desc",
    "select * from sort_t where id <= 100 order by d desc",
    "select * from sort_t where id <= 777 order by k desc, j",
    // not yet: grouped aggregates with ORDER BY, which stock presorts
    // (`adjust_group_pathkeys_for_groupagg`: one Sort on group keys + agg
    // order, aggpresorted) while we sort per group
    "select * from sort_t order by b limit 100 offset 50",
    "select * from sort_t order by f desc, g limit 333",
    "select * from (select * from sort_t order by e limit 20) s order by d",
    "select * from sort_t order by a limit 5",
    "select * from sort_t order by a limit 1",
    "select * from sort_t order by a limit 10 offset 7",
    "select * from sort_t order by c limit 30",
    "select * from sort_t order by d limit 3",
    "select * from sort_t order by a, b limit 999",
    "select * from sort_t order by a limit 1000",
    "select * from sort_t order by c limit 600",
    "select * from (select * from sort_t order by b) s limit 4",
    "select * from sort_t where id < 30 order by a limit 5",
    "select distinct on (a) a, id from sort_t order by a",
    "select distinct on (c) c, id from sort_t order by c",
    "select a, string_agg(id::text, ',') from sort_t group by a order by a",
    "select c, string_agg(id::text, ',') from sort_t group by c order by c",
    "select id, a, row_number() over (order by a) from sort_t",
    "select id, c, row_number() over (partition by g order by c) from sort_t",
    "select string_agg(id::text, ',' order by a) from sort_t",
    "select string_agg(id::text, ',' order by c) from sort_t",
    "select * from sort_p order by c",
    "select * from sort_p order by c limit 7",
    "select * from sort_m order by c",
    "select * from sort_m order by c desc",
    "select * from sort_l order by c",
    "select * from sort_b order by c",
    "select * from sort_b order by c desc",
    // P1-39: named and mixed notation
    "select make_interval(days => 3)",
    "select make_interval(days := 3, hours => 2)",
    "select make_interval(secs => 1.5, years => 1)",
    "select make_interval(1, 2, mins => 7)",
    "select make_date(day => 5, year => 2020, month => 2)",
    "select make_date(2020, day => 9, month => 3)",
    "select make_time(sec => 1.25, hour => 4, min => 30)",
    "select make_timestamp(2020, 1, 2, hour => 3, sec => 4.5, min => 5)",
    "select make_date(year => '2021', month => '7', day => 1)",
    "select * from make_interval(hours => 2)",
    "select * from make_date(month => 1, day => 2, year => 3) as d",
    "select nf(5), nf(b => 1, a => 5), nf(a => 5), nf(5, b => 2)",
    "select md(), md(d => 5), md(m => 3, y => 2020), md(2021, d => 9), md(y => 1999)",
    "select nvar(x => 1, variadic arr => array[2, 3])",
    "select nvar(1, variadic arr => array[2])",
    "select nvar(1, 2, 3), nvar(x => 0, variadic arr => array[]::int4[])",
    "select nvar(variadic arr => array[4], x => 0)",
    "select relname from pg_class where relname = md(y => 2000)::text",
    "select make_interval(days => 3, days => 4)",
    "select make_interval(days => 3, 4)",
    "select make_interval(days => 3, 4 + 1)",
    "select make_interval(nosuch => 1)",
    "select make_date(2020, year => 2021, day => 1)",
    "select make_date(year => 2020, month => 1)",
    "select make_date(year => 'x'::text, month => 1, day => 1)",
    "select nf(b => 1)",
    "select nf(5, a => 1)",
    "select nvar(x => 1, arr => array[2, 3])",
    "select nvar(arr => array[1], variadic x => 1)",
    "select nout(b => 1, a => 2)",
    "select nout(b => 1, a => 2, c => 3)",
    "select nagg(a => 1)",
    "select count(x => 1)",
    "select nproc(a => 1)",
    "select amb(a => 1)",
    "select amb(1)",
    "select nosuch(a => 1)",
    "select pg_catalog.nosuch(1, b => 2)",
    "select row_number(a => 1) over ()",
    "select int4(x => 1)",
    "select abs(x => 1)",
];

/// Run on stock before the queries; we then read the same pages, so the
/// sort input (heap order) is the same.
const SETUP: &[&str] = &[
    // keep stock's sorts in memory and grouping sorted, like ours
    "set work_mem = '64MB'",
    "set enable_hashagg = off",
    // P1-48: many ties of every leading-key kind (radix: int4/date,
    // int8/timestamp, abbreviated text/varchar/bpchar/bytea; quicksort:
    // numeric/float8/bool), with NULLs
    "create table sort_t (id int4, a int4, b int8, c text, d numeric, e float8, f date, g bool, \
     h timestamp, i bytea, j varchar, k char(3))",
    "insert into sort_t select i, case when i % 13 = 0 then null else (i * 37) % 11 end, \
     (i * 7) % 5 - 2, case when i % 17 = 0 then null else 'x' || ((i * 13) % 7) end, \
     ((i * 17) % 9) / 4.0, case when i % 50 = 0 then 'NaN' else ((i * 3) % 6) / 2.0 end, \
     date '2020-01-01' + (i * 11) % 8, i % 3 = 0, \
     timestamp '2020-01-01' + ((i * 5) % 6) * interval '1 hour', \
     ('\\x0' || ((i * 7) % 4))::bytea, 'v' || ((i * 3) % 5), ((i * 19) % 4)::text \
     from generate_series(1, 2000) i",
    // text whose abbreviated keys are all equal: abbreviation aborts at 160 rows
    "create table sort_p (id int4, c text)",
    "insert into sort_p select i, 'same-prefix-' || (i % 300) from generate_series(1, 1000) i",
    // distinct prefixes: abbreviation kept, radix sort on the abbreviated keys
    "create table sort_m (id int4, c text)",
    "insert into sort_m select i, md5((i % 50)::text) from generate_series(1, 1000) i",
    // abbreviation aborts late (HyperLogLog check at 5120 rows); 1000 tied pairs
    "create table sort_l (id int4, c text)",
    "insert into sort_l select i, lpad((i % 1000)::text, 4, '0') || 'tail' || (i % 11) \
     from generate_series(1, 12000) i",
    // abbreviated/full cardinality right at the 0.2 abort ratio at 5120 rows
    "create table sort_b (id int4, c text)",
    "insert into sort_b select i, lpad((i % 1000)::text, 4, '0') || 'tail' || (i % 5) \
     from generate_series(1, 6000) i",
    // P1-39: functions with named parameters
    "create function nf(a int4, b int4 default 10) returns int4 language internal \
     immutable strict as 'int4mi'",
    "create function md(y int4 default 2000, m int4 default 1, d int4 default 1) returns date \
     language internal immutable strict as 'make_date'",
    "create function nvar(x int4, variadic arr int4[]) returns int4[] language internal \
     immutable as 'array_prepend'",
    "create function nout(a int4, out b int4, inout c int4) language internal \
     immutable strict as 'int4pl'",
    "create aggregate nagg(a int4) (sfunc = int4pl, stype = int4)",
    // P5-36: pgbench_accounts-like table for plan_timing
    "create table bench_a (aid int4 not null, bid int4, abalance int4, filler char(84))",
    "insert into bench_a select i, 1, 0, '' from generate_series(1, 10000) i",
    "alter table bench_a add primary key (aid)",
    "vacuum analyze bench_a",
    "create table bench_t (tid int4 not null, bid int4, tbalance int4, filler char(84))",
    "insert into bench_t select i, 1, 0 from generate_series(1, 10) i",
    "alter table bench_t add primary key (tid)",
    "create table bench_b (bid int4 not null, bbalance int4, filler char(88))",
    "insert into bench_b values (1, 0)",
    "alter table bench_b add primary key (bid)",
    "create table bench_h (tid int4, bid int4, aid int4, delta int4, mtime timestamp, \
     filler char(22))",
    "vacuum analyze bench_t, bench_b, bench_h",
    "create procedure nproc(a int4) language internal as 'int4pl'",
    "create function amb(a int4, b text default 'x') returns int4 language internal as 'int4pl'",
    "create function amb(a int4, c int4 default 1) returns int4 language internal as 'int4pl'",
];

/// Known differences, each a gap with a backlog item. They must still
/// differ, so this list gets pruned as gaps close.
const GAPS: &[&str] = &[];

fn bin_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PG_BIN") {
        return Some(p.into());
    }
    let here = env!("CARGO_MANIFEST_DIR");
    let out = Command::new("git")
        .args(["-C", here, "rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let bin = Path::new(here)
        .join(common)
        .parent()?
        .join("build/pg-install/bin");
    bin.join("initdb").exists().then_some(bin)
}

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "{cmd:?} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// An error's comparable fields: code, message, detail, hint, position.
fn error_text(fields: &[(u8, Vec<u8>)]) -> String {
    let mut s = String::from("ERROR");
    for k in *b"CMDHP" {
        if let Some((_, v)) = fields.iter().find(|(f, _)| *f == k) {
            s += &format!("\n  {}: {}", k as char, String::from_utf8_lossy(v));
        }
    }
    s
}

/// A minimal protocol client: simple-query answers rendered as text.
struct Client {
    r: BufReader<TcpStream>,
    w: TcpStream,
}

impl Client {
    fn connect(port: u16) -> Client {
        let w = TcpStream::connect(("127.0.0.1", port)).expect("connect to stock");
        let r = BufReader::new(w.try_clone().unwrap());
        let mut c = Client { r, w };
        let startup = wire::Startup::Message {
            version: wire::PROTOCOL_3_0,
            params: vec![
                (b"user".to_vec(), b"postgres".to_vec()),
                (b"database".to_vec(), b"postgres".to_vec()),
            ],
        };
        startup.write(&mut c.w).unwrap();
        loop {
            match wire::read_backend(&mut c.r).unwrap() {
                B::ReadyForQuery(_) => break,
                B::ErrorResponse(f) => panic!("startup failed: {}", error_text(&f)),
                _ => {}
            }
        }
        c
    }

    fn query(&mut self, sql: &str) -> String {
        F::Query(sql.as_bytes().to_vec())
            .write(&mut self.w)
            .unwrap();
        self.w.flush().unwrap();
        let mut out = String::new();
        let mut err = None;
        loop {
            match wire::read_backend(&mut self.r).unwrap() {
                B::RowDescription(f) => {
                    let cols: Vec<Column> = f
                        .iter()
                        .map(|f| Column {
                            name: String::from_utf8_lossy(&f.name).into(),
                            table_oid: f.table_oid,
                            column: f.column,
                            type_oid: f.type_oid,
                            type_size: f.type_size,
                            type_modifier: f.type_modifier,
                        })
                        .collect();
                    out += &columns_text(&cols);
                }
                B::DataRow(vals) => {
                    let v: Vec<Option<String>> = vals
                        .into_iter()
                        .map(|v| v.map(|b| String::from_utf8(b).unwrap()))
                        .collect();
                    out += &row_text(&v);
                }
                B::CommandComplete(tag) => out += &format!("{}\n", String::from_utf8_lossy(&tag)),
                B::ErrorResponse(f) => err = Some(error_text(&f)),
                B::ReadyForQuery(_) => break,
                _ => {}
            }
        }
        err.unwrap_or(out)
    }
}

use query::Column;

fn columns_text(cols: &[Column]) -> String {
    let c: Vec<String> = cols
        .iter()
        .map(|c| {
            format!(
                "{} (type {} mod {} len {} from {}.{})",
                c.name, c.type_oid, c.type_modifier, c.type_size, c.table_oid, c.column
            )
        })
        .collect();
    format!("{}\n", c.join(" | "))
}

fn row_text(v: &[Option<String>]) -> String {
    let v: Vec<&str> = v.iter().map(|v| v.as_deref().unwrap_or("<NULL>")).collect();
    format!("  {}\n", v.join(" | "))
}

struct Stock {
    dir: PathBuf,
    answers: HashMap<String, String>,
}

struct StopServer<'a>(&'a Path, &'a Path);
impl Drop for StopServer<'_> {
    fn drop(&mut self) {
        let _ = Command::new(self.0.join("pg_ctl"))
            .args(["stop", "-w", "-m", "fast", "-D"])
            .arg(self.1)
            .output();
    }
}

/// One stock-initdb folder per test process; stock's answers to every
/// query, then the server is stopped so we can read the folder.
fn stock() -> Option<&'static Stock> {
    static S: OnceLock<Option<Stock>> = OnceLock::new();
    S.get_or_init(|| {
        let Some(bin) = bin_dir() else {
            eprintln!(
                "skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)"
            );
            return None;
        };
        let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("query-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = tmp.join(format!("query-stock-{}", std::process::id()));
        run(Command::new(bin.join("initdb"))
            .args(["-U", "postgres", "--auth=trust", "--no-sync", "--locale=C"])
            .args(["-E", "UTF8", "--no-instructions", "-D"])
            .arg(&dir));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        run(Command::new(bin.join("pg_ctl"))
            .args(["start", "-w", "-l"])
            .arg(dir.join("server.log"))
            .arg("-o")
            .arg(format!(
                "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off"
            ))
            .arg("-D")
            .arg(&dir));
        let stop = StopServer(&bin, &dir);
        let mut c = Client::connect(port);
        for q in SETUP {
            let r = c.query(q);
            assert!(!r.starts_with("ERROR"), "{q}: {r}");
        }
        let answers = QUERIES
            .iter()
            .chain(GAPS)
            .map(|q| (q.to_string(), c.query(q)))
            .collect();
        drop(stop);
        Some(Stock { dir, answers })
    })
    .as_ref()
}

struct Ours {
    cluster: Arc<Cluster>,
    cat: CatalogSnapshot,
}

fn ours() -> Option<(&'static Stock, &'static Ours)> {
    static O: OnceLock<Option<Ours>> = OnceLock::new();
    let s = stock()?;
    let o = O.get_or_init(|| {
        let cluster = Arc::new(Cluster::open(&s.dir).unwrap());
        let cat = CatalogSnapshot::load(&cluster, "postgres").unwrap();
        Some(Ours { cluster, cat })
    });
    Some((s, o.as_ref()?))
}

/// Our answer, rendered like [`Client::query`], on a connection-sized
/// stack (server/src/main.rs gives each connection thread 64MB; debug
/// builds overflow the 2MB test thread).
fn answer(o: &Ours, sql: &str, cancel: bool) -> String {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn_scoped(s, || answer_on_stack(o, sql, cancel))
            .unwrap()
            .join()
            .unwrap()
    })
}

fn answer_on_stack(o: &Ours, sql: &str, cancel: bool) -> String {
    let role = o.cat.authid_by_name("postgres").unwrap().oid;
    let sp = o.cat.search_path("\"$user\", public", role, None).unwrap();
    let flag = AtomicBool::new(cancel);
    let mut gucs = guc::Guc::new();
    gucs.start_backend("postgres", true, &[], "UTF8").unwrap();
    // like SETUP on stock
    gucs.set(
        "enable_hashagg",
        Some("off"),
        guc::Context::Userset,
        guc::Source::Session,
        guc::Action::Set,
    )
    .unwrap();
    let guc = std::cell::RefCell::new(&mut gucs);
    let session = query::Session::new(1);
    let xact = storage::Transaction::start(&o.cluster);
    let snapshot = xact.snapshot();
    let ctx = query::QueryCtx {
        xact: &xact,
        snapshot: &snapshot,
        xact_snapshot: false,
        read_only: false,
        role,
        superuser: true,
        catalog: &o.cat,
        search_path: &sp,
        output: Default::default(),
        cancel: &flag,
        guc: &guc,
        session: &session,
        dt: query::exec::typeio::default_dt(),
    };
    let mut notices = Vec::new();
    let stmts = match parser::raw_parser(sql, Default::default(), &mut notices) {
        Ok(s) => s,
        Err(e) => return error_text(&wire::error_fields(&e)),
    };
    let mut out = String::new();
    for st in &stmts {
        match query::run(sql, st, &ctx) {
            Ok(r) => {
                if let Some(c) = &r.columns {
                    out += &columns_text(c);
                }
                for row in &r.rows {
                    out += &row_text(row);
                }
                out += &format!("{}\n", r.tag);
            }
            Err(e) => return error_text(&wire::error_fields(&e)),
        }
    }
    flag.store(false, Ordering::Relaxed);
    out
}

#[test]
fn matches_stock() {
    let Some((s, o)) = ours() else { return };
    let mut diffs = Vec::new();
    for q in QUERIES {
        let theirs = &s.answers[*q];
        let mine = answer(o, q, false);
        if std::env::var("QUERY_DUMP").is_ok() {
            eprintln!("--- {q}\n{mine}");
        }
        if &mine != theirs {
            diffs.push(format!("--- {q}\nstock:\n{theirs}\nours:\n{mine}\n"));
        }
    }
    assert!(
        diffs.is_empty(),
        "{} of {} queries differ:\n{}",
        diffs.len(),
        QUERIES.len(),
        diffs.join("\n")
    );
}

/// P5-36: microseconds per statement of pgbench's queries (select-only and
/// tpcb), run in process (`cargo test --release -p query --test stock
/// plan_timing -- --ignored --nocapture`; `PLAN_TIMING_N` repetitions,
/// default 20000): parse, prepare (analyze, rewrite, plan) and, for the
/// SELECT, prepare plus execute.
#[test]
#[ignore]
fn plan_timing() {
    let Some((_, o)) = ours() else { return };
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let n: u32 = std::env::var("PLAN_TIMING_N").map_or(20000, |v| v.parse().unwrap());
            let role = o.cat.authid_by_name("postgres").unwrap().oid;
            let sp = o.cat.search_path("\"$user\", public", role, None).unwrap();
            let flag = AtomicBool::new(false);
            let mut gucs = guc::Guc::new();
            gucs.start_backend("postgres", true, &[], "UTF8").unwrap();
            let guc = std::cell::RefCell::new(&mut gucs);
            let session = query::Session::new(1);
            let xact = storage::Transaction::start(&o.cluster);
            let snapshot = xact.snapshot();
            let ctx = query::QueryCtx {
                xact: &xact,
                snapshot: &snapshot,
                xact_snapshot: false,
                read_only: false,
                role,
                superuser: true,
                catalog: &o.cat,
                search_path: &sp,
                output: Default::default(),
                cancel: &flag,
                guc: &guc,
                session: &session,
                dt: query::exec::typeio::default_dt(),
            };
            // (`PLAN_TIMING_SQL=UPDATE`: only statements starting so)
            let only = std::env::var("PLAN_TIMING_SQL").unwrap_or_default();
            // (the best of 5 rounds of n/5: the machine is shared)
            let us = |f: &mut dyn FnMut()| {
                (0..5)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        for _ in 0..n / 5 {
                            f();
                        }
                        t.elapsed().as_secs_f64() * 1e6 / (n / 5) as f64
                    })
                    .fold(f64::MAX, f64::min)
            };
            for sql in [
                "SELECT abalance FROM bench_a WHERE aid = 4711;",
                "UPDATE bench_a SET abalance = abalance + -1234 WHERE aid = 4711;",
                "UPDATE bench_t SET tbalance = tbalance + -1234 WHERE tid = 3;",
                "UPDATE bench_b SET bbalance = bbalance + -1234 WHERE bid = 1;",
                "INSERT INTO bench_h (tid, bid, aid, delta, mtime) \
                 VALUES (3, 1, 4711, -1234, CURRENT_TIMESTAMP);",
            ]
            .into_iter()
            .filter(|s| s.starts_with(&only))
            {
                let mut notices = Vec::new();
                let parse = us(&mut || {
                    parser::raw_parser(sql, Default::default(), &mut notices).unwrap();
                });
                let stmts = parser::raw_parser(sql, Default::default(), &mut notices).unwrap();
                let prep = us(&mut || {
                    query::prepare(sql, &stmts[0], &ctx).unwrap();
                });
                print_alloc_sites("parse", &mut || {
                    parser::raw_parser(sql, Default::default(), &mut notices).unwrap();
                });
                print_alloc_sites("prepare", &mut || {
                    query::prepare(sql, &stmts[0], &ctx).unwrap();
                });
                let mut line = format!("{sql}: parse {parse:.2} us, prepare {prep:.2} us");
                if sql.starts_with("SELECT") {
                    let run = us(&mut || {
                        query::run(sql, &stmts[0], &ctx).unwrap();
                    });
                    line += &format!(", run {run:.2} us");
                }
                eprintln!("{line}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn known_gaps_still_differ() {
    let Some((s, o)) = ours() else { return };
    for q in GAPS {
        let mine = answer(o, q, false);
        assert_ne!(&mine, &s.answers[*q], "gap closed, move to QUERIES: {q}");
        assert!(mine.contains("0A000"), "{q}: {mine}");
    }
}

#[test]
fn cancel_and_insert() {
    let Some((_, o)) = ours() else { return };
    let r = answer(o, "select relname from pg_class", true);
    assert!(
        r.contains("57014") && r.contains("canceling statement due to user request"),
        "{r}"
    );
    let r = answer(
        o,
        "insert into pg_am (amname, amhandler, amtype) values ('x', 0, 'i')",
        false,
    );
    // Catalog DML goes through (P2-4c): stock's errors.
    assert!(
        r.contains("23502") && r.contains("null value in column \"oid\" of relation \"pg_am\""),
        "{r}"
    );
    let r = answer(
        o,
        "insert into pg_am (amname, amtype) values ('a', 'i'), ('b', 't')",
        false,
    );
    assert!(r.contains("23502"), "{r}");
    let r = answer(o, "insert into pg_am select * from pg_am", false);
    assert!(
        r.contains("23505") && r.contains("unique constraint \"pg_am_"),
        "{r}"
    );
}
