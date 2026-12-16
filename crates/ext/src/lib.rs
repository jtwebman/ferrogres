//! The Rust extension API: what an extension (our contrib ports and third
//! parties alike) builds on. An extension crate depends on `ext` only,
//! never on `query`/`storage`/`catalog`.
//!
//! # Design
//!
//! **Registration.** Extensions are statically linked (Cargo features on
//! the server; the embedded library and WASM pick their own set). Each
//! exposes a [`Library`]: its name (the `MODULE_PATHNAME` stem, `citext`
//! for `$libdir/citext`) and `fn register(&mut Registry)`, which adds one
//! [`Function`] per C symbol its SQL script binds (`AS 'MODULE_PATHNAME',
//! 'symbol'`). The host resolves `pg_proc.probin`/`prosrc` with
//! [`Libraries::lookup`]; `CREATE FUNCTION`'s validator and `LOAD` use the same.
//! A registry is built for one database ([`Registry::database`]): what
//! depends on fixed per-database facts (the ctype's case mapping, a libc
//! collation) is chosen there, so plain functions stay `fn` pointers the
//! server can call anywhere (btree comparisons, planner estimates).
//! No global state: the host assembles the linked libraries (the server
//! from its Cargo features) into one [`Libraries`], shared behind an
//! `Arc`, which registers each library once (per database facts) and
//! keeps the result.
//!
//! **Types.** The API has its own types, so the server's can change
//! without breaking extensions (they may still change until the first
//! release; after it, only with a version bump). The host converts at the
//! call (`ext::host`, used by the server only):
//! - [`Datum`]: a value, a by-value word (`from_i32`/`as_i32`, ...) or
//!   the bytes of a by-reference one (`from_bytes`/`as_bytes`; varlena
//!   payloads without their header, detoasted). Bytes are shared
//!   (`Arc<[u8]>`), so converting costs a reference count, not a copy.
//! - [`Oid`].
//! - [`Error`] and [`Result`]: an error or notice report, built with
//!   [`error!`]/[`report!`] (and `.detail(...)`/`.hint(...)` with [`args!`])
//!   from the exact upstream msgid, printf style, and a [`SqlState`]
//!   ([`sqlstate`] has upstream's codes), so upstream's translations apply.
//!   An error the server hands an extension (from a [`Cx`] call) converts
//!   back unchanged when the extension returns it; `.context(...)` adds a
//!   CONTEXT line (a language's `PL/Python function "f"`) after the
//!   server's own, keeping the rest. [`Msg::render`] gives a message's text.
//! - [`CaseMode`]: the database ctype's case mapping (`lower`, `isalnum`).
//! - Value helpers: [`array`](mod@array) (decode/encode), [`digest`], [`uuid`]
//!   (strong random bytes), [`mb`], [`util`].
//!
//! **Functions** ([`Function`]):
//! - [`Function::Strict`]: `fn(&[Datum]) -> Result<Datum>`, strict and
//!   pure (fmgr V1 without `fcinfo`): no session, so the server may call it
//!   during index builds, VACUUM and planning.
//! - [`Function::WithCx`]: `fn(&dyn Cx, &[Option<Datum>]) -> Result<Option<Datum>>`.
//!   NULL arguments and a NULL result are possible; the server skips the
//!   call for NULL arguments when `proisstrict`. The [`Cx`] handle is the
//!   session as an extension sees it, never the session struct: GUC reads
//!   and `SET`, notices (`cx.notice(report!(Notice, ...))`; dropped without
//!   a session). While a statement is analyzed (constant input like
//!   `'x'::isbn`) there is no session yet; `guc` then reads the snapshot of
//!   the custom (`prefix.name`) GUCs taken when the statement started, so
//!   `isn.weak` works.
//! - [`Function::WithCxSet`]: a set-returning function, `fn(&dyn Cx,
//!   &[Option<Datum>]) -> Result<Rows>` (value-per-call, `funcapi.h`'s
//!   `SRF_*` become an iterator of rows; pgcrypto's `pgp_armor_headers`).
//!   Also for a function returning one record (OUT parameters, not
//!   `SETOF`): one row; its NULL result (`PG_RETURN_NULL`) is the row
//!   `[None]`, a NULL record outside FROM and a row of NULLs in it.
//!
//! **Extension types.** A type reuses a built-in's I/O (citext uses
//! `textin`/`textout`, which the catalog resolves itself), or registers
//! strict `*_in`/`*_out`/`*_recv`/`*_send` symbols as [`Function::Strict`]
//! (cube, seg, hstore, ltree). Planned: typmod in/out, and in/out that
//! need the type's OID or typmod (`fcinfo` args 2-3), as `WithCx`.
//!
//! **Operator classes.** Rust opclasses are trait objects, not one C
//! function per support number: [`Function::Gin`] builds a
//! [`gin::GinOpclass`] and is registered under the symbol of support
//! function 2 (extractValue); [`Function::Gist`] builds a
//! [`gist::GistOpclass`] under support function 1 (consistent), with the
//! column's opclass options (`siglen=…`, read with [`gist::int_option`]).
//! When support function 2 is a core function (intarray's GIN uses
//! `ginarrayextract`), register the [`Function::Gin`] under support
//! function 3 (extractQuery) instead. The builders get a [`Cx`] (no
//! session during VACUUM/index builds: GUCs read as unset). Those symbols
//! (and the other support symbols, which an extension may register as a
//! `Strict` stub) are not SQL-callable functions. Plain btree
//! and hash support functions (comparisons, hashes) are just
//! [`Function::Strict`]. [`Function::Brin`] builds a [`brin::BrinOpclass`]
//! under support function 1 (opcinfo). Planned: SP-GiST builders the same way
//! when an extension needs them (none of ours does yet).
//!
//! **GUCs.** pg_trgm, isn (`isn.weak`) and pgcrypto
//! (`pgcrypto.builtin_crypto_enabled`) read their settings as placeholder
//! GUCs through the [`Cx`] (unset: the boot value); none of them defines
//! the GUC, as in the server today. A library that defines its parameters
//! registers them ([`Registry::guc`], below).
//!
//! **Hooks** ([`hooks`]): what `_PG_init` installs, registered on the
//! [`Registry`] and active once the library is loaded into the session
//! (`LOAD`, `*_preload_libraries`, a call of one of its functions), in
//! load order. Parameters: [`Registry::guc`] with a [`hooks::GucDef`]
//! (name, descriptions, [`hooks::GucContext`], [`hooks::GucUnit`],
//! [`hooks::GucKind`] with boot/min/max or enum options, a string check
//! hook getting a [`hooks::GucCheck`]), [`Registry::reserve_guc_prefix`];
//! read back with [`Cx::guc`]. EXPLAIN: [`Registry::explain_option`]
//! (Boolean options; [`hooks::ExplainState::option`]) and
//! [`Registry::explain_hook`] ([`hooks::ExplainHook`]: `per_node`,
//! `per_plan`) over an [`hooks::ExplainState`] (stock's
//! `ExplainProperty*`/groups/indentation in all four formats, written by
//! the server) and a view of the plan with upstream's field names
//! ([`hooks::PlanNode`]: tag, ids, params, RTIs, elided nodes;
//! [`hooks::PlannedStmt`]: flags, OIDs, the flat range table of
//! [`hooks::RangeTblEntry`]). Executor: [`Registry::executor_hook`]
//! ([`hooks::ExecutorHook`]: `start` returns the
//! [`hooks::InstrumentOptions`] to watch a statement, `end` gets its
//! [`hooks::QueryDesc`]: source text, nesting level, total time and
//! [`hooks::QueryDesc::explain`], an [`hooks::ExplainPrint`] for
//! auto_explain's `ExplainPrintPlan` & co). No Run/Finish hooks: the
//! server reports the nesting level. auto_explain and pg_overexplain use
//! them; [`Level`] has `Log` and `Debug1`-`Debug5` for such reports.
//! Authentication: [`Registry::oauth_validator`] makes the library an
//! OAuth validator module ([`hooks::OAuthValidator`], called with an
//! [`hooks::OAuthValidatorState`] while a connection authenticates).
//!
//! **Planner hooks** (PG19's `planner_setup_hook` & co):
//! [`Registry::planner_hook`] ([`hooks::PlannerHook`]: `setup` gets a
//! [`hooks::PlannerSetup`], with the statement text, its query ID (0 when
//! `compute_query_id` is off) and whether EXPLAIN plans it. It returns
//! the planning's [`hooks::Planning`] state or `None` to stay out). The
//! planner asks that state, in load order, and ANDs the answers:
//! `base_rel` (`build_simple_rel_hook`: a [`hooks::RelStrategy`] with the
//! `pgs_mask`, the disabled indexes, and whether partial paths go),
//! `join_rel` (`joinrel_setup_hook`) and `join_path`
//! (`join_path_setup_hook`) return a `pgs_mask` ([`hooks::pgs`]'s
//! `PGS_*` bits). A cleared bit disables those paths, as upstream does.
//! They see a query level as a [`hooks::QueryLevel`]: plan name and
//! range table of [`hooks::LevelRte`], with names, OIDs, partition
//! ancestors, indexes, and inheritance parent. The host keeps no
//! `disabled_nodes` per path, so `disabled_nodes` names the nodes of a
//! finished [`hooks::PlanTree`] that the state disabled. The planner
//! uses them to choose among alternative SubPlans; EXPLAIN uses them for
//! `Disabled: true`. The state stays with the plan:
//! [`hooks::PlannedStmt::extension_state`] (by library;
//! downcast with `as &dyn Any`) and [`hooks::PlannedStmt::plan_tree`] give
//! it back to an EXPLAIN `per_plan` hook, both under EXPLAIN and
//! under auto_explain. pg_plan_advice uses them.
//!
//! **Estimators, support functions, typanalyze** ([`planner`]): an
//! operator's `RESTRICT`/`JOIN` estimator ([`Function::RestrictSel`],
//! [`Function::JoinSel`]: the clause's [`planner::Arg`]s, a column's with
//! its pg_statistic row), a function's `SUPPORT` function
//! ([`Function::Support`], a [`planner::SupportFunction`]: Simplify,
//! Selectivity, Cost, Rows, IndexCondition) and a type's `ANALYZE`
//! function ([`Function::TypAnalyze`]). The planner finds the server's
//! own the same way, by the symbol of their `LANGUAGE internal` row, never
//! by name. Tested with `test_planner` (crates/contrib, `testpl` feature).
//!
//! **Libraries and shared state.** [`Registry::requires`] loads another
//! library first (pg_stash_advice needs pg_plan_advice).
//! [`Cx::library_loaded`] and [`Cx::load_library`] do the same at run
//! time. A library's functions load it when called. [`Cx::shared_state`]
//! is a value shared by every session of the cluster, by key (the
//! library's name). It stands in for dynamic shared memory: create it on
//! first use, lock inside. [`Cx::session_state`] is the per-session one.
//!
//! **The rest of the [`Cx`]**: the call's argument and result types
//! (`arg_type`, `result_type`: `get_fn_expr_argtype`), records
//! (`is_rowtype`, `deform`/`null_record` -> [`Record`] with [`Column`]s,
//! `form`: hstore), type I/O (`type_input`/`type_output`/`type_input_null`,
//! `check_domain`), `format_type`, `result_columns`
//! (`get_call_result_type`: tablefunc), `random` (the session's PRNG),
//! `ts_dict_oid`/`ts_lexize` (unaccent), and the query runner
//! ([`Cx::query`], `SPI_execute_with_args`: a SQL string with typed
//! parameters, run in the calling transaction, SPI's
//! read-only/snapshot/limit semantics, errors with a `SQL statement "..."`
//! context line, or a syntax error position as the internal query;
//! [`Cx::check_query`] is `SPI_prepare` for its errors only; kept plans,
//! cursors and subtransactions: see procedural languages below).
//!
//! **Other symbols**: triggers ([`Function::Trigger`], [`TriggerData`]
//! with the `TG_*` tests, the row to use as the result: lo, autoinc,
//! refint, moddatetime, insert_username); text search dictionary
//! templates ([`Function::TsInit`] under the template's init symbol,
//! [`tsearch::TemplateDict::lexize`]); subscripting handlers
//! ([`Function::Subscript`], hstore's `hstore_subscript_handler`:
//! subscript/element types at analysis, `fetch`/`assign` at run time;
//! non-slice, fixed-count subscripts only); [`Function::GistIndexed`] (a
//! GiST builder with the index's column count and enum sort order:
//! btree_gist); the GIN opclass's `extract_query_dt` (the session's
//! [`datetime::Config`]: btree_gin).
//!
//! **More value helpers**: [`builtin`] (the server's built-ins by name:
//! btree_gin's comparisons), [`datetime`], [`float`], [`numeric`],
//! [`varbit`], [`network`], [`geo`], [`json`]/[`jsonb`], [`unicode`],
//! [`typoid`], `util::quote_literal`, `util::check_stack_depth`.
//!
//! **Storage** ([`storage`]): [`Cx::storage`] gives a
//! [`storage::Storage`]: relations by OID with their kind, access method,
//! index facts and locator ([`storage::Relation`]), fork sizes, page
//! images read through the buffer pool (raw bytes; layouts are
//! upstream's, parsed by the extension), buffer descriptors and
//! evict/mark-dirty, the visibility-map count and truncation, heap tuple
//! visibility (dirty snapshot, vacuum status against a horizon), and
//! pg_surgery's kill/freeze: pg_buffercache, pg_prewarm, pg_surgery,
//! pg_visibility and pgstattuple. For decoding tuples (pageinspect): a
//! relation's tuple descriptor ([`storage::Attribute`]: type, attlen,
//! attbyval, attalign), a BRIN index's stored value types, `detoast` of a
//! compressed or out-of-line varlena, and the page checksum. For
//! checking heaps (amcheck's verify_heapam): `relfrozenxid`/`relminmxid`
//! and the TOAST table on [`storage::Relation`], the xid counters
//! ([`storage::XidRange`]), a transaction's status ([`storage::XidStatus`]),
//! a multixact's updater, the statement snapshot's xmin, a value's TOAST
//! chunks as stored, and a bulk-read buffer ring for long scans. For
//! checking btree and GIN indexes (amcheck's bt_index_check,
//! bt_index_parent_check, gin_index_check): `indisunique` and
//! `indnullsnotdistinct` on [`storage::Index`], each key column's ordering
//! ([`storage::KeyOrder`]: the opclass's comparison as a callable
//! [`storage::Comparator`], DESC, NULLS FIRST), `_bt_allequalimage`,
//! `index_deform` (an index tuple as server values: the host decompresses
//! and converts text from the database encoding), the index build scan
//! (heapallindexed: the index's values per visible heap row, expressions
//! run as the table owner with a safe search_path) and whether a heap TID
//! is visible to the statement's snapshot. Page layouts and algorithms
//! (`_bt_compare`, `_bt_binsrch`, GIN entry keys and posting lists) are the
//! extension's, as for pageinspect.
//! [`Cx::superuser`] is `superuser()`.
//!
//! **XML** ([`xml`](mod@xml)): [`xml::Document::parse`], [`xml::XPath::compile`],
//! `eval` to an [`xml::Value`] (nodes, boolean, number, string) with
//! libxml's casts, node string-values and in-place dumps (contrib xml2).
//! A server built without XML support fails parse/compile with stock's
//! `unsupported XML feature`.
//!
//! **Index access methods** ([`indexam`]): upstream's `IndexAmRoutine` as
//! the [`indexam::IndexAm`] trait, registered as [`Function::IndexAm`]
//! under the handler symbol (`blhandler`; `CREATE ACCESS METHOD ... TYPE
//! INDEX HANDLER` binds it). [`indexam::Flags`] are the counts and
//! capability flags (`amstrategies`, `amcanunique`, `amcanmulticol`,
//! `ampredlocks`, ...), read by `CREATE INDEX`, `CREATE OPERATOR CLASS`,
//! `pg_index*_has_property` and SSI. Methods: `options` (int reloptions:
//! `add_int_reloption`, checked by the server), `build` (the heap rows'
//! TIDs and column values), `build_empty` (the init fork), `insert`,
//! `bulk_delete`/`vacuum_cleanup` ([`indexam::VacuumStats`]),
//! `cost_estimate` (the planner's `genericcostestimate` through
//! [`indexam::CostCx`]), `validate` (`amvalidate`: INFO reports, catalogs
//! read with [`Cx::query`], [`Cx::is_binary_coercible`]) and `begin_scan`
//! to an [`indexam::IndexScan`] (`rescan` with [`indexam::ScanKey`]s,
//! `get_bitmap`; dropping it ends the scan). Each call gets an
//! [`indexam::IndexRelation`]: the relation, its reloptions,
//! `index_getprocinfo` ([`indexam::Procedure`]), the buffers (read a copy,
//! lock/unlock, extend, the free space map, a bulk-read ring, interrupts)
//! and page writes as stock's generic WAL ([`indexam::GenericXLog`]:
//! deltas or full images, replayed by stock and by us), so an AM with
//! the original's page layout keeps the data folder stock-compatible.
//! Page helpers: [`storage::page_init`] and friends. The server runs bitmap
//! scans only (no `amgettuple`, ordered or index-only scans, array or NULL
//! keys, parallelism): enough for bloom, the shape for ivfflat/hnsw later.
//!
//! **Procedural languages** ([`lang`]): a [`lang::Language`] registered as
//! [`Function::Language`] under the symbols of its call handler, inline
//! handler and validator (`CREATE LANGUAGE ... HANDLER ... INLINE ...
//! VALIDATOR`); the host reaches each through its own `pg_language`
//! column, so a language without INLINE has no DO and one without
//! VALIDATOR is not validated. Entry points: `call` gets the function as
//! a [`lang::Proc`] (name, schema, source, every parameter with its name,
//! type and [`lang::ArgMode`], declared result type, SETOF, volatility,
//! strict, procedure, `protrftypes`) and the input arguments, and returns
//! a [`lang::Return`]: a value (a composite as a datum), a row (one value
//! per result column: OUT parameters, a composite type, a procedure's
//! INOUT values) or a set (rows of columns for a row type, else of one
//! value); a `void` function's result is the host's. `trigger` gets the
//! [`TriggerData`] (name, `TG_*` event bits, table name/OID/schema,
//! columns, OLD/NEW) and returns the row to use or `None` to skip;
//! `event_trigger` gets a [`lang::EventTriggerData`] (event, tag);
//! `inline` a DO block's code; `validate` the new function (reading
//! `check_function_bodies` is the language's). The language's [`Cx`] has
//! the call's actual argument and result types and its result columns,
//! and adds: kept plans ([`Cx::prepare`] -> [`lang::Plan`], usable in
//! later calls of the session, planned again by the host when the
//! catalogs they use change; [`Cx::execute_plan`], [`Cx::eval_simple`],
//! one-shot [`Cx::execute_oneshot`]); cursors ([`Cx::cursor_open`] of a
//! plan as a session portal, named or `<unnamed portal N>`,
//! [`Cx::cursor_fetch`]/[`Cx::cursor_move`] in any direction,
//! [`Cx::cursor_close`]); casts ([`Cx::cast`]);
//! subtransactions ([`Cx::begin_subxact`] -> [`lang::SubXact`],
//! [`Cx::commit_subxact`], [`Cx::rollback_subxact`], innermost first; an
//! error from a query inside one comes back as an ext [`Error`] and the
//! rollback undoes its writes, settings and catalog changes; the host
//! rolls back what a call leaves open); transforms ([`Cx::transform`]:
//! the `pg_transform` entry for a type the function lists in `TRANSFORM
//! FOR TYPE`, its functions registered as [`Function::FromSql`] (SQL value
//! to the language's object, a `Box<dyn Any>`) and [`Function::ToSql`]);
//! and per-session state ([`lang::session_state`]: the interpreter,
//! compiled code, plpython's `GD`/`SD`, held by the session until it
//! ends; the server keeps no global state). CONTEXT lines are the
//! language's to add ([`Error::context`]). Tested with `testpl`
//! (crates/contrib/src/testpl.rs, the `testpl` feature) and the
//! server-side cases of src/pl/plpython and src/pl/plperl ported to it.
//! Procedures (a CALL or DO outside a transaction block, not
//! [`Cx::atomic`]) end transactions with [`Cx::end_transaction`]; cursors
//! a loop pins ([`Cx::cursor_pin`]) are held across it. A compiler's
//! lookups: [`Cx::parse_type`], [`Cx::column_type`] (`%TYPE`),
//! [`Cx::relation_rowtype`] (`%ROWTYPE`), [`Cx::type_info`],
//! [`Cx::type_columns`], [`Cx::format_procedure`], and
//! [`Cx::parse_error_transpose`] to point a syntax error at the CREATE
//! FUNCTION or DO text ([`Error::internal_position`] into the body).
//! Not yet: anonymous records (`RETURNS record` without OUT parameters,
//! called with a column definition list).
//!
//! **Transaction events** ([`Registry::xact_hook`], a
//! [`hooks::XactHook`]): upstream's `RegisterXactCallback` and
//! `RegisterSubXactCallback`, active once the library is loaded.
//! [`hooks::XactEvent`] (`PreCommit`, `Commit`, `Abort`, `PrePrepare`,
//! `Prepare`, `Parallel*`) and [`hooks::SubXactEvent`] (`Start`,
//! `PreCommit`, `Commit`, `Abort`, with the nesting level) come with a
//! [`Cx`] that has the session's [`Cx::session_state`] (a connection
//! cache), GUCs and notices (logged, as at transaction end there is no
//! client to send them to). An error at `PreCommit`/`PrePrepare` fails
//! the commit; later ones are logged as WARNINGs.
//!
//! **Foreign-data wrappers** ([`fdw`]): upstream's `FdwRoutine` as the
//! [`fdw::Fdw`] trait, registered as [`Function::Fdw`] under the handler
//! symbol (`CREATE FOREIGN DATA WRAPPER ... HANDLER`); the validator is a
//! plain `WithCx` function of `(text[], oid)`. The wrapper sees a table as
//! a [`fdw::ForeignTable`] (columns, its, its server's and its wrapper's
//! options; column options and the user mapping through the [`Cx`]),
//! quals as [`fdw::Expr`] views (growing node by node, unmodelled ones as
//! `Other` with their columns), and plans with [`fdw::RelSize`],
//! [`fdw::ForeignPath`] (costs, pathkeys, parameterization) and
//! [`fdw::ForeignPlan`] (local quals, `fdw_private`); a scan is a
//! [`fdw::ForeignScan`] of rows of [`Datum`]s. Modify, direct modify,
//! truncate, join and upper pushdown are part of the trait. The COPY FROM
//! machinery is [`Cx::copy_from`] & co (file_fdw). The module's docs say
//! which entry points the server calls so far.
//!
//! # Not yet (P8-3, P8-4, sketch)
//! - More hooks: executor hooks for
//!   nested statements (SPI, SQL functions); dblink on the query runner
//!   (a client connection kept per session, as postgres_fdw keeps its own
//!   in [`Cx::session_state`]).
//! - More storage: for
//!   index AMs, `amgettuple` (index and index-only scans), ordering
//!   operators and the planner reading the AM's flags (ivfflat/hnsw).

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

