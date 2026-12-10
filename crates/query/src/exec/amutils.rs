//! Index AM property functions (src/backend/utils/adt/amutils.c):
//! `pg_indexam_has_property`, `pg_index_has_property`,
//! `pg_index_column_has_property`, `pg_indexam_progress_phasename`.
//! The `IndexAmRoutine` flags of the built-in AMs are a table here.

use super::funcs::{FnCx, Native};
use errors::Result;
use storage::Oid;
use types::Datum;

/// The flags of a built-in `IndexAmRoutine` that the properties read.
struct Am {
    canorder: bool,
    canorderbyop: bool,
    canbackward: bool,
    canunique: bool,
    canmulticol: bool,
    searcharray: bool,
    searchnulls: bool,
    clusterable: bool,
    caninclude: bool,
    gettuple: bool,
    getbitmap: bool,
}

// matches the IndexAmRoutine initializers in access/{nbtree/nbtree.c,
// hash/hash.c, gist/gist.c, gin/ginutil.c, spgist/spgutils.c, brin/brin.c}
fn routine(name: &str) -> Option<Am> {
    let a = |o, obo, bw, u, mc, sa, sn, cl, inc, gt, gb| Am {
        canorder: o,
        canorderbyop: obo,
        canbackward: bw,
        canunique: u,
        canmulticol: mc,
        searcharray: sa,
        searchnulls: sn,
        clusterable: cl,
        caninclude: inc,
        gettuple: gt,
        getbitmap: gb,
    };
    Some(match name {
        "btree" => a(
            true, false, true, true, true, true, true, true, true, true, true,
        ),
        "hash" => a(
            false, false, true, false, false, false, false, false, false, true, true,
        ),
        "gist" => a(
            false, true, false, false, true, false, true, true, true, true, true,
        ),
        "gin" => a(
            false, false, false, false, true, false, false, false, false, false, true,
        ),
        "spgist" => a(
            false, true, false, false, false, false, true, false, true, true, true,
        ),
        "brin" => a(
            false, false, false, false, true, false, true, false, false, false, true,
        ),
        _ => return None,
    })
}

/// An extension access method's flags (bitmap scans only: no
/// `amgettuple` on the extension API).
fn ext_routine(f: ext::indexam::Flags) -> Am {
    Am {
        canorder: f.canorder,
        canorderbyop: f.canorderbyop,
        canbackward: f.canbackward,
        canunique: f.canunique,
        canmulticol: f.canmulticol,
        searcharray: f.searcharray,
        searchnulls: f.searchnulls,
        clusterable: f.clusterable,
        caninclude: f.caninclude,
        gettuple: false,
        getbitmap: true,
    }
}

const PROPS: [&str; 18] = [
    "asc",
    "desc",
    "nulls_first",
    "nulls_last",
    "orderable",
    "distance_orderable",
    "returnable",
    "search_array",
    "search_nulls",
    "clusterable",
    "index_scan",
    "bitmap_scan",
    "backward_scan",
    "can_order",
    "can_unique",
    "can_multi_col",
    "can_exclude",
    "can_include",
];

const INDOPTION_DESC: i16 = 1;
const INDOPTION_NULLS_FIRST: i16 = 2;

