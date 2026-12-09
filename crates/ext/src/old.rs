//! The extension API before P8-5: internal types re-exported. The modules
//! not yet on the API's own types use it as `ext::old`. Removed in P8-5b.

use crate::host;
use std::sync::Arc;

pub use crate::{Column, Command, Database, Library, Registry, library, library_stem, lookup};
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

/// A composite value taken apart: [`crate::Record`] with server datums.
pub struct Record {
    /// The composite type (`record` for an anonymous row).
    pub typid: Oid,
    pub columns: Vec<Column>,
    pub values: Vec<Option<Datum>>,
    host: crate::Record,
}

fn old_record(r: crate::Record) -> Record {
    Record {
        typid: r.typid,
        columns: r.columns.clone(),
        values: host::host_opt_datums(r.values.clone()),
        host: r,
    }
}

/// The session as an extension sees it: [`crate::Cx`] with server types
/// (every [`crate::Cx`] is one).
pub trait Cx {
    fn guc(&self, name: &str) -> Result<Option<String>>;
    fn set_guc(&self, name: &str, value: &str) -> Result<()>;
    fn notice(&self, notice: PgError);
    fn arg_type(&self, n: usize) -> Oid;
    fn result_type(&self) -> Oid;
    fn is_rowtype(&self, typ: Oid) -> bool;
    fn deform(&self, d: &Datum) -> Result<Record>;
    fn null_record(&self, typ: Oid) -> Result<Record>;
    fn form(&self, rec: &Record) -> Result<Datum>;
    fn type_output(&self, typ: Oid, d: &Datum) -> Result<String>;
    fn type_input(&self, typ: Oid, s: &str, typmod: i32) -> Result<Datum>;
    fn type_input_null(&self, typ: Oid) -> Result<()>;
    fn check_domain(&self, typ: Oid, v: Option<Datum>) -> Result<()>;
    fn format_type(&self, typ: Oid, typmod: i32) -> String;
    fn result_columns(&self) -> Result<Vec<Column>>;
    fn random(&self) -> Result<f64>;
    fn ts_dict_oid(&self, name: &str) -> Result<Oid>;
    fn ts_lexize(&self, dict: Oid, word: &[u8]) -> Result<Option<Vec<Vec<u8>>>>;
    fn query(
        &self,
        sql: &str,
        params: &[Param],
        read_only: bool,
        limit: u64,
    ) -> Result<QueryResult>;
    fn check_query(&self, sql: &str, types: &[Oid]) -> Result<()>;
}