pub mod datetime;
pub mod decoding;
pub mod fdw;
pub mod hooks;
#[doc(hidden)]
pub mod host;
pub mod indexam;
pub mod lang;
pub mod planner;
pub mod storage;
pub mod tablesample;
pub mod tsearch;
pub mod xml;

// --- values ---

pub type Oid = u32;

/// OIDs of built-in types (`pg_type_d.h`'s `*OID` without the suffix).
pub mod typoid {
    use crate::Oid;
    pub const BOOL: Oid = 16;
    pub const BYTEA: Oid = 17;
    pub const NAME: Oid = 19;
    pub const INT8: Oid = 20;
    pub const INT2: Oid = 21;
    pub const INT4: Oid = 23;
    pub const TEXT: Oid = 25;
    pub const OID: Oid = 26;
    pub const JSON: Oid = 114;
    pub const FLOAT4: Oid = 700;
    pub const FLOAT8: Oid = 701;
    pub const BPCHAR: Oid = 1042;
    pub const VARCHAR: Oid = 1043;
    pub const DATE: Oid = 1082;
    pub const TIMESTAMP: Oid = 1114;
    pub const TIMESTAMPTZ: Oid = 1184;
    pub const NUMERIC: Oid = 1700;
    pub const RECORD: Oid = 2249;
    pub const JSONB: Oid = 3802;
}

/// A value: a by-value word or the bytes of a by-reference value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Datum(Repr);

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Repr {
    Word(u64),
    Bytes(Arc<[u8]>),
}

impl Datum {
    /// A by-value datum from its raw word.
    pub fn from_word(v: u64) -> Datum {
        Datum(Repr::Word(v))
    }
    pub fn from_bool(v: bool) -> Datum {
        Datum::from_word(v as u64)
    }
    pub fn from_char(v: u8) -> Datum {
        Datum::from_word(v as u64)
    }
    pub fn from_i16(v: i16) -> Datum {
        Datum::from_word(v as u16 as u64)
    }
    pub fn from_i32(v: i32) -> Datum {
        Datum::from_word(v as u32 as u64)
    }
    pub fn from_i64(v: i64) -> Datum {
        Datum::from_word(v as u64)
    }
    pub fn from_oid(v: Oid) -> Datum {
        Datum::from_word(v as u64)
    }
    pub fn from_f32(v: f32) -> Datum {
        Datum::from_word(v.to_bits() as u64)
    }
    pub fn from_f64(v: f64) -> Datum {
        Datum::from_word(v.to_bits())
    }
    pub fn from_bytes(v: impl Into<Arc<[u8]>>) -> Datum {
        Datum(Repr::Bytes(v.into()))
    }
    /// A `name` datum (`namein`: cut to NAMEDATALEN - 1 bytes, NUL-padded).
    pub fn from_name(s: &str) -> Datum {
        Datum::from_bytes(types::namein(s))
    }

