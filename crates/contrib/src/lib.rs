//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod btree_gin;
mod btree_gist;
mod citext;
mod cube;
mod daitch_mokotoff;
mod daitch_mokotoff_tables;
mod dict_int;
mod dict_xsyn;
mod dmetaphone;
mod earthdistance;
mod fuzzystrmatch;
mod hstore;
mod intarray;
mod isn;
mod isn_tables;
mod lo;
mod ltree;
mod pg_trgm;
mod pgcrypto;
mod seg;
mod spi;
mod tablefunc;
mod unaccent;

pub use ext::library_stem;
use types::Builtin;

/// The libraries on the extension API ([`ext`]); [`lookup`] has the rest.
pub const LIBRARIES: &[ext::Library] = &[
    btree_gin::LIBRARY,
    btree_gist::LIBRARY,
    citext::LIBRARY,
    cube::LIBRARY,
    dict_int::LIBRARY,
    dict_xsyn::LIBRARY,
    earthdistance::LIBRARY,
    fuzzystrmatch::LIBRARY,
    hstore::LIBRARY,
    intarray::LIBRARY,
    isn::LIBRARY,
    ltree::LIBRARY,
    pg_trgm::LIBRARY,
    pgcrypto::LIBRARY,
    seg::LIBRARY,
    spi::AUTOINC,
    spi::INSERT_USERNAME,
    spi::MODDATETIME,
    spi::REFINT,
    lo::LIBRARY,
    tablefunc::LIBRARY,
    unaccent::LIBRARY,
];

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(module: &str, symbol: &str) -> Option<Builtin> {
    match module {
        // index AM handler: crates/query/src/bloomutil.rs
        "bloom" => (symbol == "blhandler").then_some(server_stub),
        // sampling methods: crates/query/src/exec/sample.rs
        "tsm_system_rows" => (symbol == "tsm_system_rows_handler").then_some(server_stub),
        "tsm_system_time" => (symbol == "tsm_system_time_handler").then_some(server_stub),
        // foreign-data wrappers: crates/query/src/fdw
        "file_fdw" => {
            matches!(symbol, "file_fdw_handler" | "file_fdw_validator").then_some(server_stub)
        }
        "postgres_fdw" => (symbol == "postgres_fdw_handler").then_some(server_stub),
        _ => None,
    }
}

/// The symbol of a function only the server calls (a template's lexize).
pub(crate) fn template_stub(_: &[ext::Datum]) -> ext::Result<ext::Datum> {
    Err(ext::error!(
        ext::sqlstate::FEATURE_NOT_SUPPORTED,
        "this function can only be called by the server"
    ))
}

/// [`template_stub`] for [`lookup`]'s server-implemented handlers.
fn server_stub(_: &[types::Datum]) -> types::Result<types::Datum> {
    Err(errors::error!(
        errors::sqlstate::FEATURE_NOT_SUPPORTED,
        "this function can only be called by the server"
    ))
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        // page readers: crates/query/src/exec/{pageinspect,pgstat,amcheck}funcs.rs
        "pageinspect"
            | "amcheck"
            | "pgstattuple"
            | "pg_visibility"
            | "pg_surgery"
            | "bloom"
            | "pg_prewarm"
            | "pg_buffercache"
            // others that run queries or hook the server live in crates/query
            | "passwordcheck"
            | "tsm_system_rows"
            | "tsm_system_time"
            | "file_fdw"
            | "dblink"
            | "postgres_fdw"
            // EXPLAIN and planner hooks: crates/query/src/modules.rs
            | "auto_explain"
            | "pg_overexplain"
            | "pg_plan_advice"
            | "pg_stash_advice"
    )
}

/// [`lookup`] by `pg_proc.probin` (`$libdir/cube`) and `prosrc`.
pub fn lookup_probin(probin: &str, symbol: &str) -> Option<Builtin> {
    lookup(library_stem(probin), symbol)
}
