//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod citext;
mod daitch_mokotoff;
mod daitch_mokotoff_tables;
mod dmetaphone;
mod fuzzystrmatch;
mod pg_trgm;

pub use pg_trgm::{
    GIN_LIMIT_GUCS as TRGM_GIN_LIMIT_GUCS, GIST_SIGLEN_DEFAULT as TRGM_GIST_SIGLEN_DEFAULT,
    SET_LIMIT_GUC, ThresholdFn, TrgmGin, TrgmGist, guc_fn as trgm_guc_fn,
};

use types::{Builtin, BuiltinFull};

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(module: &str, symbol: &str) -> Option<Builtin> {
    match module {
        "citext" => citext::lookup(symbol),
        "pg_trgm" => pg_trgm::lookup(symbol),
        "fuzzystrmatch" => fuzzystrmatch::lookup(symbol),
        _ => None,
    }
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        "citext"
            | "pg_trgm"
            | "fuzzystrmatch"
            // trigger functions and others that run queries live in crates/query
            | "lo"
            | "autoinc"
            | "refint"
            | "moddatetime"
            | "insert_username"
            | "passwordcheck"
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
pub fn lookup_probin(probin: &str, symbol: &str) -> Option<Builtin> {
    lookup(library_stem(probin), symbol)
}