    /// The raw by-value word. Panics on a by-reference datum (a caller bug,
    /// like `DatumGetInt32` on a pointer in C).
    pub fn word(&self) -> u64 {
        match &self.0 {
            Repr::Word(v) => *v,
            Repr::Bytes(_) => panic!("by-reference Datum used as by-value"),
        }
    }
    pub fn as_bool(&self) -> bool {
        self.word() as u8 != 0
    }
    pub fn as_char(&self) -> u8 {
        self.word() as u8
    }
    pub fn as_i16(&self) -> i16 {
        self.word() as i16
    }
    pub fn as_i32(&self) -> i32 {
        self.word() as i32
    }
    pub fn as_i64(&self) -> i64 {
        self.word() as i64
    }
    pub fn as_oid(&self) -> Oid {
        self.word() as u32
    }
    pub fn as_f32(&self) -> f32 {
        f32::from_bits(self.word() as u32)
    }
    pub fn as_f64(&self) -> f64 {
        f64::from_bits(self.word())
    }
    /// The bytes of a by-reference datum. Panics on a by-value datum.
    pub fn as_bytes(&self) -> &[u8] {
        self.as_arc().expect("by-value Datum used as by-reference")
    }
    /// The bytes of a by-reference datum, shared; `None` for a by-value one.
    pub fn as_arc(&self) -> Option<&Arc<[u8]>> {
        match &self.0 {
            Repr::Bytes(b) => Some(b),
            Repr::Word(_) => None,
        }
    }
}

// --- errors ---

/// A five-character SQLSTATE code.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SqlState(pub [u8; 5]);

impl SqlState {
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("?????")
    }
}

impl fmt::Debug for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SQLSTATE constants from upstream's errcodes.txt, without the `ERRCODE_`
/// prefix: `sqlstate::DIVISION_BY_ZERO`.
pub mod sqlstate {
    use super::SqlState;
    include!(concat!(env!("OUT_DIR"), "/sqlstate.rs"));
}

/// How bad a report is (`elevel`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug5,
    Debug4,
    Debug3,
    Debug2,
    Debug1,
    /// Server log (`LOG`): to the client only under `client_min_messages`.
    Log,
    Info,
    Notice,
    Warning,
    Error,
    /// Ends the session (a startup hook's: the server).
    Fatal,
}

/// One printf argument of a [`Msg`].
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Str(String),
    Int(i64),
    UInt(u64),
    Float(f64),
}

macro_rules! arg_from {
    ($variant:ident, $conv:ty: $($t:ty),*) => {$(
        impl From<$t> for Arg { fn from(v: $t) -> Arg { Arg::$variant(v as $conv) } }
    )*};
}
arg_from!(Int, i64: i8, i16, i32, i64, isize);
arg_from!(UInt, u64: u8, u16, u32, u64, usize);
arg_from!(Float, f64: f32, f64);
impl From<&str> for Arg {
    fn from(v: &str) -> Arg {
        Arg::Str(v.to_owned())
    }
}
impl From<String> for Arg {
    fn from(v: String) -> Arg {
        Arg::Str(v)
    }
}
impl From<&String> for Arg {
    fn from(v: &String) -> Arg {
        Arg::Str(v.clone())
    }
}
impl From<char> for Arg {
    fn from(v: char) -> Arg {
        Arg::Str(v.to_string())
    }
}

/// A message not yet rendered: the upstream msgid and its arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub id: &'static str,
    pub args: Vec<Arg>,
}

impl Msg {
    /// The message as text (the msgid formatted, untranslated).
    pub fn render(&self) -> String {
        host::render(self)
    }
}

/// An error or notice report (`ereport`).
#[derive(Clone, Debug)]
pub struct Error {
    pub level: Level,
    pub code: SqlState,
    pub message: Msg,
    pub detail: Option<Msg>,
    pub hint: Option<Msg>,
    /// CONTEXT lines the extension added ([`Error::context`]), innermost
    /// first; they follow the server's own when the error came from it.
    pub context: Vec<Msg>,
    /// `errposition`: 1-based character in the client's statement.
    pub position: Option<u32>,
    /// `internalerrposition` and `internalerrquery`: a position in a query
    /// the language ran or parsed (its own code).
    pub internal_position: Option<u32>,
    pub internal_query: Option<String>,
    /// The server's error this one came from, returned as is.
    host: Option<Arc<dyn Any + Send + Sync>>,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    pub fn new(level: Level, code: SqlState, id: &'static str, args: Vec<Arg>) -> Error {
        Error {
            level,
            code,
            message: Msg { id, args },
            detail: None,
            hint: None,
            context: Vec::new(),
            position: None,
            internal_position: None,
            internal_query: None,
            host: None,
        }
    }
    /// `errdetail`. (On an error from the server: it is the extension's
    /// own from then on, with only the fields here.)
    pub fn detail(mut self, id: &'static str, args: Vec<Arg>) -> Self {
        self.detail = Some(Msg { id, args });
        self.host = None;
        self
    }
    /// `errhint` (as [`Error::detail`]).
    pub fn hint(mut self, id: &'static str, args: Vec<Arg>) -> Self {
        self.hint = Some(Msg { id, args });
        self.host = None;
        self
    }
    /// `errcontext`: add a CONTEXT line (a language's `PL/Python function
    /// "f"`). An error from the server keeps everything else.
    pub fn context(mut self, id: &'static str, args: Vec<Arg>) -> Self {
        self.context.push(Msg { id, args });
        self
    }
}

/// `error!(sqlstate::SYNTAX_ERROR, "syntax error at or near \"%s\"", tok)`:
/// an [`Error`]. The format string must be the exact upstream msgid.
#[macro_export]
macro_rules! error {
    ($code:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::Error::new($crate::Level::Error, $code, $fmt, vec![$($crate::Arg::from($arg)),*])
    };
}

/// Like [`error!`] with a level: `report!(Notice, code, "...")`.
#[macro_export]
macro_rules! report {
    ($level:ident, $code:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::Error::new($crate::Level::$level, $code, $fmt, vec![$($crate::Arg::from($arg)),*])
    };
}

/// The argument vector for `.detail(...)` / `.hint(...)`.
#[macro_export]
macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::Arg::from($arg)),*] };
}

// --- the database ---

/// `lower()` and friends under one ctype. `u8` values (`as u8`,
/// [`CaseMode::from_u8`]) suit a const generic, to pick a function per
/// database in `register`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaseMode {
    /// C/POSIX ctype: ASCII only.
    C = 0,
    /// libc provider with a UTF-8 ctype.
    Libc = 1,
    /// builtin C.UTF-8: Unicode simple case mapping.
    Simple = 2,
    /// builtin PG_UNICODE_FAST and ICU: full case mapping.
    Full = 3,
    /// libc ctypes of single-byte encodings (ISO 8859-1, -2, -15).
    Latin1 = 4,
    Latin2 = 5,
    Latin9 = 6,
}

impl CaseMode {
    pub fn from_u8(m: u8) -> CaseMode {
        match m {
            1 => CaseMode::Libc,
            2 => CaseMode::Simple,
            3 => CaseMode::Full,
            4 => CaseMode::Latin1,
            5 => CaseMode::Latin2,
            6 => CaseMode::Latin9,
            _ => CaseMode::C,
        }
    }
    /// `str_tolower` of UTF-8 text.
    pub fn lower(self, s: &[u8]) -> Vec<u8> {
        host::host_case_mode(self).lower(s)
    }
    /// `iswalnum` of code point `c`.
    pub fn isalnum(self, c: u32) -> bool {
        host::host_case_mode(self).isalnum(c)
    }
}

/// Fixed facts of the database a registry is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Database {
    /// The default collation's ctype case mapping.
    pub case_mode: CaseMode,
    /// The default collation is a libc one with `strcoll` tables.
    pub libc_collate: bool,
}

impl Default for Database {
    fn default() -> Self {
        Database {
            case_mode: CaseMode::C,
            libc_collate: false,
        }
    }
}

/// One column of a row type; `typid` 0 is a dropped column.
#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub typid: Oid,
    pub typmod: i32,
}

/// A composite value taken apart (`heap_deform_tuple` plus its descriptor),
/// or an all-NULL one built from a type ([`Cx::null_record`]). It keeps
/// the descriptor it was made with (an expanded record's `er_tupdesc`).
#[derive(Clone)]
pub struct Record {
    /// The composite type (`record` for an anonymous row).
    pub typid: Oid,
    pub columns: Vec<Column>,
    pub values: Vec<Option<Datum>>,
    /// The host's descriptor, needed to put the row back together.
    host: Arc<dyn Any + Send + Sync>,
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Record")
            .field("typid", &self.typid)
            .field("columns", &self.columns)
            .field("values", &self.values)
            .finish_non_exhaustive()
    }
}

/// `HeapTupleHeaderGetTypeId` / `HeapTupleHeaderGetTypMod`: the type in a
/// composite datum's header and its typmod (an anonymous `record`'s row
/// type); `None` if `d` is too short to be one.
pub fn record_type(d: &Datum) -> Option<(Oid, i32)> {
    // the header (HeapTupleHeaderData, 23 bytes) without the varlena length
    let b = d.as_bytes();
    (b.len() >= 19).then(|| {
        (
            u32::from_le_bytes([b[4], b[5], b[6], b[7]]),
            i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        )
    })
}

/// A query parameter (`$n`): its type and value (`None`: NULL).
pub type Param = (Oid, Option<Datum>);

/// What kind of statement a query was (`SPI_OK_SELECT`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    Utility,
}

/// A finished query ([`Cx::query`]; `SPI_tuptable`, `SPI_processed`).
pub struct QueryResult {
    pub command: Command,
    /// The result columns (a DML statement's `RETURNING` list).
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Option<Datum>>>,
    /// Rows returned or affected.
    pub processed: u64,
}

impl QueryResult {
    /// `SPI_getvalue`: value `col` of row `row` as text, `None` for NULL.
    pub fn text(&self, cx: &dyn Cx, row: usize, col: usize) -> Result<Option<String>> {
        self.rows[row][col]
            .as_ref()
            .map(|d| cx.type_output(self.columns[col].typid, d))
            .transpose()
    }
}

/// What a trigger function is called with (`TriggerData`, `TG_*`).
pub struct TriggerData<'a> {
    /// `tgname`.
    pub name: &'a str,
    /// The trigger's arguments (`tgargs`).
    pub args: &'a [String],
    /// `tg_event` as `pg_trigger.tgtype` bits (see the methods).
    pub event: i16,
    /// The table's name, OID and schema.
    pub relname: &'a str,
    pub relid: Oid,
    pub schema: &'a str,
    /// The table's row type (`tdtypeid`).
    pub rowtype: Oid,
    /// The table's columns (dropped ones left out); rows have one value
    /// per column, in this order.
    pub columns: &'a [Column],
    /// The old row (UPDATE, DELETE) and the new one (INSERT, UPDATE).
    pub old: Option<Vec<Option<Datum>>>,
    pub new: Option<Vec<Option<Datum>>>,
    /// The same rows as composite datums of `rowtype`, as the stored tuple
    /// is (ExecEvalWholeRowVar): dropped columns keep their values and
    /// values stored compressed stay compressed (`pg_column_size(OLD)`).
    pub old_row: Option<Datum>,
    pub new_row: Option<Datum>,
    /// The `REFERENCING OLD TABLE` / `NEW TABLE` names, with `columns` as
    /// their row type. The host registers them for the call, so the
    /// language's queries (`Cx::prepare`, `query`, `execute_oneshot`, ...)
    /// can read them by name (`SPI_register_trigger_data`).
    pub old_table: Option<&'a str>,
    pub new_table: Option<&'a str>,
}

impl TriggerData<'_> {
    fn bit(&self, b: i16) -> bool {
        self.event & b != 0
    }
    pub fn for_row(&self) -> bool {
        self.bit(1)
    }
    pub fn before(&self) -> bool {
        self.bit(2)
    }
    pub fn instead(&self) -> bool {
        self.bit(64)
    }
    /// `TRIGGER_FIRED_AFTER`: neither BEFORE nor INSTEAD OF.
    pub fn after(&self) -> bool {
        !self.before() && !self.instead()
    }
    pub fn insert(&self) -> bool {
        self.bit(4)
    }
    pub fn delete(&self) -> bool {
        self.bit(8)
    }
    pub fn update(&self) -> bool {
        self.bit(16)
    }
    pub fn truncate(&self) -> bool {
        self.bit(32)
    }
    /// `SPI_fnumber`, 0-based: the column named `name`.
    pub fn fnumber(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }
}

/// A subscripting handler (`typsubscript`, `hstore_subscript_handler`):
/// `container[key]` fetch and assignment with a fixed number of subscripts
/// of one type, no slices. (Array-like subscripting stays in the server.)
pub trait Subscripting: Send + Sync {
    /// Analysis: the type the subscripts must be coerced to (assignment
    /// cast) and the element type, which is also the result's; an error for
    /// a wrong subscript count or a slice (`hstore allows only one subscript`).
    fn types(&self, subscripts: usize, slice: bool) -> Result<(Oid, Oid)>;
    /// The error for a subscript that cannot be coerced to the subscript type.
    fn bad_subscript_type(&self) -> Error;
    /// `container[subs]`; NULL subscripts and containers are the handler's to
    /// answer (`subs` has one entry per subscript, in order).
    fn fetch(&self, container: Option<&Datum>, subs: &[Option<Datum>]) -> Result<Option<Datum>>;
    /// `container[subs] = new`: the new container.
    fn assign(
        &self,
        container: Option<&Datum>,
        subs: &[Option<Datum>],
        new: Option<&Datum>,
    ) -> Result<Datum>;
}

/// What a call without a session (or a host that lacks the piece) answers
/// for the [`Cx`] methods that need the catalog.
fn needs_session() -> Error {
    error!(
        sqlstate::INTERNAL_ERROR,
        "function needs a session but has none"
    )
}

