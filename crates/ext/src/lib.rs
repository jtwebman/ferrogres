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
//! [`lookup`]; `CREATE FUNCTION`'s validator and `LOAD` use the same.
//! A registry is built for one database ([`Registry::database`]): what
//! depends on fixed per-database facts (the ctype's case mapping, a libc
//! collation) is chosen there, so plain functions stay `fn` pointers the
//! server can call anywhere (btree comparisons, planner estimates).
//! No global state: the host keeps the list of linked libraries
//! (`contrib::LIBRARIES` for now; the server will pass its feature-gated
//! list down in P8-2) and builds registries on demand.
//!
//! **Functions** ([`Function`]):
//! - [`Function::Strict`]: `fn(&[Datum]) -> Result<Datum>`, strict and
//!   pure (fmgr V1 without `fcinfo`): no session, so the server may call it
//!   during index builds, VACUUM and planning.
//! - [`Function::WithCx`]: `fn(&dyn Cx, &[Option<Datum>]) -> Result<Option<Datum>>`.
//!   NULL arguments and a NULL result are possible; the server skips the
//!   call for NULL arguments when `proisstrict`. The [`Cx`] handle is the
//!   session as an extension sees it (GUC reads and `SET`), never the
//!   session struct: GUC reads/`SET` and notices (`cx.notice(PgError)`;
//!   dropped without a session). While a statement is analyzed (constant
//!   input like `'x'::isbn`) there is no session yet; `guc` then reads the
//!   snapshot of the custom (`prefix.name`) GUCs taken when the statement
//!   started, so `isn.weak` works. The Cx also answers the call's argument and
//!   result types (`cx.arg_type(n)`, `cx.result_type()`: `get_fn_expr_argtype`)
//!   and gives records and type I/O: `is_rowtype`, `deform`/`null_record`
//!   -> [`Record`] (columns with name/type/typmod, values), `form`,
//!   `type_input`/`type_output`/`type_input_null`, `check_domain`
//!   (hstore's `populate_record` and `hstore(record)`). A Cx without a
//!   session answers these with an error.
//! - [`Function::WithCxSet`]: a set-returning function, `fn(&dyn Cx,
//!   &[Option<Datum>]) -> Result<Rows>` (value-per-call, `funcapi.h`'s
//!   `SRF_*` become an iterator of rows; pgcrypto's `pgp_armor_headers`).
//!   An SRF returning `record` reads its result row's columns with
//!   `cx.result_columns()` (`get_call_result_type`: the FROM item's column
//!   definition list, OUT parameters or the named composite type), and
//!   builds rows from text with `type_input` (`BuildTupleFromCStrings`);
//!   `cx.format_type(typ, typmod)` names types in messages. `cx.random()`
//!   draws from the session's PRNG (`random()`'s, so `setseed` applies).
//! - Errors are [`PgError`]s built with [`error!`] and the exact upstream
//!   msgid, as everywhere else (re-exported here: [`errors`], [`sqlstate`]).
//!
//! **Query runner** ([`Cx::query`], `SPI_execute_with_args`): run a SQL
//! string with typed parameters (`(type, value)` as `$1`, `$2`, ...) in the
//! calling transaction and get a [`QueryResult`]: the [`Command`], result
//! columns (name, type, typmod), all rows as datums (`QueryResult::text`
//! is `SPI_getvalue`) and the processed count. Semantics follow SPI:
//! - `read_only: true` (`SPI_execute(..., true, ...)`): no writes (a
//!   data-modifying statement is an error), the caller's snapshot, no
//!   command-counter increment. `false`: each statement takes a new
//!   snapshot and sees what the ones before it (and the caller) did; only
//!   where the host has an executor context (an SRF in FROM, a trigger),
//!   elsewhere a non-read-only query is an error.
//! - Several statements in one string run in order; the last one's result.
//!   `limit` > 0 stops a SELECT after that many rows (0: all).
//! - Errors propagate as the [`PgError`] of the failing statement with a
//!   `SQL statement "..."` context line (`_SPI_error_callback`); notices
//!   go to the client. No subtransaction: an error aborts the caller too.
//! - It runs the same path PL/pgSQL does (the host's `Spi`: parse, analyze
//!   with the parameter types, plan, execute), so permissions, locks and
//!   row security apply as for any query.
//!
//! [`Cx::check_query`] is `SPI_prepare` for its errors only (refint checks
//! all its queries before running any). Not yet: prepared plans kept
//! across calls (`SPI_prepare`/`SPI_keepplan`; each call parses and plans
//! again), cursors / row-at-a-time fetches (`SPI_cursor_*`: results are
//! materialized, fine for tablefunc and the trigger modules; dblink/FDWs
//! will want them), and subtransactions.
//!
//! **Triggers.** [`Function::Trigger`]: `fn(&dyn Cx, &TriggerData) ->
//! Result<Option<row>>`. [`TriggerData`] is `TriggerData`/`TG_*`: name,
//! arguments, event (BEFORE/AFTER/INSTEAD OF, row or statement, the
//! operation), table name and columns, old/new row. The result is the row
//! to use (BEFORE ROW: `None` skips the operation). The Cx has an executor
//! context, so non-read-only queries work (lo, autoinc, refint,
//! moddatetime, insert_username). Not yet: transition tables, `tg_relation`
//! beyond the name, the trigger's other `pg_trigger` fields.
//!
//! **Dictionary templates.** [`Function::TsInit`] under the template's init
//! symbol (`unaccent_init`, `dintdict_init`, `dxsyn_init`): it gets the
//! dictionary's options ([`tsearch::DefElem`]) and a [`tsearch::DictEnv`]
//! (`read_file` reads `tsearch_data/<name>.<ext>`) and returns a
//! [`tsearch::TemplateDict`], whose `lexize(word)` returns the lexemes
//! (`None`: not recognized; empty: stop word). `unaccent()` itself is a
//! `WithCx` function on `Cx::ts_dict_oid`/`Cx::ts_lexize`.
//!
//! **Subscripting.** [`Function::Subscript`] builds a [`Subscripting`] under
//! the handler's symbol (`pg_type.typsubscript`, hstore's
//! `hstore_subscript_handler`): analysis asks it for the subscript and element
//! types (and rejects a wrong count/slice with the handler's own message), the
//! executor calls `fetch`/`assign` with the subscript and value datums. Only
//! non-slice, fixed-count subscripts: array-like containers stay in the
//! server.
//!
//! **Types.** Today an extension type reuses a built-in's I/O (citext uses
//! `textin`/`textout`, which the catalog resolves itself), or registers
//! strict `*_in`/`*_out`/`*_recv`/`*_send` symbols as [`Function::Strict`]
//! (cube, seg, hstore, ltree: they already work that way through the old
//! path). Planned (P8-2): typmod in/out, and in/out that need the type's
//! OID or typmod (`fcinfo` args 2-3), as `WithCx`.
//!
//! **Operator classes.** Rust opclasses are trait objects, not one C
//! function per support number: [`Function::Gin`] builds a
//! [`gin::GinOpclass`] and is registered under the symbol of support
//! function 2 (extractValue); [`Function::Gist`] builds a
//! [`gist::GistOpclass`] under support function 1 (consistent), with the
//! column's opclass options (`siglen=…`, read with [`gist::int_option`]).
//! [`Function::GistIndexed`] is the same with a [`GistBuild`] (options plus
//! the index's column count and, for enum columns, the sort order).
//! When support function 2 is a core function (intarray's GIN uses
//! `ginarrayextract`), register the [`Function::Gin`] under support
//! function 3 (extractQuery) instead. The builders get a [`Cx`] (no
//! session during VACUUM/index builds: GUCs read as unset). Those symbols
//! (and the other support symbols, which an extension may register as a
//! `Strict` stub) are not SQL-callable functions. Plain btree
//! and hash support functions (comparisons, hashes) are just
//! [`Function::Strict`]. Planned: SP-GiST and BRIN builders the same way
//! when an extension needs them (none of ours does yet).
//!
//! **GUCs.** pg_trgm, isn (`isn.weak`) and pgcrypto
//! (`pgcrypto.builtin_crypto_enabled`) read their settings as placeholder
//! GUCs through the [`Cx`] (unset: the boot value); none of them defines
//! the GUC, as in the server today. Planned (P3): `Registry::guc(def)` with
//! `guc::CustomDef`'s shape (name, description, context, kind with
//! boot/min/max, check hook), defined at `_PG_init` time (first
//! `LOAD`/call), replacing the `query::modules` tables for auto_explain
//! and plan advice.
//!
//! **Hooks, FDWs (P8-3, sketch).** Traits registered on the [`Registry`]:
//! `ExplainHook` (per-node extra lines, `EXPLAIN (option)` handlers:
//! pg_overexplain), `ExecutorHook` (start/end with plan text and timing:
//! auto_explain), `PlannerHook` (advice in/out: pg_plan_advice,
//! pg_stash_advice), `PasswordCheckHook` (passwordcheck), and
//! `trait Fdw` (handler + validator: plan a foreign scan, iterate rows,
//! modify, `IMPORT FOREIGN SCHEMA`) for file_fdw and postgres_fdw, on the
//! query runner above (dblink too; they will want its cursors).
//!
//! **Unstable internals (P8-4, sketch).** `ext::unstable`, no stability
//! promise: read-only page/buffer access (relation forks, page images,
//! buffer headers, visibility map), heap tuple decoding, index-AM trait
//! for bloom, table-sample methods (tsm_system_rows/time). For
//! pageinspect, amcheck, pgstattuple, pg_visibility, pg_surgery (writes!),
//! pg_buffercache, pg_prewarm, bloom.
//!
//! # What each remaining module needs (input for P8-2..P8-4)
//! - (done in P8-2a: fuzzystrmatch, isn, cube, seg, earthdistance,
//!   intarray, ltree, pgcrypto; they need no more than is exported here.)
//! - (done in P8-2b: btree_gin, btree_gist, hstore. btree_gin/gist use the
//!   re-exported built-in comparators [`builtin`]/[`builtin_cx`] and
//!   [`datetime`]/[`network`]/[`varbit`] values; the GIN builder's
//!   `extract_query_dt` carries the DateTime config. btree_gist's builders
//!   are [`Function::GistIndexed`] ([`GistBuild`]: options, column count,
//!   enum sort order). btree_gin's enum opclass still compares by OID
//!   (ponytail: no `enumsortorder` in GIN builders yet). hstore: the
//!   records on the Cx, SRFs as `WithCxSet`, [`json`]/[`jsonb`] helpers and
//!   the subscripting hook below.)
//! - (done in P8-2c: tablefunc, on `result_columns`, `format_type`,
//!   `random` and the query runner; lo, autoinc, refint, moddatetime,
//!   insert_username as [`Function::Trigger`]s.)
//! - (done in P8-6: unaccent, dict_int, dict_xsyn on [`Function::TsInit`].)
//! - passwordcheck, auto_explain, pg_overexplain, pg_plan_advice,
//!   pg_stash_advice: hooks and GUC definitions (P8-3).
//! - file_fdw, postgres_fdw, dblink: `Fdw` trait, query runner, a client
//!   connection kept per session (P8-3).
//! - tsm_system_rows/time, bloom, page inspectors: `unstable` (P8-4).
//!
//! # Re-exports
//! Stable pieces from internal crates, part of the API: [`errors`] (and
//! [`error!`], [`PgError`], [`Result`], [`sqlstate`]), [`Datum`],
//! [`CaseMode`] (the database ctype's case mapping), the GIN/GiST opclass
//! traits ([`gin`], [`gist`]), the value helpers in [`util`], and the
//! small value-level pieces the ports use: [`array`], [`geo`], [`digest`],
//! [`uuid`], [`mb`], [`unicode_case`], [`float4in`]/[`float8in_internal`]/
//! [`float8out`], [`verify_utf8`], [`typoid`].