/// `indexam_property`: `None` is NULL.
fn property(cx: &FnCx, prop: &str, amoid: Oid, index_oid: Oid, attno: i32) -> Option<bool> {
    let cat = cx.io.cat;
    // lookup_prop_name: unknown names are never an error
    let p = PROPS.iter().position(|n| n.eq_ignore_ascii_case(prop));
    let (mut amoid, mut natts) = (amoid, 0);
    if index_oid != 0 {
        let r = cat.rel(index_oid)?;
        if r.relkind != b'i' && r.relkind != b'I' {
            return None;
        }
        amoid = r.relam;
        natts = r.relnatts as i32;
    }
    if attno < 0 || attno > natts {
        return None;
    }
    let (am, r) = match cat.index_am(amoid) {
        Some(x) => (cat.am(amoid)?, ext_routine(x.flags())),
        None => {
            let am = cat.am(cat.am_kind(amoid))?;
            (am, routine(&am.amname)?)
        }
    };
    let p = p?;
    if attno > 0 {
        let ix = cat.index(index_oid)?;
        let iskey = !(r.caninclude && attno > ix.indnkeyatts as i32);
        let opt = |mask: i16, expect: i16| -> Option<bool> {
            if !(iskey && r.canorder) {
                return iskey.then_some(false);
            }
            Some(ix.indoption[attno as usize - 1] & mask == expect)
        };
        // the column's opclass: family and input type
        let opc = || cat.opclass(*ix.indclass.get(attno as usize - 1)?);
        return match PROPS[p] {
            "asc" => opt(INDOPTION_DESC, 0),
            "desc" => opt(INDOPTION_DESC, INDOPTION_DESC),
            "nulls_first" => opt(INDOPTION_NULLS_FIRST, INDOPTION_NULLS_FIRST),
            "nulls_last" => opt(INDOPTION_NULLS_FIRST, 0),
            "orderable" => Some(iskey && r.canorder),
            "distance_orderable" => match am.amname.as_str() {
                // gistproperty: a distance support function (8) exists
                "gist" => {
                    let o = opc()?;
                    Some(
                        cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 8)
                            .is_some(),
                    )
                }
                // spgproperty: an ordering operator the sort family can sort
                "spgist" => {
                    let o = opc()?;
                    Some(cat.rows.amop.iter().any(|a| {
                        a.amopfamily == o.opcfamily
                            && a.amoppurpose == b'o'
                            && (a.amoplefttype == o.opcintype || a.amoprighttype == o.opcintype)
                            && cat.oper(a.amopopr).is_some_and(|op| {
                                cat.amop(a.amopsortfamily, op.oprresult, op.oprresult, 1)
                                    .is_some()
                            })
                    }))
                }
                _ => (iskey && r.canorderbyop)
                    .then_some(())
                    .map_or(Some(false), |_| None),
            },
            "returnable" => match am.amname.as_str() {
                "btree" => Some(true),
                // gistproperty: a fetch function (9), or no compress (3)
                "gist" => {
                    let o = opc()?;
                    let has = |n| {
                        cat.amproc(o.opcfamily, o.opcintype, o.opcintype, n)
                            .is_some()
                    };
                    Some(has(9) || !has(3))
                }
                // spgcanreturn: the opclass's config says canReturnData; not
                // tracked, so it is as for the generic fallback.
                // ponytail: spgist is true only for the built-in opclasses.
                "spgist" => Some(true),
                _ => Some(false),
            },
            "search_array" => iskey.then_some(r.searcharray),
            "search_nulls" => iskey.then_some(r.searchnulls),
            _ => None,
        };
    }
    if index_oid != 0 {
        return match PROPS[p] {
            "clusterable" => Some(r.clusterable),
            "index_scan" => Some(r.gettuple),
            "bitmap_scan" => Some(r.getbitmap),
            "backward_scan" => Some(r.canbackward),
            _ => None,
        };
    }
    match PROPS[p] {
        "can_order" => Some(r.canorder),
        "can_unique" => Some(r.canunique),
        "can_multi_col" => Some(r.canmulticol),
        "can_exclude" => Some(r.gettuple),
        "can_include" => Some(r.caninclude),
        _ => None,
    }
}

fn text(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned()
}

fn res(b: Option<bool>) -> Result<Option<Datum>> {
    Ok(b.map(Datum::from_bool))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_indexam_has_property" => Native::Scalar(|cx, a| {
            res(property(
                cx,
                &text(&a[1]),
                a[0].as_ref().unwrap().as_oid(),
                0,
                0,
            ))
        }),
        "pg_index_has_property" => Native::Scalar(|cx, a| {
            res(property(
                cx,
                &text(&a[1]),
                0,
                a[0].as_ref().unwrap().as_oid(),
                0,
            ))
        }),
        "pg_index_column_has_property" => Native::Scalar(|cx, a| {
            let attno = a[1].as_ref().unwrap().as_i32();
            if attno <= 0 {
                return Ok(None);
            }
            res(property(
                cx,
                &text(&a[2]),
                0,
                a[0].as_ref().unwrap().as_oid(),
                attno,
            ))
        }),
        "pg_indexam_progress_phasename" => Native::Scalar(|cx, a| {
            let (Some(am), Some(n)) = (&a[0], &a[1]) else {
                return Ok(None);
            };
            let Some(am) = cx.io.cat.am(am.as_oid()) else {
                return Ok(None);
            };
            // matches nbtutils.c btbuildphasename, ginutil.c ginbuildphasename
            let name = match (am.amname.as_str(), n.as_i64()) {
                ("btree" | "gin", 1) => "initializing",
                ("btree", 2) => "scanning table",
                ("btree", 3) => "sorting live tuples",
                ("btree", 4) => "sorting dead tuples",
                ("btree", 5) => "loading tuples in tree",
                ("gin", 2) => "scanning table",
                ("gin", 3) => "sorting tuples (workers)",
                ("gin", 4) => "merging tuples (workers)",
                ("gin", 5) => "sorting tuples",
                ("gin", 6) => "merging tuples",
                _ => return Ok(None),
            };
            Ok(Some(Datum::from_bytes(name.as_bytes())))
        }),
        _ => return None,
    })
}