/// The session as an extension sees it, and the call it is made for.
/// Without a session (VACUUM, index builds) the catalog methods fail with
/// an internal error.
pub trait Cx {
    /// GUC `name`'s current value; `None` when unset or with no session.
    fn guc(&self, name: &str) -> Result<Option<String>>;
    /// `SET name = value` for the session (`SetConfigOption`, user context).
    fn set_guc(&self, name: &str, value: &str) -> Result<()>;
    /// Queue a NOTICE/WARNING for the client (`ereport(NOTICE, ...)`);
    /// dropped when there is no session.
    fn notice(&self, notice: Error);

    // The call's types (`get_fn_expr_argtype`/`get_fn_expr_rettype`).

    /// The type of argument `n` of the call (0-based); 0 when unknown.
    fn arg_type(&self, _n: usize) -> Oid {
        0
    }
    /// The call's result type; 0 when unknown.
    fn result_type(&self) -> Oid {
        0
    }
    /// The call's input collation (`PG_GET_COLLATION`); 0: none.
    fn input_collation(&self) -> Oid {
        0
    }

    // Types and rows (hstore's `populate_record`/`hstore(record)`). These
    // and the lookups below see the catalogs the call started with until
    // it runs a statement (a query, a cast, a transaction or
    // subtransaction end), then the session's as it left them: DDL the
    // call ran, not yet committed (a validator sees the function being
    // created).

    /// `type_is_rowtype`: a composite type, a domain over one, or `record`.
    fn is_rowtype(&self, _typ: Oid) -> bool {
        false
    }
    /// Take a composite datum apart (`heap_deform_tuple`).
    fn deform(&self, _d: &Datum) -> Result<Record> {
        Err(needs_session())
    }
    /// A row of composite type `typ` (a domain's base) with every value NULL.
    fn null_record(&self, _typ: Oid) -> Result<Record> {
        Err(needs_session())
    }
    /// An all-NULL anonymous row (`record`) of columns `columns`
    /// (`CreateTemplateTupleDesc`; formed, it is blessed).
    fn anonymous_record(&self, _columns: Vec<Column>) -> Result<Record> {
        Err(needs_session())
    }
    /// Put a [`Record`] (from [`Cx::deform`]/[`Cx::null_record`], values
    /// changed) back together as a composite datum (`heap_form_tuple`)
    /// with the descriptor it was made with: a named type's datum carries
    /// that descriptor's version (`expanded_record_get_tuple`).
    fn form(&self, _rec: &Record) -> Result<Datum> {
        Err(needs_session())
    }
    /// The values of composite `d` (of `like`'s type) taken apart with
    /// `like`'s descriptor, which may be older than the type now
    /// (`expanded_record_set_tuple`: an expanded record keeps its own);
    /// one per column of `like`, dropped ones `None`. A datum formed with
    /// another version of the type is an error (`heap_datum_check`).
    fn deform_like(&self, _d: &Datum, _like: &Record) -> Result<Vec<Option<Datum>>> {
        Err(needs_session())
    }
    /// A row with `src`'s descriptor may be stored as one with `dst`'s:
    /// the same version of a named type, or the same column types
    /// (pl_exec.c `compatible_tupdescs`).
    fn records_compatible(&self, _src: &Record, _dst: &Record) -> bool {
        false
    }
    /// The output function of `typ` (a domain prints as its base type).
    fn type_output(&self, _typ: Oid, _d: &Datum) -> Result<String> {
        Err(needs_session())
    }
    /// The input function of `typ` on `s` (a domain's constraints included).
    fn type_input(&self, _typ: Oid, _s: &str, _typmod: i32) -> Result<Datum> {
        Err(needs_session())
    }
    /// [`Cx::type_input`] with some date/time settings changed for the
    /// conversion only (`applyRemoteGucs`): `settings` are `(name, value)`
    /// of `DateStyle` and `IntervalStyle` (others are ignored).
    fn type_input_under(
        &self,
        _typ: Oid,
        _s: &str,
        _typmod: i32,
        _settings: &[(&str, &str)],
    ) -> Result<Datum> {
        Err(needs_session())
    }
    /// What `typ`'s input function does with NULL (a domain's NOT NULL).
    fn type_input_null(&self, _typ: Oid) -> Result<()> {
        Err(needs_session())
    }
    /// Check a value (`None`: NULL) against the constraints of domain `typ`.
    fn check_domain(&self, _typ: Oid, _v: Option<Datum>) -> Result<()> {
        Err(needs_session())
    }
    /// `format_type_with_typemod` (`-1`: no typmod), for messages.
    fn format_type(&self, _typ: Oid, _typmod: i32) -> String {
        "???".into()
    }
    /// `format_type_be`: without a typmod (`bpchar` is `character`).
    fn format_type_be(&self, typ: Oid) -> String {
        self.format_type(typ, -1)
    }
    /// `format_procedure`: `name(argtypes)`, schema-qualified when not
    /// visible (the OID as text for no such function).
    fn format_procedure(&self, oid: Oid) -> String {
        oid.to_string()
    }
    /// `SearchSysCache1(PROCOID)`: function `oid` (a CALL's procedure,
    /// [`lang::PlanKind::Call`]).
    fn proc(&self, _oid: Oid) -> Result<lang::Proc> {
        Err(needs_session())
    }

    // Compile-time lookups (a language's declarations).

    /// `parseTypeString`: the type and typmod a type name (`varchar(10)`,
    /// `myschema.t[]`) means. A syntax error has its position in `name`
    /// ([`Error::position`]); "type \"%s\" does not exist" has none.
    fn parse_type(&self, _name: &str) -> Result<(Oid, i32)> {
        Err(needs_session())
    }
    /// PL/pgSQL's `relation.column%TYPE`: the type, typmod and collation of
    /// column `column` of relation `relation` (a qualified name list).
    fn column_type(&self, _relation: &[&str], _column: &str) -> Result<(Oid, i32, Oid)> {
        Err(needs_session())
    }
    /// PL/pgSQL's `relation%ROWTYPE`: the relation's row type.
    fn relation_rowtype(&self, _relation: &[&str]) -> Result<Oid> {
        Err(needs_session())
    }
    /// `get_collation_oid`: the collation a (qualified) name list means,
    /// for the database encoding.
    fn collation_oid(&self, _names: &[&str]) -> Result<Oid> {
        Err(needs_session())
    }
    /// A type's `pg_type` row as a language needs it ("cache lookup
    /// failed for type %u" if there is none).
    fn type_info(&self, _typ: Oid) -> Result<lang::TypeInfo> {
        Err(needs_session())
    }
    /// The columns of composite type `typ` (a domain over one: its base's),
    /// dropped ones included (`lookup_rowtype_tupdesc`).
    fn type_columns(&self, _typ: Oid) -> Result<Vec<lang::Attribute>> {
        Err(needs_session())
    }
    /// `function_parse_error_transpose`: `e`'s position (else its internal
    /// position) in the function body `source` as one in the statement
    /// that brought it (CREATE FUNCTION, DO); failing that, an internal
    /// position with `source` as the internal query.
    fn parse_error_transpose(&self, e: Error, _source: &str) -> Error {
        e
    }
    /// `IsBinaryCoercible` (amvalidate's signature checks).
    fn is_binary_coercible(&self, src: Oid, target: Oid) -> bool {
        src == target
    }

    // The calling set-returning function.

    /// `get_call_result_type`: the columns of the result row (the FROM
    /// item's column definition list, OUT parameters or the composite
    /// result type), with upstream's errors when the call has none.
    fn result_columns(&self) -> Result<Vec<Column>> {
        Err(needs_session())
    }

    // Session state.

    /// `superuser()`: the current user is a superuser (false with no session).
    fn superuser(&self) -> bool {
        false
    }
    /// Relations, pages and buffers ([`storage`]).
    fn storage(&self) -> Result<&dyn storage::Storage> {
        Err(needs_session())
    }
    /// `pg_prng_double` on the session's PRNG (`random()`'s, so `setseed`
    /// applies): `[0, 1)`.
    fn random(&self) -> Result<f64> {
        Err(needs_session())
    }

    // Text search (unaccent).

    /// `get_ts_dict_oid(stringToQualifiedNameList(name), false)`.
    fn ts_dict_oid(&self, _name: &str) -> Result<Oid> {
        Err(needs_session())
    }
    /// Run text search dictionary `dict`'s lexize on `word`: the lexemes,
    /// `None` when it does not recognize the word.
    fn ts_lexize(&self, _dict: Oid, _word: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
        Err(needs_session())
    }

    // Logical decoding (output plugins), with the catalogs of the change.

    /// What publications `names` publish of relation `relid` (pgoutput.c
    /// `get_rel_sync_entry`); publications that don't exist are skipped.
    /// Errors as stock for publications with different column lists.
    fn published(&self, _names: &[String], _relid: Oid) -> Result<decoding::Published> {
        Err(needs_session())
    }

    /// Does `row` (relation `relid`'s columns, dropped ones included) pass
    /// any of the row filters `filters` (`prqual`s; a NULL result fails)?
    fn row_filter(
        &self,
        _relid: Oid,
        _filters: &[String],
        _row: &[decoding::Value],
    ) -> Result<bool> {
        Err(needs_session())
    }

    /// Relation `relid` as decoding describes it (`RelationIdGetRelation`).
    fn decoding_relation(&self, _relid: Oid) -> Result<decoding::Relation> {
        Err(needs_session())
    }

    /// `typsend` of `d` (`None`: type `typ` has no binary output).
    fn type_send(&self, _typ: Oid, _d: &Datum) -> Result<Option<Vec<u8>>> {
        Err(needs_session())
    }

    /// `replorigin_by_oid`: replication origin `id`'s name.
    fn origin_name(&self, _id: u16) -> Result<Option<String>> {
        Err(needs_session())
    }

    // The query runner (SPI).

    /// `SPI_execute_with_args`: run `sql` (one or more statements; the
    /// last one's result) in the calling transaction with `params` as
    /// `$1`, `$2`, ..., read-only or not, at most `limit` rows (0: all),
    /// with SPI's snapshot semantics. Errors get a `SQL statement "..."`
    /// context line (a syntax error: the internal query and position).
    fn query(
        &self,
        _sql: &str,
        _params: &[Param],
        _read_only: bool,
        _limit: u64,
    ) -> Result<QueryResult> {
        Err(needs_session())
    }
    /// `SPI_prepare`: parse and analyze `sql` with parameters of `types`
    /// for its errors (with [`Cx::query`]'s context line), without running
    /// it. (No plan is kept: [`Cx::query`] prepares again.)
    fn check_query(&self, _sql: &str, _types: &[Oid]) -> Result<()> {
        Err(needs_session())
    }
    /// `SPI_prepare` + `SPI_keepplan`: a plan of `sql` with parameters of
    /// `types` to run many times, in this call or later ones.
    fn prepare(&self, _sql: &str, _types: &[Oid]) -> Result<lang::Plan> {
        Err(needs_session())
    }
    /// `SPI_prepare_cursor`: [`Cx::prepare`] with `cursor_options`
    /// (stock's `CURSOR_OPT_*` bits; `CURSOR_OPT_FAST_PLAN`, 0x0100, plans
    /// for `cursor_tuple_fraction` of the rows).
    fn prepare_cursor(
        &self,
        _sql: &str,
        _types: &[Oid],
        _cursor_options: i32,
    ) -> Result<lang::Plan> {
        Err(needs_session())
    }
    /// `SPI_prepare_extended` with a parser setup hook: a kept plan of
    /// `sql` parsed in `mode`, its names and `$n` resolved by `resolver`
    /// first ([`lang::Resolver`]; kept to plan again after catalog
    /// changes). Errors get the mode's context line (`SQL statement`,
    /// `PL/pgSQL expression`, `PL/pgSQL assignment`), as do its runs.
    /// [`Cx::execute_plan`] takes its parameters by [`lang::ParamRef::id`],
    /// at least [`lang::Plan::types`] of them. `cursor_options` as
    /// [`Cx::prepare_cursor`]'s (`SPIPrepareOptions.cursorOptions`).
    fn prepare_with(
        &self,
        _sql: &str,
        _mode: lang::ParseMode,
        _resolver: std::rc::Rc<dyn lang::Resolver>,
        _cursor_options: i32,
    ) -> Result<lang::Plan> {
        Err(needs_session())
    }
    /// `SPI_execute_plan_with_paramlist`: run `plan` with `params` (by
    /// values: one per parameter type), as [`Cx::query`].
    fn execute_plan(
        &self,
        _plan: &lang::Plan,
        _params: lang::Params,
        _read_only: bool,
        _limit: u64,
    ) -> Result<QueryResult> {
        Err(needs_session())
    }
    /// pl_exec.c `exec_eval_simple_expr`: the value of a
    /// [`lang::Plan::simple`] plan, without the executor's per-run setup
    /// (the host keeps the compiled expression for the transaction). Its
    /// errors get no context line, as the plan was never run through SPI
    /// (one without parameters gets [`Cx::prepare_with`]'s: stock folds
    /// it while planning).
    fn eval_simple(
        &self,
        _plan: &lang::Plan,
        _params: lang::Params,
        _read_only: bool,
    ) -> Result<Option<Datum>> {
        Err(needs_session())
    }
    /// `SPI_execute_extended` (PL/pgSQL's EXECUTE): parse `sql`, then
    /// analyze, plan and run each statement in turn (each sees what the
    /// ones before did) with `params` as `$1`, `$2`, ...; the last one's
    /// result. `check` vets each statement's plan before it runs (its
    /// errors get no context line; the others [`Cx::query`]'s).
    fn execute_oneshot(
        &self,
        _sql: &str,
        _params: &[Param],
        _read_only: bool,
        _limit: u64,
        _check: &mut dyn FnMut(&lang::Plan) -> Result<()>,
    ) -> Result<QueryResult> {
        Err(needs_session())
    }
    /// pl_exec.c `exec_cast_value`: `v` of type `from(from_typmod)` as
    /// `to(to_typmod)` by assignment rules, else through text (a NULL
    /// still meets a domain's constraints).
    fn cast(
        &self,
        _v: Option<Datum>,
        _from: Oid,
        _from_typmod: i32,
        _to: Oid,
        _to_typmod: i32,
    ) -> Result<Option<Datum>> {
        Err(needs_session())
    }
    /// `SPI_cursor_open_with_paramlist` of `plan` (a single SELECT, or DML
    /// with RETURNING): a cursor of the session named `name` ("cursor
    /// \"%s\" already exists" if one is), else `<unnamed portal N>`.
    /// `scroll`: `SCROLL` or `NO SCROLL` (`None`: scrollable if the plan
    /// can go backward).
    fn cursor_open(
        &self,
        _plan: &lang::Plan,
        _params: lang::Params,
        _read_only: bool,
        _name: Option<&str>,
        _scroll: Option<bool>,
    ) -> Result<lang::Cursor> {
        Err(needs_session())
    }
    /// `SPI_cursor_find`: a cursor named `name` is open.
    fn cursor_exists(&self, _name: &str) -> Result<bool> {
        Err(needs_session())
    }
    /// `SPI_scroll_cursor_fetch`: up to `count` rows ([`lang::FETCH_ALL`]:
    /// all) going `dir`.
    fn cursor_fetch(
        &self,
        _c: &lang::Cursor,
        _dir: lang::FetchDirection,
        _count: i64,
    ) -> Result<QueryResult> {
        Err(needs_session())
    }
    /// `SPI_scroll_cursor_move`: how many rows it passed.
    fn cursor_move(
        &self,
        _c: &lang::Cursor,
        _dir: lang::FetchDirection,
        _count: i64,
    ) -> Result<u64> {
        Err(needs_session())
    }
    /// `SPI_cursor_close`.
    fn cursor_close(&self, _c: lang::Cursor) -> Result<()> {
        Err(needs_session())
    }
    /// `PinPortal` (`pin`) / `UnpinPortal`: a cursor a loop of the
    /// language iterates. [`Cx::end_transaction`] holds it, so the loop
    /// goes on in the next transaction; it cannot be closed meanwhile.
    fn cursor_pin(&self, _c: &lang::Cursor, _pin: bool) -> Result<()> {
        Err(needs_session())
    }