impl<T: crate::Cx + ?Sized> Cx for T {
    fn guc(&self, name: &str) -> Result<Option<String>> {
        host::host_result(crate::Cx::guc(self, name))
    }
    fn set_guc(&self, name: &str, value: &str) -> Result<()> {
        host::host_result(crate::Cx::set_guc(self, name, value))
    }
    fn notice(&self, notice: PgError) {
        crate::Cx::notice(self, host::error(notice))
    }
    fn arg_type(&self, n: usize) -> Oid {
        crate::Cx::arg_type(self, n)
    }
    fn result_type(&self) -> Oid {
        crate::Cx::result_type(self)
    }
    fn is_rowtype(&self, typ: Oid) -> bool {
        crate::Cx::is_rowtype(self, typ)
    }
    fn deform(&self, d: &Datum) -> Result<Record> {
        host::host_result(crate::Cx::deform(self, &host::datum(d))).map(old_record)
    }
    fn null_record(&self, typ: Oid) -> Result<Record> {
        host::host_result(crate::Cx::null_record(self, typ)).map(old_record)
    }
    fn form(&self, rec: &Record) -> Result<Datum> {
        let r = crate::Record {
            typid: rec.typid,
            columns: rec.columns.clone(),
            values: host::opt_datums(&rec.values),
            host: rec.host.host.clone(),
        };
        host::host_result(crate::Cx::form(self, &r)).map(host::host_datum)
    }
    fn type_output(&self, typ: Oid, d: &Datum) -> Result<String> {
        host::host_result(crate::Cx::type_output(self, typ, &host::datum(d)))
    }
    fn type_input(&self, typ: Oid, s: &str, typmod: i32) -> Result<Datum> {
        host::host_result(crate::Cx::type_input(self, typ, s, typmod)).map(host::host_datum)
    }
    fn type_input_null(&self, typ: Oid) -> Result<()> {
        host::host_result(crate::Cx::type_input_null(self, typ))
    }
    fn check_domain(&self, typ: Oid, v: Option<Datum>) -> Result<()> {
        let v = v.as_ref().map(host::datum);
        host::host_result(crate::Cx::check_domain(self, typ, v))
    }
    fn format_type(&self, typ: Oid, typmod: i32) -> String {
        crate::Cx::format_type(self, typ, typmod)
    }
    fn result_columns(&self) -> Result<Vec<Column>> {
        host::host_result(crate::Cx::result_columns(self))
    }
    fn random(&self) -> Result<f64> {
        host::host_result(crate::Cx::random(self))
    }
    fn ts_dict_oid(&self, name: &str) -> Result<Oid> {
        host::host_result(crate::Cx::ts_dict_oid(self, name))
    }
    fn ts_lexize(&self, dict: Oid, word: &[u8]) -> Result<Option<Vec<Vec<u8>>>> {
        host::host_result(crate::Cx::ts_lexize(self, dict, word))
    }
    fn query(
        &self,
        sql: &str,
        params: &[Param],
        read_only: bool,
        limit: u64,
    ) -> Result<QueryResult> {
        let params: Vec<crate::Param> = (params.iter())
            .map(|(t, v)| (*t, v.as_ref().map(host::datum)))
            .collect();
        let r = host::host_result(crate::Cx::query(self, sql, &params, read_only, limit))?;
        Ok(QueryResult {
            command: r.command,
            columns: r.columns,
            rows: r.rows.into_iter().map(host::host_opt_datums).collect(),
            processed: r.processed,
        })
    }
    fn check_query(&self, sql: &str, types: &[Oid]) -> Result<()> {
        host::host_result(crate::Cx::check_query(self, sql, types))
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

/// A finished query ([`Cx::query`]) with server datums.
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
pub use crate::GistBuild;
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

/// An old-style subscripting handler as a new one.
pub fn subscripting(h: Arc<dyn Subscripting>) -> Arc<dyn crate::Subscripting> {
    Arc::new(NewSub(h))
}

struct NewSub(Arc<dyn Subscripting>);

impl crate::Subscripting for NewSub {
    fn types(&self, subscripts: usize, slice: bool) -> crate::Result<(Oid, Oid)> {
        host::result(self.0.types(subscripts, slice))
    }
    fn bad_subscript_type(&self) -> crate::Error {
        host::error(self.0.bad_subscript_type())
    }
    fn fetch(
        &self,
        container: Option<&crate::Datum>,
        subs: &[Option<crate::Datum>],
    ) -> crate::Result<Option<crate::Datum>> {
        let c = container.cloned().map(host::host_datum);
        let s = host::host_opt_datums(subs.to_vec());
        host::result(self.0.fetch(c.as_ref(), &s)).map(|d| d.map(|d| host::datum(&d)))
    }
    fn assign(
        &self,
        container: Option<&crate::Datum>,
        subs: &[Option<crate::Datum>],
        new: Option<&crate::Datum>,
    ) -> crate::Result<crate::Datum> {
        let c = container.cloned().map(host::host_datum);
        let n = new.cloned().map(host::host_datum);
        let s = host::host_opt_datums(subs.to_vec());
        host::result(self.0.assign(c.as_ref(), &s, n.as_ref())).map(|d| host::datum(&d))
    }
}

/// Call old-style trigger function `f` with new-style trigger data.
pub fn call_trigger<C: crate::Cx>(
    f: TriggerFn,
    cx: &C,
    d: &crate::TriggerData,
) -> crate::Result<Option<Vec<Option<crate::Datum>>>> {
    let data = TriggerData {
        name: d.name,
        args: d.args,
        event: d.event,
        relname: d.relname,
        columns: d.columns,
        old: d.old.clone().map(host::host_opt_datums),
        new: d.new.clone().map(host::host_opt_datums),
    };
    host::result(f(cx, &data)).map(|r| r.map(|v| host::opt_datums(&v)))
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