use std::sync::Arc;

pub use errors::{self, PgError, Result, args, error, sqlstate};
pub use types::{
    Builtin, BuiltinCx, CaseMode, DateTimeConfig, Datum, Oid, builtin, builtin_cx, digest,
    float4_cmp, float4in, float8_cmp, float8in_internal, float8out, geo, numeric_cmp, numeric_in,
    typoid, unicode_case, verify_utf8,
};

/// Array values (`types::array`): decode and encode.
pub mod array {
    pub use types::array::{Array, Elem};
}

/// Strong random bytes and random UUIDs (`types::uuid`).
pub mod uuid {
    pub use types::uuid::{gen_random_uuid, strong_random};
}

/// Encoding checks (`types::mb`).
pub mod mb {
    pub use types::mb::verify;
}

/// Date/time values and the session's DateTime config (btree_gin,
/// btree_gist): the value types, their limits and the cross-type
/// conversions the btree opclasses need.
pub mod datetime {
    pub use types::datetime::timestamp::{
        interval_cmp, interval_mi, interval_um, timestamp_cmp_timestamptz_internal, timestamp_mi,
        timestamp2timestamptz_opt, timestamptz2timestamp_opt,
    };
    pub use types::datetime::{
        DATEVAL_NOBEGIN, DT_NOBEGIN, END_TIMESTAMP, Interval, TimeTz, USECS_PER_HOUR, date,
        timestamp_not_finite,
    };
}