    // Transaction control (procedures).

    /// The call may not end the transaction (`CallContext.atomic`, SPI's
    /// `atomic`): it is anything but a CALL or DO outside a transaction
    /// block, or a CALL such a call runs as a [`lang::PlanKind::Call`]
    /// plan ([`Cx::execute_plan`], PL/pgSQL's CALL; other queries run
    /// their CALL and DO atomically).
    fn atomic(&self) -> bool {
        true
    }
    /// `SPI_commit` / `SPI_rollback` (`chain`: `SPI_commit_and_chain`, the
    /// next transaction keeps this one's characteristics): end the
    /// transaction and start the next. Pinned cursors ([`Cx::cursor_pin`])
    /// are held first (`HoldPinnedPortals`: "cannot perform transaction
    /// commands inside a cursor loop that is not read-only" for DML ones);
    /// other cursors close. Errors "invalid transaction termination" when
    /// [`Cx::atomic`], "cannot commit while a subtransaction is active"
    /// (and roll back) in a subtransaction.
    fn end_transaction(&self, _commit: bool, _chain: bool) -> Result<()> {
        Err(needs_session())
    }

    // Subtransactions (`BeginInternalSubTransaction`).

    /// Start a subtransaction. To catch an error of a query (as PL/Python
    /// and PL/Perl do around each one), run the query in a subtransaction
    /// and roll it back on error; an error caught outside one leaves the
    /// transaction to fail.
    fn begin_subxact(&self) -> Result<lang::SubXact> {
        Err(needs_session())
    }
    /// `ReleaseCurrentSubTransaction`: `s` must be the innermost one.
    fn commit_subxact(&self, _s: lang::SubXact) -> Result<()> {
        Err(needs_session())
    }
    /// `RollbackAndReleaseCurrentSubTransaction`: its writes, settings and
    /// catalog changes are undone. `s` must be the innermost one.
    fn rollback_subxact(&self, _s: lang::SubXact) -> Result<()> {
        Err(needs_session())
    }

    // Procedural languages.

    /// `error_context_stack`: push `callback` (an `ErrorContextCallback`),
    /// which adds the language's CONTEXT lines ([`Error::context`]) to
    /// the errors and notices of what runs under it, until
    /// [`Cx::pop_error_context`]. The callbacks run innermost first, on
    /// the errors the call's Cx calls return (queries, plans, casts,
    /// cursors, transaction control, type lookups and I/O), the notices
    /// those raise (the queries' and the functions' they run too, after a
    /// query's own `SQL statement` line) and [`Cx::notice`]s. An error
    /// the language raises itself it annotates itself (one from a Cx call
    /// ends with the callbacks' lines). What a call leaves pushed goes
    /// when it returns.
    fn push_error_context(&self, callback: std::rc::Rc<lang::ContextFn>) -> lang::ErrorContext {
        let _ = callback;
        lang::error_context(0)
    }
    /// Pop `c` (and whatever was pushed after it).
    fn pop_error_context(&self, c: lang::ErrorContext) {
        let _ = c;
    }
    /// The transform for type `typ` the called function uses (`TRANSFORM
    /// FOR TYPE`, `get_transform_fromsql`/`get_transform_tosql`): `None`
    /// when it lists no transform for `typ` (and in DO blocks).
    fn transform(&self, _typ: Oid) -> Result<Option<lang::Transform>> {
        Ok(None)
    }
    /// The session's state under `key` (made by `init` on first use; kept
    /// until the session ends): a language's interpreter and caches. Use
    /// [`lang::session_state`].
    fn session_state(
        &self,
        _key: &str,
        _init: &mut dyn FnMut() -> std::rc::Rc<dyn Any>,
    ) -> Result<std::rc::Rc<dyn Any>> {
        Err(needs_session())
    }

    // Libraries.

    /// `plain_crypt_verify` (crypt.c): does the stored `shadow_pass` (plain,
    /// MD5 or SCRAM) of `role` match `client_pass`?
    fn plain_crypt_verify(&self, _role: &str, _shadow_pass: &str, _client_pass: &str) -> bool {
        false
    }

    /// Library `name` is loaded in the session (its hooks are active).
    fn library_loaded(&self, _name: &str) -> bool {
        false
    }
    /// Load library `name` into the session if it isn't (`LOAD` without
    /// the privilege check; fmgr's `load_external_function`): what a
    /// library's own functions do so its parameters exist, or a library
    /// relying on another one's.
    fn load_library(&self, _name: &str) -> Result<()> {
        Err(needs_session())
    }
    /// The state under `key` shared by all sessions of the cluster (made
    /// by `init` on first use; kept until shutdown): an extension's
    /// shared memory. Lock what changes inside it.
    fn shared_state(
        &self,
        _key: &str,
        _init: &mut dyn FnMut() -> std::sync::Arc<dyn Any + Send + Sync>,
    ) -> Result<std::sync::Arc<dyn Any + Send + Sync>> {
        Err(needs_session())
    }

    // Injection points (src/backend/utils/misc/injection_point.c), whose
    // callbacks are src/test/modules/injection_points' (`injection_error`,
    // `injection_notice`, `injection_wait`).

    /// `InjectionPointAttach` with `data` bytes of private data; `local`:
    /// it runs only in this session and goes when the session ends
    /// (`INJ_CONDITION_PID`).
    fn injection_point_attach(
        &self,
        _name: &str,
        _library: &str,
        _function: &str,
        _data: usize,
        _local: bool,
    ) -> Result<()> {
        Err(needs_session())
    }
    /// `InjectionPointDetach`: whether it was attached.
    fn injection_point_detach(&self, _name: &str) -> Result<bool> {
        Err(needs_session())
    }
    /// `InjectionPointRun` (a wait ends on a cancel).
    fn injection_point_run(&self, _name: &str, _arg: Option<&str>) -> Result<()> {
        Err(needs_session())
    }
    /// Wake the session waiting in point `name` (`injection_points_wakeup`).
    fn injection_point_wakeup(&self, _name: &str) -> Result<()> {
        Err(needs_session())
    }
    /// `WaitLSNWakeup` for test_wait_lsn.
    fn wait_lsn_wakeup(&self, _mode: &str, _lsn: u64) -> Result<()> {
        Err(needs_session())
    }
    /// Whether backend `pid` waits in `mode` for `lsn` (test_wait_lsn).
    fn wait_lsn_registered(&self, _pid: i32, _mode: &str, _lsn: u64) -> Result<bool> {
        Err(needs_session())
    }
    /// Custom cumulative statistics (`pgstat_register_kind`, simplified to
    /// opaque entries): update entry `key` of kind `kind` under the stats
    /// lock; `f` gets the current value and returns the new one (`None`
    /// drops the entry). Entries are written to the stats file at a clean
    /// shutdown and lost after a crash.
    fn custom_stat_update(&self, _kind: &str, _key: &str, _f: &mut StatUpdate) -> Result<()> {
        Err(needs_session())
    }
    /// The entry `key` of custom statistics kind `kind`.
    fn custom_stat_get(&self, _kind: &str, _key: &str) -> Result<Option<Vec<u8>>> {
        Err(needs_session())
    }
    /// When all statistics were last discarded after a crash (a
    /// timestamptz; 0: never), for fixed-amount kinds' reset time.
    fn custom_stats_reset_time(&self) -> Result<i64> {
        Err(needs_session())
    }
    /// `GetCurrentTransactionId`: the transaction's xid, assigning one.
    fn current_xid(&self) -> Result<u32> {
        Err(needs_session())
    }
    /// `MultiXactIdCreateFromMembers`: a multixact of `members` (xid,
    /// status 0 = FOR KEY SHARE .. 5 = UPDATE).
    fn multixact_create(&self, _members: &[(u32, u8)]) -> Result<u32> {
        Err(needs_session())
    }
    /// `GetMultiXactIdMembers`, reading the SLRU (xid, status).
    fn multixact_members(&self, _multi: u32) -> Result<Vec<(u32, u8)>> {
        Err(needs_session())
    }
    /// `InjectionPointList`: name, library, function.
    fn injection_point_list(&self) -> Result<Vec<[String; 3]>> {
        Err(needs_session())
    }
    /// Tests: backend `pid` dies as if `kill -<signo>`ed (3 or 9), so the
    /// server runs its crash restart. Sessions are threads, so TAP tests
    /// can't signal one (DEVIATIONS.md). false: no such backend (or a
    /// build without injection points).
    fn kill_backend(&self, _pid: i32, _signo: i32) -> Result<bool> {
        Err(needs_session())
    }

    // Foreign-data wrappers ([`fdw`]).

    /// The options of column `attnum` of foreign table `relid`
    /// (`GetForeignColumnOptions`).
    fn fdw_column_options(&self, _relid: Oid, _attnum: i16) -> Result<fdw::Options> {
        Err(needs_session())
    }
    /// `GetUserMapping` of the current user (or PUBLIC) on `server`;
    /// `None`: there is none.
    fn user_mapping(&self, _server: Oid) -> Result<Option<fdw::UserMapping>> {
        Err(needs_session())
    }
    /// `has_privs_of_role(GetUserId(), role)` of the role named `role`.
    fn has_privs_of_role(&self, _role: &str) -> Result<bool> {
        Err(needs_session())
    }
    /// `ProcessCopyOptions(is_from = true)`: COPY FROM's checks of
    /// `options` (a validator's), without a relation.
    fn check_copy_options(&self, _options: &[fdw::CopyOption]) -> Result<()> {
        Err(needs_session())
    }
    /// `BeginCopyFrom` of table `relid`'s columns (generated ones left out)
    /// from `source` with COPY's `options` (and `convert_selectively`).
    fn copy_from(
        &self,
        _relid: Oid,
        _source: &fdw::CopySource,
        _options: &[fdw::CopyOption],
    ) -> Result<fdw::CopyFrom> {
        Err(needs_session())
    }
    /// `NextCopyFrom` (checking for interrupts); an error carries COPY's
    /// line context.
    fn copy_from_next(&self, _rd: &mut fdw::CopyFrom) -> Result<fdw::CopyNext> {
        Err(needs_session())
    }
    /// The `REJECT_LIMIT` check after a skipped row.
    fn copy_from_check_reject_limit(&self, _rd: &mut fdw::CopyFrom) -> Result<()> {
        Err(needs_session())
    }
    /// `EndCopyFrom`: the NOTICE of rows `ON_ERROR ignore` skipped, a
    /// failed program's error.
    fn copy_from_end(&self, _rd: fdw::CopyFrom) -> Result<()> {
        Err(needs_session())
    }
    /// The [`fdw::ForeignTable`] view of foreign table `relid`.
    fn foreign_table(&self, _relid: Oid) -> Result<fdw::ForeignTable> {
        Err(needs_session())
    }
    /// `GetForeignServer` (`None`: no such server).
    fn foreign_server(&self, _oid: Oid) -> Result<Option<fdw::Server>> {
        Err(needs_session())
    }
    /// `GetForeignServerByName`.
    fn foreign_server_by_name(&self, _name: &str) -> Result<Option<fdw::Server>> {
        Err(needs_session())
    }
    /// `GetUserMapping(user, server)` (falling back to PUBLIC's).
    fn user_mapping_for(&self, _user: Oid, _server: Oid) -> Result<Option<fdw::UserMapping>> {
        Err(needs_session())
    }
    /// The user mapping with OID `umid`, if it still exists.
    fn user_mapping_by_id(&self, _umid: Oid) -> Result<Option<fdw::UserMapping>> {
        Err(needs_session())
    }

