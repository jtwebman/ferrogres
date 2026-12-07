//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod citext;
mod cube;
mod earthdistance;
pub mod hstore;
mod pg_trgm;
mod seg;

pub use cube::CubeGist;
pub use seg::SegGist;
pub use hstore::{HstoreGin, HstoreGist, SIGLEN_DEFAULT as HSTORE_SIGLEN_DEFAULT};
pub use pg_trgm::{
    GIN_LIMIT_GUCS as TRGM_GIN_LIMIT_GUCS, GIST_SIGLEN_DEFAULT as TRGM_GIST_SIGLEN_DEFAULT,
    SET_LIMIT_GUC, ThresholdFn, TrgmGin, TrgmGist, guc_fn as trgm_guc_fn,
};

use types::Builtin;

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(module: &str, symbol: &str) -> Option<Builtin> {
    match module {
        "citext" => citext::lookup(symbol),
        "cube" => cube::lookup(symbol),
        "earthdistance" => earthdistance::lookup(symbol),
        "hstore" => hstore::lookup(symbol),
        "pg_trgm" => pg_trgm::lookup(symbol),
        "seg" => seg::lookup(symbol),
        _ => None,
    }
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        "citext" | "cube" | "earthdistance" | "hstore" | "pg_trgm" | "seg"
    )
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