/// JSON text helpers (`types::json`).
pub mod json {
    pub use types::json::lex::{escape_json, is_valid_json_number};
}

/// jsonb values (`types::jsonb`): build one and encode it.
pub mod jsonb {
    pub use types::jsonb::{Jv, to_datum};
}

/// `inet` values (`types::network`).
pub mod network {
    pub use types::network::inet_in;
}

/// `bit varying` values (`types::varbit`).
pub mod varbit {
    pub use types::varbit::{bitcmp, varbit_in};
}

/// GIN operator classes (`types::gin`).
pub mod gin {
    pub use types::gin::{
        GinOpclass, GinQuery, SEARCH_MODE_ALL, SEARCH_MODE_DEFAULT, SEARCH_MODE_INCLUDE_EMPTY,
    };
}

/// GiST operator classes (`types::gist`).
pub mod gist {
    pub use types::gist::{GistOpclass, Split};

    /// Integer opclass option `name` (`siglen=12` in the column's options).
    pub fn int_option(options: &[String], name: &str) -> Option<usize> {
        options
            .iter()
            .find_map(|o| o.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
    }
}

/// Value helpers matching upstream's (hashfn.c, varstr_cmp, ...).
pub mod util {
    pub use types::hashfn::{hash_bytes, hash_bytes_extended};
    /// libc `strcoll` order of the database's libc collation.
    pub use types::libc_collate::compare_bytes as libc_strcoll;
    /// `quote_literal_cstr`: `'...'` (`E'...'` with backslashes), for SQL
    /// built for [`crate::Cx::query`].
    pub use types::quote_literal;
    /// `text[]` from items (`None`: NULL element).
    pub use types::regexp::text_array;
    /// `varstr_cmp` under the C collation.
    pub use types::text_cmp;
    /// `pg_qsort`: upstream's sort order for equal keys (picksplit).
    pub use types::tsearch::{c_bsearch, pg_qsort, str_tolower};
}

/// Text search dictionary templates ([`Function::TsInit`]).
pub mod tsearch {
    pub use types::tsearch::dict::{
        DefElem, DictEnv, TSL_FILTER, TemplateDict, TemplateInit, TsLexeme,
    };
}

/// Fixed facts of the database a registry is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

/// One column of a [`Record`]; `typid` 0 is a dropped column.
#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub typid: Oid,
    pub typmod: i32,
}