    // Catalog lookups (syscache) and session facts.

    /// Run `f` with the session showing wait event `name` of type `ty`
    /// in `pg_stat_activity` (`pgstat_report_wait_start`, `_end`); an
    /// unknown event shows none.
    fn wait_event(&self, _ty: &str, _name: &str, f: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        f()
    }

    /// `GetUserId()`.
    fn current_user(&self) -> Oid {
        0
    }
    /// A role's name (`GetUserNameFromId`).
    fn role_name(&self, _role: Oid) -> Option<String> {
        None
    }
    /// The current database's name.
    fn database_name(&self) -> String {
        String::new()
    }
    /// `MyDatabaseId`.
    fn database_oid(&self) -> Oid {
        0
    }
    /// `MyProcPid`.
    fn backend_pid(&self) -> i32 {
        0
    }
    /// `MyStartTimestamp`: when the session started (a timestamptz).
    fn session_start(&self) -> i64 {
        0
    }
    /// The session's environment variable `name` (libpq's `PG*` defaults).
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }
    /// Set the session's environment variable `name` ([`Cx::env_var`]).
    fn set_env_var(&self, _name: &str, _value: &str) {}
    /// Whether backend `pid` still exists (`kill(pid, 0)`); false with no
    /// session.
    fn process_alive(&self, _pid: i32) -> bool {
        false
    }
    /// `GetCurrentTransactionNestLevel() - 1`: 0 in the top-level
    /// transaction, 1 in its first savepoint, ...
    fn xact_nest_level(&self) -> u32 {
        0
    }
    /// `XactReadOnly`.
    fn xact_read_only(&self) -> bool {
        false
    }
    /// `CHECK_FOR_INTERRUPTS`: the statement's cancel error, if it was
    /// canceled.
    fn check_for_interrupts(&self) -> Result<()> {
        Ok(())
    }
    /// A language caught a query cancel in an exception block
    /// (`PG_CATCH` + `FlushErrorState`): a query cancel's pending flag is
    /// consumed so the handler can run. True if the cancel was the
    /// statement timeout (the error then says so).
    fn cancel_caught(&self) -> bool {
        false
    }
    /// A function's name, schema and volatility.
    fn proc_info(&self, _oid: Oid) -> Option<fdw::Proc> {
        None
    }
    /// An operator's name, schema and function.
    fn operator_info(&self, _oid: Oid) -> Option<fdw::Operator> {
        None
    }
    /// `getExtensionOfObject(class, oid)` (`None`: not an extension's).
    fn extension_of(&self, _class: Oid, _oid: Oid) -> Option<Oid> {
        None
    }
    /// `get_extension_oid` (`None`: not installed).
    fn extension_oid(&self, _name: &str) -> Option<Oid> {
        None
    }
    /// A type's default btree `<` and `>` operators (`lookup_type_cache`'s
    /// `lt_opr`, `gt_opr`; 0 without).
    fn type_sort_ops(&self, _typ: Oid) -> (Oid, Oid) {
        (0, 0)
    }
    /// `format_type_extended` with the typmod given; `qualify`:
    /// `FORMAT_TYPE_FORCE_QUALIFY` (else qualified outside pg_catalog).
    fn format_type_extended(&self, typ: Oid, typmod: i32, _qualify: bool) -> String {
        self.format_type(typ, typmod)
    }
    /// The output of `d` as a server reads it back the same anywhere
    /// (`set_transmission_modes`: DateStyle ISO, IntervalStyle postgres,
    /// extra_float_digits 3).
    fn type_output_portable(&self, typ: Oid, d: &Datum) -> Result<String> {
        self.type_output(typ, d)
    }
}

// --- value helpers ---

/// Arrays (`array.c`): decode and encode.
pub mod array {
    use crate::{Datum, Oid, Result, host};

    /// What an array's elements are (`get_typlenbyvalalign` plus the
    /// delimiter).
    #[derive(Clone, Copy, Debug)]
    pub struct Elem {
        pub typ: Oid,
        pub len: i16,
        pub byval: bool,
        pub align: u8,
        pub delim: u8,
    }

    /// `text`'s.
    pub const TEXT: Elem = Elem {
        typ: 25,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };

    /// An array taken apart: dimensions, lower bounds, the items in row-major
    /// order (`None`: NULL).
    #[derive(Clone, Debug)]
    pub struct Array {
        pub elemtype: Oid,
        pub dims: Vec<i32>,
        pub lbounds: Vec<i32>,
        pub items: Vec<Option<Datum>>,
    }

    impl Array {
        /// A one-dimensional array with lower bound 1 (no dimensions when
        /// `items` is empty).
        pub fn from_items(elemtype: Oid, items: Vec<Option<Datum>>) -> Array {
            let n = items.len() as i32;
            Array {
                elemtype,
                dims: if n == 0 { vec![] } else { vec![n] },
                lbounds: if n == 0 { vec![] } else { vec![1] },
                items,
            }
        }
        pub fn ndim(&self) -> usize {
            self.dims.len()
        }
        /// `deconstruct_array` of an array datum's bytes.
        pub fn decode(b: &[u8], e: &Elem) -> Result<Array> {
            let a = types::array::Array::decode(b, &host::elem(e)).map_err(host::error)?;
            Ok(Array {
                elemtype: a.elemtype,
                dims: a.dims,
                lbounds: a.lbounds,
                items: a
                    .items
                    .iter()
                    .map(|d| d.as_ref().map(host::datum))
                    .collect(),
            })
        }
        /// `construct_md_array`.
        pub fn encode(&self, e: &Elem) -> Datum {
            let a = types::array::Array {
                elemtype: self.elemtype,
                dims: self.dims.clone(),
                lbounds: self.lbounds.clone(),
                items: (self.items.iter().cloned())
                    .map(|d| d.map(host::host_datum))
                    .collect(),
            };
            host::datum(&a.encode(&host::elem(e)))
        }
    }
}

/// Message digests.
pub mod digest {
    pub fn md5(m: &[u8]) -> [u8; 16] {
        types::digest::md5(m)
    }
    pub fn sha224(m: &[u8]) -> Vec<u8> {
        types::digest::sha224(m)
    }
    pub fn sha256(m: &[u8]) -> Vec<u8> {
        types::digest::sha256(m)
    }
    pub fn sha384(m: &[u8]) -> Vec<u8> {
        types::digest::sha384(m)
    }
    pub fn sha512(m: &[u8]) -> Vec<u8> {
        types::digest::sha512(m)
    }
}

/// Strong random bytes and random UUIDs.
pub mod uuid {
    use crate::{Result, host};

    /// `pg_strong_random`: fill `buf`.
    pub fn strong_random(buf: &mut [u8]) -> Result<()> {
        types::uuid::strong_random(buf).map_err(host::error)
    }
    /// `gen_random_uuid`: a version 4 UUID.
    pub fn gen_random_uuid() -> Result<[u8; 16]> {
        types::uuid::gen_random_uuid().map_err(host::error)
    }
}

/// Encodings.
pub mod mb {
    use crate::{Result, host};

    /// `pg_verifymbstr`: `s` is valid in encoding `enc` (`"UTF8"`), else
    /// upstream's `invalid byte sequence` error.
    pub fn verify(enc: &str, s: &[u8]) -> Result<()> {
        types::mb::verify(enc, s).map_err(host::error)
    }

    /// `pg_char_to_encoding`: the id of an encoding name or alias, -1 if
    /// unknown.
    pub fn encoding_by_name(name: &str) -> i32 {
        types::mb::encoding_by_name(name)
    }

    /// `pg_encoding_to_char`: the canonical name of an encoding id.
    pub fn encoding_name(enc: i32) -> &'static str {
        types::mb::encoding_name(enc)
    }

    /// `PG_VALID_BE_ENCODING`.
    pub fn valid_server_encoding(enc: i32) -> bool {
        types::mb::valid_server_encoding(enc)
    }

    /// Whether conversions to and from `enc` (canonical name) exist.
    pub fn supported(enc: &str) -> bool {
        types::mb::supported(enc)
    }

    /// `pg_encoding_mblen`: the length of the character at the start of `s`.
    pub fn encoding_mblen(enc: &str, s: &[u8]) -> usize {
        types::mb::encoding_mblen(enc, s)
    }

    /// The length of the valid prefix of `s` in `enc`.
    pub fn valid_prefix(enc: &str, s: &[u8]) -> usize {
        types::mb::valid_prefix(enc, s)
    }

    /// The `invalid byte sequence` error for the start of `s`.
    pub fn invalid_encoding(enc: &str, s: &[u8]) -> crate::Error {
        host::error(types::mb::invalid_encoding(enc, s))
    }

    /// `pg_do_encoding_conversion`'s core: `s` from `src` to `dst`
    /// (canonical names); returns the input bytes converted and the result.
    /// With `no_error`, stops at the first bad character instead of failing.
    pub fn convert(src: &str, dst: &str, s: &[u8], no_error: bool) -> Result<(usize, Vec<u8>)> {
        host::result(types::mb::convert_buf(src, dst, s, no_error))
    }

    /// `pg_mb2wchar`.
    pub fn mb2wchar(enc: &str, s: &[u8]) -> Vec<u32> {
        types::mb::mb2wchar(enc, s)
    }

    /// `pg_wchar2mb`.
    pub fn wchar2mb(enc: &str, w: &[u32]) -> Vec<u8> {
        types::mb::wchar2mb(enc, w)
    }
}

/// `pglz_compress` / `pglz_decompress` (common/pg_lzcompress.c).
pub mod pglz {
    /// `None`: the input is not compressible.
    pub fn compress(src: &[u8]) -> Option<Vec<u8>> {
        types::pglz::compress(src)
    }

    pub fn decompress(src: &[u8], rawsize: usize, check_complete: bool) -> Option<Vec<u8>> {
        types::pglz::decompress(src, rawsize, check_complete)
    }
}

/// Value helpers matching upstream's (hashfn.c, varstr_cmp, ...).
pub mod util {
    use crate::{Datum, Result, host};
    use std::cmp::Ordering;

    /// `parse_bool`: `on`/`off`, `true`/`false`, `yes`/`no`, `1`/`0` and
    /// their unique prefixes.
    pub fn parse_bool(s: &str) -> Option<bool> {
        types::parse_bool(s)
    }
    /// `errcode_for_file_access`: the SQLSTATE of a file error.
    pub fn errcode_for_file_access(e: &std::io::Error) -> crate::SqlState {
        use crate::sqlstate;
        use std::io::ErrorKind as K;
        if matches!(e.raw_os_error(), Some(20 | 21)) {
            return sqlstate::WRONG_OBJECT_TYPE;
        }
        match e.kind() {
            K::NotFound => sqlstate::UNDEFINED_FILE,
            K::PermissionDenied => sqlstate::INSUFFICIENT_PRIVILEGE,
            K::AlreadyExists => sqlstate::DUPLICATE_FILE,
            _ => sqlstate::IO_ERROR,
        }
    }
    /// `strerror` of a file error (the `%m` argument).
    pub fn strerror(e: &std::io::Error) -> String {
        let s = e.to_string();
        match s.find(" (os error") {
            Some(i) => s[..i].to_string(),
            None => s,
        }
    }
    /// `hash_bytes`.
    pub fn hash_bytes(k: &[u8]) -> u32 {
        types::hashfn::hash_bytes(k)
    }
    /// `hash_bytes_extended`.
    pub fn hash_bytes_extended(k: &[u8], seed: u64) -> u64 {
        types::hashfn::hash_bytes_extended(k, seed)
    }
    /// libc `strcoll` order of the database's libc collation.
    pub fn libc_strcoll(a: &[u8], b: &[u8]) -> Ordering {
        types::libc_collate::compare_bytes(a, b)
    }
    /// `varstr_cmp` under the C collation.
    pub fn text_cmp(a: &[u8], b: &[u8]) -> Ordering {
        types::text_cmp(a, b)
    }
    /// `quote_literal_cstr`: `'...'` (`E'...'` with backslashes), for SQL
    /// built for [`Cx::query`](crate::Cx::query).
    pub fn quote_literal(s: &[u8]) -> Vec<u8> {
        types::quote_literal(s)
    }
    /// `str_tolower` under the C collation (text search's `lowerstr`).
    pub fn str_tolower(s: &[u8]) -> Vec<u8> {
        types::tsearch::str_tolower(s)
    }
    /// C `bsearch`: the index of an element `cmp` finds equal (0).
    pub fn c_bsearch<T>(v: &[T], cmp: impl Fn(&T) -> i32) -> Option<usize> {
        types::tsearch::c_bsearch(v, cmp)
    }
    /// `check_stack_depth`: the `stack depth limit exceeded` error when
    /// recursion went too deep.
    pub fn check_stack_depth() -> Result<()> {
        errors::stack::check_stack_depth().map_err(host::error)
    }
    /// The bytes as UTF-8, else upstream's `invalid byte sequence` error.
    pub fn verify_utf8(b: &[u8]) -> Result<&str> {
        types::verify_utf8(b).map_err(host::error)
    }
    /// A one-dimensional `text[]` from items (`None`: NULL element).
    pub fn text_array(items: Vec<Option<Vec<u8>>>) -> Result<Datum> {
        types::regexp::text_array(items)
            .map(|d| host::datum(&d))
            .map_err(host::error)
    }
    /// `pg_qsort`: upstream's sort order for equal keys (picksplit).
    pub fn pg_qsort<T>(v: &mut [T], cmp: &mut dyn FnMut(&T, &T) -> i32) {
        types::tsearch::pg_qsort(v, cmp)
    }
}

