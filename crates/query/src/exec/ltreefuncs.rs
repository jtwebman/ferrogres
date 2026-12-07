//! contrib/ltree functions that can return NULL (lca, `_lca` and the
//! `_*_extract_*` functions); the plain ones are in `contrib::ltree`.

use super::funcs::{FnCx, Native};
use errors::Result;
use types::Datum;

fn call(_: &FnCx, a: &[Option<Datum>], symbol: &str) -> Result<Option<Datum>> {
    // all of them are strict
    let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    (contrib::ltree::native(symbol).expect("ltree native"))(&args)
}

pub fn native(symbol: &str) -> Option<Native> {
    Some(Native::Scalar(match symbol {
        "lca" => |cx, a| call(cx, a, "lca"),
        "_lca" => |cx, a| call(cx, a, "_lca"),
        "_ltree_extract_isparent" => |cx, a| call(cx, a, "_ltree_extract_isparent"),
        "_ltree_extract_risparent" => |cx, a| call(cx, a, "_ltree_extract_risparent"),
        "_ltq_extract_regex" => |cx, a| call(cx, a, "_ltq_extract_regex"),
        "_ltxtq_extract_exec" => |cx, a| call(cx, a, "_ltxtq_extract_exec"),
        _ => return None,
    }))
}
