//! The extension API before P8-5: internal types re-exported. The modules
//! not yet on the API's own types use it as `ext::old`. Removed in P8-5b.

use std::sync::Arc;

pub use crate::{Column, Database, Library, Registry, library, library_stem, lookup};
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
    /// built for [`super::Cx::query`].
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

impl From<Function> for crate::Function {
    fn from(f: Function) -> crate::Function {
        crate::Function::Old(f)
    }
}

impl Registry {
    /// A table of old-style [`Function::Strict`] symbols.
    pub fn old_strict(&mut self, table: &[(&'static str, StrictFn)]) {
        for (s, f) in table {
            self.add(s, Function::Strict(*f));
        }
    }

    /// A table of old-style [`Function::WithCx`] symbols.
    pub fn old_with_cx(&mut self, table: &[(&'static str, CxFn)]) {
        for (s, f) in table {
            self.add(s, Function::WithCx(*f));
        }
    }
}