/// The server's built-in functions, by `prosrc` name (`btint4cmp`):
/// btree_gin's cross-type comparisons.
pub mod builtin {
    use crate::{Datum, Result, datetime, host};

    /// A strict built-in function.
    #[derive(Clone, Copy)]
    pub struct Builtin(Kind);

    #[derive(Clone, Copy)]
    enum Kind {
        Plain(types::Builtin),
        /// Reads the session's date/time settings.
        Dt(types::BuiltinCx),
    }

    impl Builtin {
        /// The built-in named `prosrc`, if the server has it as a strict
        /// function of plain values.
        pub fn lookup(prosrc: &str) -> Option<Builtin> {
            (types::builtin(prosrc).map(Kind::Plain))
                .or_else(|| types::builtin_cx(prosrc).map(Kind::Dt))
                .map(Builtin)
        }
        /// Call it; `dt` is what the session's date/time settings would be.
        pub fn call(&self, args: &[Datum], dt: &datetime::Config) -> Result<Datum> {
            let a: Vec<types::Datum> = args.iter().cloned().map(host::host_datum).collect();
            let r = match self.0 {
                Kind::Plain(f) => f(&a),
                Kind::Dt(f) => f(&a, &dt.0),
            };
            host::result(r).map(|d| host::datum(&d))
        }
    }
}

/// Floating point I/O and order (float.c).
pub mod float {
    use crate::{Result, host};
    use std::cmp::Ordering;

    /// `float8in_internal`: a float8 from the start of `s` (`typname` and
    /// `orig` for errors) and the bytes it used.
    pub fn float8in_internal(s: &str, typname: &str, orig: &str) -> Result<(f64, usize)> {
        host::result(types::float8in_internal(s, typname, orig))
    }
    /// `float4in`.
    pub fn float4in(s: &str) -> Result<f32> {
        host::result(types::float4in(s))
    }
    /// `float8out_internal` with `extra_float_digits`.
    pub fn float8out(v: f64, extra_float_digits: i32) -> String {
        types::float8out(v, extra_float_digits)
    }
    /// printf `%.*g`.
    pub fn fmt_g(v: f64, prec: usize) -> String {
        errors::fmt_g(v, prec)
    }
    /// `float8_cmp_internal`: NaN sorts last.
    pub fn float8_cmp(a: f64, b: f64) -> Ordering {
        types::float8_cmp(a, b)
    }
    /// `float4_cmp_internal`.
    pub fn float4_cmp(a: f32, b: f32) -> Ordering {
        types::float4_cmp(a, b)
    }
}

/// JSON text helpers (json.c).
pub mod json {
    /// `escape_json`: `s` as a quoted JSON string, appended to `out`.
    pub fn escape_json(out: &mut String, s: &str) {
        types::json::lex::escape_json(out, s)
    }
    /// `IsValidJsonNumber`.
    pub fn is_valid_json_number(s: &str) -> bool {
        types::json::lex::is_valid_json_number(s)
    }
}

/// jsonb values: build one and encode it.
pub mod jsonb {
    use crate::{Datum, Result, host};

    /// A jsonb value (`JsonbValue`).
    #[derive(Clone, Debug, PartialEq)]
    pub enum Jv {
        Null,
        String(String),
        /// A `numeric` datum's bytes ([`numeric_in`](crate::numeric::numeric_in)).
        Numeric(Vec<u8>),
        Bool(bool),
        Array(Vec<Jv>),
        Object(Vec<(String, Jv)>),
    }

    // ponytail: recursive conversion; fine for the shallow values extensions build
    fn host_jv(v: &Jv) -> types::jsonb::Jv {
        use types::jsonb::Jv as H;
        match v {
            Jv::Null => H::Null,
            Jv::String(s) => H::String(s.clone()),
            Jv::Numeric(n) => H::Numeric(n.clone()),
            Jv::Bool(b) => H::Bool(*b),
            Jv::Array(a) => H::Array(a.iter().map(host_jv).collect()),
            Jv::Object(o) => H::Object(o.iter().map(|(k, v)| (k.clone(), host_jv(v))).collect()),
        }
    }

    /// The `jsonb` datum of `v` (keys sorted and deduplicated as jsonb does).
    pub fn to_datum(v: &Jv) -> Result<Datum> {
        host::result(types::jsonb::to_datum(&host_jv(v))).map(|d| host::datum(&d))
    }
}

/// `numeric` values (bytes of the datum).
pub mod numeric {
    use crate::{Result, host};
    use std::cmp::Ordering;

    /// `numeric_in` with typmod `typmod` (-1: none).
    pub fn numeric_in(s: &str, typmod: i32) -> Result<Vec<u8>> {
        host::result(types::numeric_in(s, typmod))
    }

    /// `cmp_numerics`.
    pub fn numeric_cmp(a: &[u8], b: &[u8]) -> Ordering {
        types::numeric_cmp(a, b)
    }
}

/// `bit`/`bit varying` values (bytes of the datum).
pub mod varbit {
    use crate::{Result, host};

    /// `bit_in`/`varbit_in`.
    pub fn varbit_in(s: &str, typmod: i32) -> Result<Vec<u8>> {
        host::result(types::varbit::varbit_in(s, typmod))
    }
    /// `bit_cmp`.
    pub fn bitcmp(a: &[u8], b: &[u8]) -> i32 {
        types::varbit::bitcmp(a, b)
    }
}

/// `inet`/`cidr` values (bytes of the datum).
pub mod network {
    use crate::{Result, host};

    /// `inet_in`.
    pub fn inet_in(s: &str) -> Result<Vec<u8>> {
        host::result(types::network::inet_in(s))
    }
}

/// Unicode character properties and case mapping (`unicode_case.c`,
/// `unicode_category.c`).
pub mod unicode {
    /// `pg_u_isalnum(c, posix)`.
    pub fn isalnum(c: u32, posix: bool) -> bool {
        types::unicode_case::isalnum(c, posix)
    }
    /// `unicode_strfold` of UTF-8 text (`full`: full case folding).
    pub fn fold(s: &[u8], full: bool) -> Vec<u8> {
        types::unicode_case::convert(s, types::unicode_case::Kind::Fold, full)
    }
}

/// Geometric values.
pub mod geo {
    use crate::{Datum, Result, host};

    /// `point`.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Point {
        pub x: f64,
        pub y: f64,
    }

    impl Point {
        /// A `point` datum's bytes.
        pub fn from_bytes(b: &[u8]) -> Point {
            let p = types::geo::Point::from_bytes(b);
            Point { x: p.x, y: p.y }
        }
        /// The `point` datum.
        pub fn datum(&self) -> Datum {
            let mut v = Vec::with_capacity(16);
            v.extend(self.x.to_le_bytes());
            v.extend(self.y.to_le_bytes());
            Datum::from_bytes(v)
        }
        fn host(self) -> types::geo::Point {
            types::geo::Point {
                x: self.x,
                y: self.y,
            }
        }
    }

    /// The points of a `path` datum's bytes.
    pub fn path_points(b: &[u8]) -> Vec<Point> {
        let p = types::geo::Path::from_bytes(b).p;
        p.iter().map(|p| Point { x: p.x, y: p.y }).collect()
    }

    fn seg(s: [Point; 2]) -> types::geo::Lseg {
        types::geo::Lseg {
            p: [s[0].host(), s[1].host()],
        }
    }

    /// `lseg_intersect`.
    pub fn lseg_intersect(a: [Point; 2], b: [Point; 2]) -> Result<bool> {
        host::result(types::geo::lseg_intersect(seg(a), seg(b)))
    }

    /// `lseg_interpt`: the point the segments meet at.
    pub fn lseg_interpt(a: [Point; 2], b: [Point; 2]) -> Result<Option<Point>> {
        let p = host::result(types::geo::lseg_interpt(seg(a), seg(b)))?;
        Ok(p.map(|p| Point { x: p.x, y: p.y }))
    }

    /// `point_distance`.
    pub fn point_distance(a: Point, b: Point) -> Result<f64> {
        host::result(types::geo::point_distance(a.host(), b.host()))
    }
}

// --- operator classes ---

/// GIN operator classes.
pub mod gin {
    use crate::{Datum, Result};
    use std::any::Any;

    // searchMode
    pub const SEARCH_MODE_DEFAULT: i32 = 0;
    pub const SEARCH_MODE_INCLUDE_EMPTY: i32 = 1;
    pub const SEARCH_MODE_ALL: i32 = 2;

    /// What extractQuery returns: the entries to look up (`None` = a NULL
    /// key), which of them are partial matches, the search mode, and
    /// whatever the consistent function needs besides the check array.
    pub struct GinQuery {
        pub entries: Vec<Option<Datum>>,
        pub partial: Vec<bool>,
        pub search_mode: i32,
        pub extra: Box<dyn Any + Send + Sync>,
    }

    /// An opclass's support functions 2-4 and 5.
    pub trait GinOpclass: Send + Sync {
        /// extractValue: the keys of an indexed value (`None` = NULL key).
        fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>>;
        /// extractQuery for operator strategy `strategy`.
        fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery>;
        /// [`extract_query`](Self::extract_query) for opclasses whose
        /// conversions read the session's TimeZone (btree_gin); index scans
        /// call this one.
        fn extract_query_dt(
            &self,
            q: &Datum,
            strategy: u16,
            dt: &crate::datetime::Config,
        ) -> Result<GinQuery> {
            let _ = dt;
            self.extract_query(q, strategy)
        }
        /// consistent: may a row whose keys include exactly the entries with
        /// `check[i]` set match?
        fn consistent(&self, q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool>;
        /// comparePartial of query entry `i` and index key `key`: 0 match,
        /// < 0 go on, > 0 stop.
        fn compare_partial(
            &self,
            q: &GinQuery,
            i: usize,
            key: &Datum,
            strategy: u16,
        ) -> Result<i32> {
            let _ = (q, i, key, strategy);
            Ok(1)
        }
    }
}

/// GiST operator classes. Keys are the stored (compressed) values; `leaf`
/// is `GIST_LEAF(entry)`.
pub mod gist {
    use crate::{Datum, Oid, Result, sqlstate};
    use std::cmp::Ordering;

    /// What picksplit returns (`GIST_SPLITVEC`): 1-based entry numbers for
    /// each side and the union keys.
    #[derive(Clone, Debug)]
    pub struct Split {
        pub left: Vec<u16>,
        pub right: Vec<u16>,
        pub ldatum: Datum,
        pub rdatum: Datum,
    }

    /// An opclass's GiST support functions.
    pub trait GistOpclass: Send + Sync {
        /// Has a compress proc (support 3): `gistcanreturn` needs to know.
        fn has_compress(&self) -> bool {
            false
        }
        /// compress: the key to store for value `v` (`leaf`: `leafkey`).
        fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
            let _ = leaf;
            Ok(v.clone())
        }
        /// decompress (support 4).
        fn decompress(&self, k: &Datum) -> Result<Datum> {
            Ok(k.clone())
        }
        /// union (support 2) of at least two keys.
        fn union(&self, keys: &[&Datum]) -> Result<Datum>;
        /// penalty (support 5) of adding `add` under `orig`.
        fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32>;
        /// picksplit (support 6) of `keys` (entry `i + 1` is `keys[i]`).
        fn picksplit(&self, keys: &[Datum]) -> Result<Split>;
        /// same (support 7).
        fn same(&self, a: &Datum, b: &Datum) -> Result<bool>;
        /// consistent (support 1): (may match, recheck).
        fn consistent(
            &self,
            key: &Datum,
            query: &Datum,
            strategy: u16,
            subtype: Oid,
            leaf: bool,
        ) -> Result<(bool, bool)>;
        fn has_distance(&self) -> bool {
            false
        }
        /// distance (support 8): (distance, recheck).
        fn distance(
            &self,
            key: &Datum,
            query: &Datum,
            strategy: u16,
            subtype: Oid,
            leaf: bool,
        ) -> Result<(f64, bool)> {
            let _ = (key, query, subtype, leaf);
            Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unrecognized strategy number: %d", strategy as i32
            ))
        }
        fn has_fetch(&self) -> bool {
            false
        }
        /// fetch (support 9): the original value of a leaf key.
        fn fetch(&self, key: &Datum) -> Result<Datum> {
            Ok(key.clone())
        }
        /// Has a sortsupport proc (support 11): CREATE INDEX sorts.
        fn has_sortsupport(&self) -> bool {
            false
        }
        /// The sortsupport comparator.
        fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
            let _ = (a, b);
            Ok(Ordering::Equal)
        }
    }

    /// Integer opclass option `name` (`siglen=12` in the column's options).
    pub fn int_option(options: &[String], name: &str) -> Option<usize> {
        options
            .iter()
            .find_map(|o| o.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
    }
}

