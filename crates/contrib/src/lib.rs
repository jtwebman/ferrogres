//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod btree_gin;
mod btree_gist;
mod citext;
mod cube;
mod daitch_mokotoff;
mod daitch_mokotoff_tables;
mod dmetaphone;
mod earthdistance;
mod fuzzystrmatch;
pub mod hstore;
pub mod intarray;
pub mod isn;
mod isn_tables;
pub mod ltree;
mod pg_trgm;
pub mod pgcrypto;
mod seg;

pub use btree_gin::opclass as btree_gin;
pub use btree_gist::opclass as btree_gist;
pub use cube::CubeGist;
pub use hstore::{HstoreGin, HstoreGist, SIGLEN_DEFAULT as HSTORE_SIGLEN_DEFAULT};
pub use intarray::{
    IntBigGist, IntGin, IntGist, NUMRANGES_DEFAULT as INT_NUMRANGES_DEFAULT,
    SIGLEN_DEFAULT as INTBIG_SIGLEN_DEFAULT,
};
pub use ltree::{
    ALtreeGist, ASIGLEN_DEFAULT as LTREE_ASIGLEN_DEFAULT, LtreeGist,
    SIGLEN_DEFAULT as LTREE_SIGLEN_DEFAULT,
};
pub use pg_trgm::{
    GIN_LIMIT_GUCS as TRGM_GIN_LIMIT_GUCS, GIST_SIGLEN_DEFAULT as TRGM_GIST_SIGLEN_DEFAULT,
    SET_LIMIT_GUC, ThresholdFn, TrgmGin, TrgmGist, guc_fn as trgm_guc_fn,
};
pub use seg::SegGist;

use types::{Builtin, BuiltinFull};

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(
    module: &str,
    symbol: &str,
    mode: types::CaseMode,
    libc_coll: bool,
) -> Option<Builtin> {
    match module {
        "btree_gin" => btree_gin::lookup(symbol),
        "btree_gist" => btree_gist::lookup(symbol),
        "citext" => citext::lookup(symbol, mode, libc_coll),
        "cube" => cube::lookup(symbol),
        "earthdistance" => earthdistance::lookup(symbol),
        "hstore" => hstore::lookup(symbol),
        "_int" => intarray::lookup(symbol),
        "ltree" => ltree::lookup(symbol),
        "isn" => isn::lookup(symbol),
        "pg_trgm" => pg_trgm::lookup(symbol, mode),
        "pgcrypto" => pgcrypto::lookup(symbol),
        "fuzzystrmatch" => fuzzystrmatch::lookup(symbol),
        // text search template functions: the dictionaries are
        // types::tsearch::contribdict, called through their templates
        "dict_int" => {
            matches!(symbol, "dintdict_init" | "dintdict_lexize").then_some(template_stub)
        }
        "dict_xsyn" => matches!(symbol, "dxsyn_init" | "dxsyn_lexize").then_some(template_stub),
        "unaccent" => {
            matches!(symbol, "unaccent_init" | "unaccent_lexize").then_some(template_stub)
        }
        // index AM handler: crates/query/src/bloomutil.rs
        "bloom" => (symbol == "blhandler").then_some(template_stub),
        // sampling methods: crates/query/src/exec/sample.rs
        "tsm_system_rows" => (symbol == "tsm_system_rows_handler").then_some(template_stub),
        "tsm_system_time" => (symbol == "tsm_system_time_handler").then_some(template_stub),
        // foreign-data wrappers: crates/query/src/fdw
        "file_fdw" => {
            matches!(symbol, "file_fdw_handler" | "file_fdw_validator").then_some(template_stub)
        }
        "postgres_fdw" => (symbol == "postgres_fdw_handler").then_some(template_stub),
        "seg" => seg::lookup(symbol),
        _ => None,
    }
}

fn template_stub(_: &[types::Datum]) -> types::Result<types::Datum> {
    Err(errors::error!(
        errors::sqlstate::FEATURE_NOT_SUPPORTED,
        "this function can only be called by the server"
    ))
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        "btree_gin"
            | "btree_gist"
            | "citext"
            | "pg_trgm"
            | "pgcrypto"
            | "cube"
            | "earthdistance"
            | "hstore"
            | "fuzzystrmatch"
            | "tablefunc"
            // page readers: crates/query/src/exec/{pageinspect,pgstat,amcheck}funcs.rs
            | "pageinspect"
            | "amcheck"
            | "pgstattuple"
            | "pg_visibility"
            | "pg_surgery"
            | "bloom"
            | "pg_prewarm"
            | "pg_buffercache"
            // trigger functions and others that run queries live in crates/query
            | "lo"
            | "autoinc"
            | "refint"
            | "moddatetime"
            | "insert_username"
            | "passwordcheck"
            | "dict_int"
            | "dict_xsyn"
            | "unaccent"
            | "tsm_system_rows"
            | "tsm_system_time"
            | "file_fdw"
            | "dblink"
            | "postgres_fdw"
            | "_int"
            | "isn"
            | "ltree"
            | "seg"
            // EXPLAIN and planner hooks: crates/query/src/modules.rs
            | "auto_explain"
            | "pg_overexplain"
            | "pg_plan_advice"
            | "pg_stash_advice"
    )
}

/// Functions that may return NULL (or take NULLs): `Impl::Full` ones.
pub fn lookup_full(module: &str, symbol: &str) -> Option<BuiltinFull> {
    match (module, symbol) {
        ("fuzzystrmatch", "daitch_mokotoff") => Some(daitch_mokotoff::daitch_mokotoff),
        _ => None,
    }
}

/// The library's file name without directory and extension.
pub fn library_stem(lib: &str) -> &str {
    let file = lib.rsplit('/').next().unwrap_or(lib);
    file.split('.').next().unwrap_or(file)
}

/// [`lookup`] by `pg_proc.probin` (`$libdir/citext`) and `prosrc`.
pub fn lookup_probin(
    probin: &str,
    symbol: &str,
    mode: types::CaseMode,
    libc_coll: bool,
) -> Option<Builtin> {
    lookup(library_stem(probin), symbol, mode, libc_coll)
}