/// A composite value taken apart (`heap_deform_tuple` plus its descriptor),
/// or an all-NULL one built from a type ([`Cx::null_record`]).
pub struct Record {
    /// The composite type (`record` for an anonymous row).
    pub typid: Oid,
    pub columns: Vec<Column>,
    pub values: Vec<Option<Datum>>,
    /// The host's descriptor, needed to put the row back together.
    host: Box<dyn std::any::Any>,
}

impl Record {
    /// For hosts: a record with the descriptor `host` keeps for [`Cx::form`].
    pub fn new(
        typid: Oid,
        columns: Vec<Column>,
        values: Vec<Option<Datum>>,
        host: Box<dyn std::any::Any>,
    ) -> Record {
        Record {
            typid,
            columns,
            values,
            host,
        }
    }

    /// For hosts: the descriptor passed to [`Record::new`].
    pub fn host<T: 'static>(&self) -> Option<&T> {
        self.host.downcast_ref()
    }
}

/// What a call without a session context (or a host that lacks the piece)
/// answers for the `Cx` methods below that need the catalog.
fn needs_session() -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "function needs a session but has none"
    )
}

/// The session as an extension sees it.
pub trait Cx {
    /// GUC `name`'s current value; `None` when unset or with no session.
    fn guc(&self, name: &str) -> Result<Option<String>>;
    /// `SET name = value` for the session (`SetConfigOption`, user context).
    fn set_guc(&self, name: &str, value: &str) -> Result<()>;
    /// Queue a NOTICE/WARNING for the client (`ereport(NOTICE, ...)`);
    /// dropped when there is no session.
    fn notice(&self, notice: PgError);

