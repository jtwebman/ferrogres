//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod citext;
mod cube;
mod earthdistance;
pub mod hstore;
pub mod intarray;
pub mod isn;
mod isn_tables;
pub mod ltree;
mod pg_trgm;
mod seg;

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

use types::Builtin;

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(module: &str, symbol: &str) -> Option<Builtin> {
    match module {
        "citext" => citext::lookup(symbol),
        "cube" => cube::lookup(symbol),
        "earthdistance" => earthdistance::lookup(symbol),
        "hstore" => hstore::lookup(symbol),
        "_int" => intarray::lookup(symbol),
        "ltree" => ltree::lookup(symbol),
        "isn" => isn::lookup(symbol),
        "pg_trgm" => pg_trgm::lookup(symbol),
        "seg" => seg::lookup(symbol),
        _ => None,
    }
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(
        module,
        "citext"
            | "cube"
            | "earthdistance"
            | "hstore"
            | "_int"
            | "isn"
            | "ltree"
            | "pg_trgm"
            | "seg"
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
