//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod amcheck;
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
mod inspect;
mod intarray;
mod isn;
mod isn_tables;
mod lo;
mod ltree;
mod pageinspect;
mod pg_buffercache;
mod pg_prewarm;
mod pg_surgery;
mod pg_trgm;
mod pg_visibility;
mod pgcrypto;
mod pgstattuple;
mod seg;
mod spi;
mod tablefunc;
mod unaccent;

pub use ext::library_stem;

/// The libraries on the extension API ([`ext`]); [`is_module`] has the rest.
pub const LIBRARIES: &[ext::Library] = &[
    amcheck::LIBRARY,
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
    pageinspect::LIBRARY,
    pg_buffercache::LIBRARY,
    pg_prewarm::LIBRARY,
    pg_surgery::LIBRARY,
    pg_trgm::LIBRARY,
    pg_visibility::LIBRARY,
    pgcrypto::LIBRARY,
    pgstattuple::LIBRARY,
    seg::LIBRARY,
    spi::AUTOINC,
    spi::INSERT_USERNAME,
    spi::MODDATETIME,
    spi::REFINT,
    lo::LIBRARY,
    tablefunc::LIBRARY,
    unaccent::LIBRARY,
];

/// Whether `symbol` of library `module` (the file name of `probin` without
/// directory and extension) is a handler the server implements.
pub fn server_symbol(module: &str, symbol: &str) -> bool {
    match module {
        // index AM handler: crates/query/src/bloomutil.rs
        "bloom" => symbol == "blhandler",
        // sampling methods: crates/query/src/exec/sample.rs
        "tsm_system_rows" => symbol == "tsm_system_rows_handler",
        "tsm_system_time" => symbol == "tsm_system_time_handler",
        // foreign-data wrappers: crates/query/src/fdw
        "file_fdw" => matches!(symbol, "file_fdw_handler" | "file_fdw_validator"),
        "postgres_fdw" => symbol == "postgres_fdw_handler",
        _ => false,
    }
}

/// The symbol of a function only the server calls (a template's lexize).
pub(crate) fn template_stub(_: &[ext::Datum]) -> ext::Result<ext::Datum> {
    Err(ext::error!(
        ext::sqlstate::FEATURE_NOT_SUPPORTED,
        "this function can only be called by the server"
    ))
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        // amcheck btree/GIN checks: crates/query/src/exec/amcheck.rs
        "amcheck"
            | "bloom"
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