    // The call's types (`get_fn_expr_argtype`/`get_fn_expr_rettype`).

    /// The type of argument `n` of the call (0-based); 0 when unknown.
    fn arg_type(&self, _n: usize) -> Oid {
        0
    }
    /// The call's result type; 0 when unknown.
    fn result_type(&self) -> Oid {
        0
    }

    // Types and rows (hstore's `populate_record`/`hstore(record)`).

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
    /// Put a [`Record`] (from [`Cx::deform`]/[`Cx::null_record`], values
    /// changed) back together as a composite datum (`heap_form_tuple`).
    fn form(&self, _rec: &Record) -> Result<Datum> {
        Err(needs_session())
    }
    /// The output function of `typ` (a domain prints as its base type).
    fn type_output(&self, _typ: Oid, _d: &Datum) -> Result<String> {
        Err(needs_session())
    }
    /// The input function of `typ` on `s` (a domain's constraints included).
    fn type_input(&self, _typ: Oid, _s: &str, _typmod: i32) -> Result<Datum> {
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

    // The calling set-returning function.

    /// `get_call_result_type`: the columns of the result row (the FROM
    /// item's column definition list, OUT parameters or the composite
    /// result type), with upstream's errors when the call has none.
    fn result_columns(&self) -> Result<Vec<Column>> {
        Err(needs_session())
    }

    // Session state.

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

    // The query runner (SPI).

    /// `SPI_execute_with_args`: run `sql` (one or more statements; the
    /// last one's result) in the calling transaction with `params` as
    /// `$1`, `$2`, ... See "Query runner" in the design note.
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
}

/// What a trigger function is called with (`TriggerData`, `TG_*`).
pub struct TriggerData<'a> {
    /// `tgname`.
    pub name: &'a str,
    /// The trigger's arguments (`tgargs`).
    pub args: &'a [String],
    /// `tg_event` as `pg_trigger.tgtype` bits (see the methods).
    pub event: i16,
    /// The table's name.
    pub relname: &'a str,
    /// The table's columns (dropped ones left out); rows have one value
    /// per column, in this order.
    pub columns: &'a [Column],
    /// The old row (UPDATE, DELETE) and the new one (INSERT, UPDATE).
    pub old: Option<Vec<Option<Datum>>>,
    pub new: Option<Vec<Option<Datum>>>,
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

/// A trigger function: the row the trigger manager is to use (`None`:
/// skip the operation; ignored for AFTER triggers).
pub type TriggerFn = fn(&dyn Cx, &TriggerData) -> Result<Option<Vec<Option<Datum>>>>;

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

/// A subscripting handler (`typsubscript`, `hstore_subscript_handler`):
/// `container[key]` fetch and assignment with a fixed number of subscripts
/// of one type, no slices. (Array-like subscripting stays in the server.)
pub trait Subscripting: Send + Sync {
    /// Analysis: the type the subscripts must be coerced to (assignment
    /// cast) and the element type, which is also the result's; an error for
    /// a wrong subscript count or a slice (`hstore allows only one subscript`).
    fn types(&self, subscripts: usize, slice: bool) -> Result<(Oid, Oid)>;
    /// The error for a subscript that cannot be coerced to the subscript type.
    fn bad_subscript_type(&self) -> PgError;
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

/// The rows a set-returning function produces (one `Vec` per row, a datum
/// per result column): `funcapi.h`'s value-per-call protocol as an iterator.
pub type Rows = Box<dyn Iterator<Item = Result<Vec<Option<Datum>>>>>;

pub type StrictFn = fn(&[Datum]) -> Result<Datum>;
/// A set-returning function: rows of its result columns.
pub type CxSetFn = fn(&dyn Cx, &[Option<Datum>]) -> Result<Rows>;
pub type CxFn = fn(&dyn Cx, &[Option<Datum>]) -> Result<Option<Datum>>;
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
/// Builds a subscripting handler (registered under the handler's symbol).
pub type SubscriptFn = fn() -> Arc<dyn Subscripting>;
pub type GistIndexFn = fn(&dyn Cx, &GistBuild) -> Result<Arc<dyn gist::GistOpclass>>;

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
    /// [`tsearch::TemplateDict`]. The template's lexize symbol is
    /// registered as a `Strict` stub (only the server calls it).
    TsInit(tsearch::TemplateInit),
    /// A trigger function (`RETURNS trigger`).
    Trigger(TriggerFn),
}

/// The symbols of one library, for one database.
pub struct Registry {
    db: Database,
    funcs: Vec<(&'static str, Function)>,
}

impl Registry {
    pub fn database(&self) -> Database {
        self.db
    }

    pub fn add(&mut self, symbol: &'static str, f: Function) {
        self.funcs.push((symbol, f));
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

/// The library of `libs` that `probin` names.
pub fn library<'a>(libs: &'a [Library], probin: &str) -> Option<&'a Library> {
    let stem = library_stem(probin);
    libs.iter().find(|l| l.name == stem)
}

/// Symbol `symbol` of the library `probin` names, in database `db`.
// ponytail: registers the whole library per lookup (tens of entries); cache per database if it shows in profiles.
pub fn lookup(libs: &[Library], db: Database, probin: &str, symbol: &str) -> Option<Function> {
    let lib = library(libs, probin)?;
    let mut r = Registry {
        db,
        funcs: Vec::new(),
    };
    (lib.register)(&mut r);
    r.funcs
        .into_iter()
        .find(|(s, _)| *s == symbol)
        .map(|(_, f)| f)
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
        let call = |db, probin| match lookup(LIBS, db, probin, "f") {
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
        assert!(lookup(LIBS, libc, "demo", "g").is_none());
    }
}
