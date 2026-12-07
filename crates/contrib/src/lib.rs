//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod btree_gin;
mod btree_gist;
mod citext;
mod pg_trgm;

pub use btree_gin::opclass as btree_gin;
pub use btree_gist::opclass as btree_gist;
pub use pg_trgm::{
    GIN_LIMIT_GUCS as TRGM_GIN_LIMIT_GUCS, GIST_SIGLEN_DEFAULT as TRGM_GIST_SIGLEN_DEFAULT,
    SET_LIMIT_GUC, ThresholdFn, TrgmGin, TrgmGist, guc_fn as trgm_guc_fn,
};

use types::Builtin;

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
        "pg_trgm" => pg_trgm::lookup(symbol),
        _ => None,
    }
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(module, "btree_gin" | "btree_gist" | "citext" | "pg_trgm")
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