/// BRIN operator classes: support functions 1-4 (opcinfo, add_value,
/// consistent, union) as one object. A summary is the column's stored
/// values (`BrinValues.bv_values`), of the types `stored_types` gives;
/// the server keeps the all-nulls and has-nulls flags.
pub mod brin {
    use crate::{Datum, Oid, Result};

    pub trait BrinOpclass: Send + Sync {
        /// opcinfo: the stored values' types for indexed type `typ`.
        fn stored_types(&self, typ: Oid) -> Vec<Oid>;
        /// add_value: fold `v` into `summary` (`None`: no value yet;
        /// set it). Whether the summary changed.
        fn add_value(&self, summary: &mut Option<Vec<Datum>>, v: &Datum) -> Result<bool>;
        /// consistent for one scan key: may the range hold a match?
        fn consistent(
            &self,
            summary: &[Datum],
            strategy: u16,
            subtype: Oid,
            query: &Datum,
        ) -> Result<bool>;
        /// union: fold summary `b` into `a`.
        fn union(&self, a: &mut Vec<Datum>, b: &[Datum]) -> Result<()>;
    }
}

// --- functions and registration ---

pub type StrictFn = fn(&[Datum]) -> Result<Datum>;
pub type CxFn = fn(&dyn Cx, &[Option<Datum>]) -> Result<Option<Datum>>;
/// The rows a set-returning function produces (one `Vec` per row, a datum
/// per result column): `funcapi.h`'s value-per-call protocol as an iterator.
pub type Rows = Box<dyn Iterator<Item = Result<Vec<Option<Datum>>>>>;
/// A set-returning function: rows of its result columns.
/// A custom statistics entry's update: old value in, new value out.
pub type StatUpdate<'a> = dyn FnMut(Option<&[u8]>) -> Option<Vec<u8>> + 'a;
pub type CxSetFn = fn(&dyn Cx, &[Option<Datum>]) -> Result<Rows>;
pub type GinFn = fn(&dyn Cx) -> Result<Box<dyn gin::GinOpclass>>;
/// With the column's opclass options (`name=value`).
pub type GistFn = fn(&dyn Cx, &[String]) -> Result<Arc<dyn gist::GistOpclass>>;
/// What a GiST builder that depends on the index itself gets besides the
/// [`Cx`] (btree_gist: penalties scale with the column count, the enum
/// opclass needs the sort order).
pub struct GistBuild<'a> {
    /// The column's opclass options (`name=value`).
    pub options: &'a [String],
    /// Number of columns of the index.
    pub natts: usize,
    /// `(enum oid, pg_enum.enumsortorder)` of the indexed column's enum
    /// type; filled only for the support function `gbt_enum_consistent`.
    pub enum_order: &'a [(Oid, f32)],
}
pub type GistIndexFn = fn(&dyn Cx, &GistBuild) -> Result<Arc<dyn gist::GistOpclass>>;
/// Builds a BRIN opclass, with the column's opclass options (`name=value`).
pub type BrinFn = fn(&dyn Cx, &[String]) -> Result<Arc<dyn brin::BrinOpclass>>;
/// Builds a subscripting handler (registered under the handler's symbol).
pub type SubscriptFn = fn() -> Arc<dyn Subscripting>;
/// A trigger function: the row the trigger manager is to use (`None`:
/// skip the operation; ignored for AFTER triggers).
pub type TriggerFn = fn(&dyn Cx, &TriggerData) -> Result<Option<Vec<Option<Datum>>>>;

/// What a C symbol of an extension's script is.
#[derive(Clone, Copy)]
pub enum Function {
    Strict(StrictFn),
    WithCx(CxFn),
    /// Like `WithCx`, returning rows (`proretset`, or OUT parameters).
    WithCxSet(CxSetFn),
    /// A GIN opclass, under its extractValue (support 2) symbol.
    Gin(GinFn),
    /// A GiST opclass, under its consistent (support 1) symbol.
    Gist(GistFn),
    /// Like `Gist`, with the index's shape ([`GistBuild`]).
    GistIndexed(GistIndexFn),
    /// A subscripting handler function (`typsubscript`).
    Subscript(SubscriptFn),
    /// A text search template's init function (`pg_ts_template.tmplinit`):
    /// dictionary options to the initialized dictionary, whose lexize is a
    /// [`tsearch::TemplateDict`]. Register the template's lexize symbol as
    /// a `Strict` stub (only the server calls it).
    TsInit(tsearch::TemplateInit),
    /// A trigger function (`RETURNS trigger`).
    Trigger(TriggerFn),
    /// An index access method's handler (`RETURNS index_am_handler`).
    IndexAm(&'static dyn indexam::IndexAm),
    /// A procedural language, under the symbols of its call handler
    /// (`RETURNS language_handler`), inline handler and validator.
    Language(&'static dyn lang::Language),
    /// A foreign-data wrapper's handler (`RETURNS fdw_handler`).
    Fdw(&'static dyn fdw::Fdw),
    /// A table-sample method's handler (`RETURNS tsm_handler`).
    TableSample(&'static dyn tablesample::TableSampleMethod),
    /// A transform's from-SQL function (`(internal) RETURNS internal`).
    FromSql(lang::FromSqlFn),
    /// A transform's to-SQL function (`(internal) RETURNS type`).
    ToSql(lang::ToSqlFn),
    /// An operator's restriction estimator (`RESTRICT =`).
    RestrictSel(planner::RestrictSelFn),
    /// An operator's join estimator (`JOIN =`).
    JoinSel(planner::JoinSelFn),
    /// A planner support function (`SUPPORT`).
    Support(&'static dyn planner::SupportFunction),
    /// A BRIN opclass, under its opcinfo (support 1) symbol; register
    /// support 2-4 as `Strict` stubs.
    Brin(BrinFn),
    /// A type's ANALYZE function (`ANALYZE =`).
    TypAnalyze(&'static dyn planner::TypAnalyze),
    /// A logical decoding output plugin, under `_PG_output_plugin_init`.
    OutputPlugin(&'static dyn decoding::OutputPlugin),
}

/// The symbols of one library, for one database.
pub struct Registry {
    db: Database,
    funcs: Vec<(&'static str, Function)>,
    hooks: hooks::Hooks,
}

impl Registry {
    pub fn database(&self) -> Database {
        self.db
    }

    pub fn add(&mut self, symbol: &'static str, f: impl Into<Function>) {
        self.funcs.push((symbol, f.into()));
    }

    /// A table of [`Function::Strict`] symbols.
    pub fn strict(&mut self, table: &[(&'static str, StrictFn)]) {
        for (s, f) in table {
            self.add(s, Function::Strict(*f));
        }
    }

    /// A table of [`Function::WithCx`] symbols.
    pub fn with_cx(&mut self, table: &[(&'static str, CxFn)]) {
        for (s, f) in table {
            self.add(s, Function::WithCx(*f));
        }
    }
}

/// A linked extension library.
#[derive(Clone, Copy)]
pub struct Library {
    /// `MODULE_PATHNAME`'s file stem.
    pub name: &'static str,
    pub register: fn(&mut Registry),
}

/// The library's file name without directory and extension
/// (`$libdir/citext.so` is `citext`).
pub fn library_stem(lib: &str) -> &str {
    let file = lib.rsplit('/').next().unwrap_or(lib);
    file.split('.').next().unwrap_or(file)
}

/// The libraries linked into a build, each registered once: the host
/// assembles the list (Cargo features: the server's contrib, an
/// out-of-tree extension crate) and hands it down behind an `Arc`.
#[derive(Default)]
pub struct Libraries {
    libs: Vec<Library>,
    /// What each library registers besides its symbols (database-independent).
    hooks: Vec<hooks::Hooks>,
    /// Each library's symbols, by the database facts they were registered for.
    symbols: Mutex<HashMap<Database, Symbols>>,
}

type Symbols = Arc<[HashMap<&'static str, Function>]>;

impl Libraries {
    pub fn new(libs: impl IntoIterator<Item = Library>) -> Self {
        let libs: Vec<Library> = libs.into_iter().collect();
        let regs: Vec<Registry> = libs
            .iter()
            .map(|l| register(l, Database::default()))
            .collect();
        let hooks = regs.iter().map(|r| r.hooks.clone()).collect();
        let syms = regs.into_iter().map(|r| symbols(r.funcs)).collect();
        Libraries {
            libs,
            hooks,
            symbols: Mutex::new(HashMap::from([(Database::default(), syms)])),
        }
    }

    fn index(&self, probin: &str) -> Option<usize> {
        let stem = library_stem(probin);
        self.libs.iter().position(|l| l.name == stem)
    }

    /// The library `probin` names.
    pub fn library(&self, probin: &str) -> Option<&Library> {
        Some(&self.libs[self.index(probin)?])
    }

    /// The library `probin` names and what it registers besides its symbols.
    pub fn hooks(&self, probin: &str) -> Option<(&Library, &hooks::Hooks)> {
        let i = self.index(probin)?;
        Some((&self.libs[i], &self.hooks[i]))
    }

    /// Symbol `symbol` of the library `probin` names, in database `db`.
    pub fn lookup(&self, db: Database, probin: &str, symbol: &str) -> Option<Function> {
        let i = self.index(probin)?;
        let syms = {
            let mut m = self.symbols.lock().unwrap_or_else(|e| e.into_inner());
            let reg = || {
                self.libs
                    .iter()
                    .map(|l| symbols(register(l, db).funcs))
                    .collect()
            };
            m.entry(db).or_insert_with(reg).clone()
        };
        syms[i].get(symbol).copied()
    }
}

impl fmt::Debug for Libraries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.libs.iter().map(|l| l.name))
            .finish()
    }
}

fn register(lib: &Library, db: Database) -> Registry {
    let mut r = Registry {
        db,
        funcs: Vec::new(),
        hooks: hooks::Hooks::default(),
    };
    (lib.register)(&mut r);
    r
}

/// A library's symbols; the first registration of a symbol wins.
fn symbols(funcs: Vec<(&'static str, Function)>) -> HashMap<&'static str, Function> {
    let mut m = HashMap::new();
    for (s, f) in funcs {
        m.entry(s).or_insert(f);
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(_: &[Datum]) -> Result<Datum> {
        Ok(Datum::from_i32(1))
    }
    fn two(_: &[Datum]) -> Result<Datum> {
        Ok(Datum::from_i32(2))
    }
    const LIBS: &[Library] = &[Library {
        name: "demo",
        register: |r| {
            let f = if r.database().libc_collate { two } else { one };
            r.add("f", Function::Strict(f));
        },
    }];

    #[test]
    fn lookup_by_probin_and_database() {
        let libs = Libraries::new(LIBS.iter().copied());
        let call = |db, probin| match libs.lookup(db, probin, "f") {
            Some(Function::Strict(f)) => f(&[]).unwrap().as_i32(),
            _ => 0,
        };
        let libc = Database {
            libc_collate: true,
            ..Database::default()
        };
        assert_eq!(call(Database::default(), "$libdir/demo"), 1);
        assert_eq!(call(libc, "demo.so"), 2);
        assert_eq!(call(libc, "other"), 0);
        assert!(libs.lookup(libc, "demo", "g").is_none());
    }

    #[test]
    fn errors_round_trip_through_the_host() {
        // the server's error comes back unchanged, context and all
        let mut e = errors::error!(errors::sqlstate::DIVISION_BY_ZERO, "division by zero");
        e.context = Some(errors::Msg::new("SQL statement \"x\""));
        let x = host::error(e.clone());
        assert_eq!(x.code, sqlstate::DIVISION_BY_ZERO);
        assert_eq!(host::host_error(x), e);
        // an extension's error becomes the server's
        let x = error!(sqlstate::SYNTAX_ERROR, "at \"%s\" %d", "a", 3).hint("Try %s.", args!["b"]);
        let e = host::host_error(x);
        assert_eq!(e.code, errors::sqlstate::SYNTAX_ERROR);
        assert_eq!(e.message.render(), "at \"a\" 3");
        assert_eq!(e.hint.clone().unwrap().render(), "Try b.");
        // context lines follow the server's own; the rest is kept
        let mut s = errors::error!(errors::sqlstate::DIVISION_BY_ZERO, "division by zero");
        s.context = Some(errors::Msg::new("SQL statement \"x\""));
        s.position = Some(3);
        let x = host::error(s).context("lang function \"%s\"", args!["f"]);
        assert_eq!(x.message.render(), "division by zero");
        let e = host::host_error(x);
        assert_eq!(e.position, Some(3));
        let ctx = e.context.clone().unwrap().render();
        assert_eq!(ctx, "SQL statement \"x\"\nlang function \"f\"");
        let x = error!(sqlstate::RAISE_EXCEPTION, "boom")
            .context("a", args![])
            .context("b", args![]);
        assert_eq!(
            host::host_error(x).context.clone().unwrap().render(),
            "a\nb"
        );
    }

    #[test]
    fn datums_share_bytes_with_the_host() {
        let d = types::Datum::from_bytes(b"abc".to_vec());
        let x = host::datum(&d);
        let types::Datum::ByRef(b) = &d else { panic!() };
        assert!(Arc::ptr_eq(x.as_arc().unwrap(), b));
        assert_eq!(host::host_datum(x), d);
        assert_eq!(host::host_datum(Datum::from_i32(-1)).as_i32(), -1);
    }
}
