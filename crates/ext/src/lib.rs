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
//!   started, so `isn.weak` works. Planned (P8-2): argument/result types
//!   (`get_fn_expr_argtype`, hstore's `populate_record`) and record results
//!   through a row descriptor on the Cx.
//! - [`Function::WithCxSet`]: a set-returning function, `fn(&dyn Cx,
//!   &[Option<Datum>]) -> Result<Rows>` (value-per-call, `funcapi.h`'s
//!   `SRF_*` become an iterator of rows; pgcrypto's `pgp_armor_headers`).
//! - Errors are [`PgError`]s built with [`error!`] and the exact upstream
//!   msgid, as everywhere else (re-exported here: [`errors`], [`sqlstate`]).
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
//! modify, `IMPORT FOREIGN SCHEMA`) for file_fdw and postgres_fdw, with
//! a query-runner on the Cx (SPI-like: run SQL, read rows) that tablefunc,
//! dblink and the trigger modules (lo, autoinc, refint, moddatetime,
//! insert_username) also need, plus trigger data (`TG_*`, old/new row).
//!
//! **Unstable internals (P8-4, sketch).** `ext::unstable`, no stability
//! promise: read-only page/buffer access (relation forks, page images,
//! buffer headers, visibility map), heap tuple decoding, index-AM trait
//! for bloom, table-sample methods (tsm_system_rows/time). For
//! pageinspect, amcheck, pgstattuple, pg_visibility, pg_surgery (writes!),
//! pg_buffercache, pg_prewarm, bloom.
//!
//! # What each remaining module needs (input for P8-2..P8-4)
//! - btree_gin, btree_gist: `Strict`, Gin/Gist builders; built-in
//!   comparators/arithmetic of many types (numeric, interval, inet,
//!   varbit, timestamps: re-export from `types` as needed); btree_gist's
//!   enum opclass needs the enum's sort order (a catalog read on the Cx
//!   or builder argument); `builtin_cx` functions need the DateTime config.
//! - (done in P8-2a: fuzzystrmatch, isn, cube, seg, earthdistance,
//!   intarray, ltree, pgcrypto; they need no more than is exported here.)
//! - hstore: `Strict`, Gin/Gist builders, `WithCx` for NULL-returning
//!   functions, SRFs (`each`, `skeys`, `svals`), records (`populate_record`,
//!   `hstore(record)`: row descriptor of a composite type), jsonb/json
//!   helpers, array decode, a subscripting handler (`h['key']`, today
//!   special-cased in query's expr.rs).
//! - tablefunc: SRFs with record results, query runner (crosstab,
//!   connectby).
//! - unaccent, dict_int, dict_xsyn: text-search dictionary templates
//!   (init/lexize) and file reads from the share dir.
//! - lo, autoinc, refint, moddatetime, insert_username: trigger functions
//!   (trigger data, query runner).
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
    float4_cmp, float4in, float8_cmp, float8in_internal, float8out, geo, numeric_cmp, typoid,
    unicode_case, verify_utf8,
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
    /// `text[]` from items (`None`: NULL element).
    pub use types::regexp::text_array;
    /// `varstr_cmp` under the C collation.
    pub use types::text_cmp;
    /// `pg_qsort`: upstream's sort order for equal keys (picksplit).
    pub use types::tsearch::pg_qsort;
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

/// The session as an extension sees it.
pub trait Cx {
    /// GUC `name`'s current value; `None` when unset or with no session.
    fn guc(&self, name: &str) -> Result<Option<String>>;
    /// `SET name = value` for the session (`SetConfigOption`, user context).
    fn set_guc(&self, name: &str, value: &str) -> Result<()>;
    /// Queue a NOTICE/WARNING for the client (`ereport(NOTICE, ...)`);
    /// dropped when there is no session.
    fn notice(&self, notice: PgError);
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
