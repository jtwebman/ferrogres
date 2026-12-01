//! Rust implementations of the C functions of contrib extensions, bound
//! by `CREATE FUNCTION ... AS 'MODULE_PATHNAME', 'symbol' LANGUAGE C` in
//! an extension's script. One module per extension.

mod citext;

use types::Builtin;

/// The strict built-in for symbol `symbol` of library `module` (the file
/// name of `probin` without directory and extension), if we have it.
pub fn lookup(module: &str, symbol: &str) -> Option<Builtin> {
    match module {
        "citext" => citext::lookup(symbol),
        _ => None,
    }
}

/// Whether `module` is a library we implement.
pub fn is_module(module: &str) -> bool {
    matches!(module, "citext")
}
