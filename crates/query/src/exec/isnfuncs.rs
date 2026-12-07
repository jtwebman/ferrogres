//! contrib/isn functions that read or set the `isn.weak` GUC (isn.c
//! `string2ean`'s `g_weak`, `accept_weak_input`, `weak_input_status`). A
//! placeholder GUC holds the text; unset means off. The rest are in
//! `contrib::isn`.

use super::funcs::{FnCx, Native};
use contrib::isn;
use errors::Result;
use types::Datum;

const GUC: &str = "isn.weak";

fn weak(cx: &FnCx) -> Result<bool> {
    let g = cx.env()?.guc.guc();
    Ok(g.get(GUC).is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "on" | "true" | "yes" | "1" | "t" | "y"
        )
    }))
}

fn input(cx: &FnCx, a: &[Option<Datum>], symbol: &str) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    let ty = isn::input_type(symbol).expect("isn input symbol");
    let s = types::verify_utf8(d.as_bytes())?;
    let v = isn::string2ean(s, ty, cx.io.dt.isn_weak)?;
    Ok(Some(Datum::from_i64(v as i64)))
}

pub fn native(symbol: &str) -> Option<Native> {
    Some(Native::Scalar(match symbol {
        "ean13_in" => |cx, a| input(cx, a, "ean13_in"),
        "isbn_in" => |cx, a| input(cx, a, "isbn_in"),
        "ismn_in" => |cx, a| input(cx, a, "ismn_in"),
        "issn_in" => |cx, a| input(cx, a, "issn_in"),
        "upc_in" => |cx, a| input(cx, a, "upc_in"),
        "accept_weak_input" => |cx, a| {
            let Some(v) = &a[0] else { return Ok(None) };
            cx.env()?.guc.guc().set(
                GUC,
                Some(if v.as_bool() { "on" } else { "off" }),
                guc::Context::Userset,
                guc::Source::Session,
                guc::Action::Set,
            )?;
            Ok(Some(Datum::from_bool(weak(cx)?)))
        },
        "weak_input_status" => |cx, _| Ok(Some(Datum::from_bool(weak(cx)?))),
        _ => return None,
    }))
}
