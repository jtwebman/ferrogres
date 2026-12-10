//! `amvalidate` of the built-in operator classes: problems
//! are INFO notices, the result is false when there were any.
//!
//! matches src/backend/access/nbtree/nbtvalidate.c btvalidate,
//! src/backend/access/hash/hashvalidate.c hashvalidate and
//! src/backend/access/index/amvalidate.c.

use crate::exec::regproc::{format_operator, format_procedure};
use crate::exec::typeio::IoCx;
use catalog::{PgAmop, PgAmproc};
use errors::{Arg, PgError, Severity, sqlstate};
use std::collections::BTreeMap;
use storage::Oid;

const BOOL: Oid = 16;
const INT4: Oid = 23;
const INT8: Oid = 20;
const OID: Oid = 26;
const VOID: Oid = 2278;
const INTERNAL: Oid = 2281;

/// `check_amproc_signature` (exact argument types): the function takes at
/// least `min` and at most `args.len()` arguments of these types.
fn check_amproc(cx: &IoCx, funcid: Oid, restype: Oid, min: i16, args: &[Oid]) -> bool {
    check_amproc_x(cx, funcid, restype, true, min, args)
}

/// `check_amproc_signature`; not `exact`: binary-coercible argument types.
fn check_amproc_x(
    cx: &IoCx,
    funcid: Oid,
    restype: Oid,
    exact: bool,
    min: i16,
    args: &[Oid],
) -> bool {
    let Some(p) = cx.cat.proc(funcid) else {
        return false;
    };
    let mut ok = p.prorettype == restype
        && !p.proretset
        && p.pronargs >= min
        && p.pronargs as usize <= args.len();
    for (&want, &have) in args.iter().zip(p.proargtypes.iter()) {
        ok &= if exact {
            want == have
        } else {
            cx.cat.is_binary_coercible(want, have)
        };
    }
    ok
}

/// `check_amop_signature`.
fn check_amop(cx: &IoCx, a: &PgAmop) -> bool {
    cx.cat.oper(a.amopopr).is_some_and(|o| {
        o.oprresult == BOOL
            && o.oprkind == b'b'
            && o.oprleft == a.amoplefttype
            && o.oprright == a.amoprighttype
    })
}

/// `identify_opfamily_groups`: (lefttype, righttype) -> (operator numbers,
/// function numbers) as bit sets, in datatype order.
fn groups(ops: &[PgAmop], procs: &[PgAmproc]) -> BTreeMap<(Oid, Oid), (u64, u64)> {
    let mut g: BTreeMap<(Oid, Oid), (u64, u64)> = BTreeMap::new();
    for a in ops {
        let e = g.entry((a.amoplefttype, a.amoprighttype)).or_default();
        if a.amopstrategy > 0 && a.amopstrategy < 64 {
            e.0 |= 1 << a.amopstrategy;
        }
    }
    for p in procs {
        let e = g.entry((p.amproclefttype, p.amprocrighttype)).or_default();
        if p.amprocnum > 0 && p.amprocnum < 64 {
            e.1 |= 1 << p.amprocnum;
        }
    }
    g
}

/// The result and the INFO messages (None: not a built-in access method's class).
pub(crate) fn validate(cx: &IoCx, opclass: Oid) -> Option<(bool, Vec<PgError>)> {
    let cat = cx.cat;
    let o = cat.opclass(opclass)?;
    let (am, btree) = match o.opcmethod {
        403 => ("btree", true),
        405 => ("hash", false),
        783 | 2742 => return Some(validate_gist_gin(cx, opclass)),
        4000 | 3580 => return Some(validate_spg_brin(cx, opclass)),
        _ => return None,
    };
    let fam = cat.opfamily(o.opcfamily).map_or("", |f| f.opfname.as_str());
    let mut ops: Vec<PgAmop> = cat.family_amops(o.opcfamily).cloned().collect();
    ops.sort_by_key(|a| (a.amoplefttype, a.amoprighttype, a.amopstrategy));
    let mut procs: Vec<PgAmproc> = cat.family_amprocs(o.opcfamily).cloned().collect();
    procs.sort_by_key(|a| (a.amproclefttype, a.amprocrighttype, a.amprocnum));
    let mut out = Vec::new();
    let mut info = |id: &'static str, args: Vec<Arg>| {
        out.push(PgError::new(
            Severity::Info,
            sqlstate::INVALID_OBJECT_DEFINITION,
            id,
            args,
        ));
    };
    let ty = |t: Oid| crate::analyze::format_type_be(cat, cx.sp, t);
    let mut result = true;
    let mut hashable: Vec<Oid> = Vec::new();

    for p in &procs {
        let (l, r) = (p.amproclefttype, p.amprocrighttype);
        let func = || Arg::from(format_procedure(cx, p.amproc));
        if !btree && l != r {
            info(
                "operator family \"%s\" of access method %s contains support function %s with different left and right input types",
                vec![fam.into(), am.into(), func()],
            );
            result = false;
        }
        let ok = match (btree, p.amprocnum) {
            (true, 1) => check_amproc(cx, p.amproc, INT4, 2, &[l, r]),
            (true, 2) | (true, 6) => check_amproc(cx, p.amproc, VOID, 1, &[INTERNAL]),
            (true, 3) => check_amproc(cx, p.amproc, BOOL, 5, &[l, l, r, BOOL, BOOL]),
            (true, 4) => check_amproc(cx, p.amproc, BOOL, 1, &[OID]),
            (true, 5) | (false, 3) => check_amproc(cx, p.amproc, VOID, 1, &[INTERNAL]),
            (false, 1) => check_amproc(cx, p.amproc, INT4, 1, &[l]),
            (false, 2) => check_amproc(cx, p.amproc, INT8, 2, &[l, INT8]),
            _ => {
                info(
                    "operator family \"%s\" of access method %s contains function %s with invalid support number %d",
                    vec![fam.into(), am.into(), func(), p.amprocnum.into()],
                );
                result = false;
                continue;
            }
        };
        if !ok {
            info(
                "operator family \"%s\" of access method %s contains function %s with wrong signature for support number %d",
                vec![fam.into(), am.into(), func(), p.amprocnum.into()],
            );
            result = false;
        }
        if ok && !btree && matches!(p.amprocnum, 1 | 2) && !hashable.contains(&l) {
            hashable.push(l);
        }
    }

    for a in &ops {
        let max = if btree { 5 } else { 1 };
        let opname = || Arg::from(format_operator(cx, a.amopopr));
        if a.amopstrategy < 1 || a.amopstrategy > max {
            info(
                "operator family \"%s\" of access method %s contains operator %s with invalid strategy number %d",
                vec![fam.into(), am.into(), opname(), a.amopstrategy.into()],
            );
            result = false;
        }
        if a.amoppurpose != b's' || a.amopsortfamily != 0 {
            info(
                "operator family \"%s\" of access method %s contains invalid ORDER BY specification for operator %s",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
        if !check_amop(cx, a) {
            info(
                "operator family \"%s\" of access method %s contains operator %s with wrong signature",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
        if !btree && !(hashable.contains(&a.amoplefttype) && hashable.contains(&a.amoprighttype)) {
            info(
                "operator family \"%s\" of access method %s lacks support function for operator %s",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
    }

    let grouplist = groups(&ops, &procs);
    let mut opclassgroup = false;
    let mut useful = 0;
    let mut familytypes: Vec<Oid> = Vec::new();
    for (&(l, r), &(opset, funcset)) in &grouplist {
        // btree: a group with only an in_range function isn't a pair of types
        if btree && opset == 0 && funcset == 1 << 3 {
            continue;
        }
        useful += 1;
        for t in [l, r] {
            if !familytypes.contains(&t) {
                familytypes.push(t);
            }
        }
        opclassgroup |= l == o.opcintype && r == o.opcintype;
        // btree: all five strategies and a comparison function; hash: equality
        let ops_ok = if btree {
            opset == 0b111110
        } else {
            opset == 1 << 1
        };
        if !ops_ok {
            info(
                "operator family \"%s\" of access method %s is missing operator(s) for types %s and %s",
                vec![fam.into(), am.into(), ty(l).into(), ty(r).into()],
            );
            result = false;
        }
        if btree && funcset & 2 == 0 {
            info(
                "operator family \"%s\" of access method %s is missing support function for types %s and %s",
                vec![fam.into(), am.into(), ty(l).into(), ty(r).into()],
            );
            result = false;
        }
    }
    if !opclassgroup {
        info(
            "operator class \"%s\" of access method %s is missing operator(s)",
            vec![(&o.opcname).into(), am.into()],
        );
        result = false;
    }
    let complete = if btree {
        useful == familytypes.len() * familytypes.len()
    } else {
        grouplist.len() == hashable.len() * hashable.len()
    };
    if !complete {
        info(
            "operator family \"%s\" of access method %s is missing cross-type operator(s)",
            vec![fam.into(), am.into()],
        );
        result = false;
    }
    Some((result, out))
}

/// gistvalidate and ginvalidate.
// matches src/backend/access/gist/gistvalidate.c, src/backend/access/gin/ginvalidate.c
fn validate_gist_gin(cx: &IoCx, opclass: Oid) -> (bool, Vec<PgError>) {
    const INT2: Oid = 21;
    const FLOAT8: Oid = 701;
    const CHAR: Oid = 18;
    const ANY: Oid = 2276;
    let cat = cx.cat;
    let o = cat.opclass(opclass).unwrap();
    let gist = o.opcmethod == 783;
    let am = if gist { "gist" } else { "gin" };
    let opcintype = o.opcintype;
    let keytype = if o.opckeytype == 0 {
        opcintype
    } else {
        o.opckeytype
    };
    let fam = cat.opfamily(o.opcfamily).map_or("", |f| f.opfname.as_str());
    let mut ops: Vec<PgAmop> = cat.family_amops(o.opcfamily).cloned().collect();
    ops.sort_by_key(|a| (a.amoplefttype, a.amoprighttype, a.amopstrategy));
    let mut procs: Vec<PgAmproc> = cat.family_amprocs(o.opcfamily).cloned().collect();
    procs.sort_by_key(|a| (a.amproclefttype, a.amprocrighttype, a.amprocnum));
    let mut out = Vec::new();
    let mut info = |id: &'static str, args: Vec<Arg>| {
        out.push(PgError::new(
            Severity::Info,
            sqlstate::INVALID_OBJECT_DEFINITION,
            id,
            args,
        ));
    };
    let mut result = true;
    for p in &procs {
        let func = || Arg::from(format_procedure(cx, p.amproc));
        if p.amproclefttype != p.amprocrighttype {
            info(
                "operator family \"%s\" of access method %s contains support function %s with different left and right input types",
                vec![fam.into(), am.into(), func()],
            );
            result = false;
        }
        // signatures can only be checked within the opclass's own type
        if p.amproclefttype != opcintype {
            continue;
        }
        let f = p.amproc;
        let x = |res: Oid, min: i16, args: &[Oid]| check_amproc_x(cx, f, res, false, min, args);
        let e = |res: Oid, min: i16, args: &[Oid]| check_amproc(cx, f, res, min, args);
        let ok = if gist {
            match p.amprocnum {
                1 => x(BOOL, 5, &[INTERNAL, opcintype, INT2, OID, INTERNAL]),
                2 => x(keytype, 2, &[INTERNAL, INTERNAL]),
                3 | 4 | 9 => e(INTERNAL, 1, &[INTERNAL]),
                5 => e(INTERNAL, 3, &[INTERNAL, INTERNAL, INTERNAL]),
                6 => e(INTERNAL, 2, &[INTERNAL, INTERNAL]),
                7 => x(INTERNAL, 3, &[keytype, keytype, INTERNAL]),
                8 => x(FLOAT8, 5, &[INTERNAL, opcintype, INT2, OID, INTERNAL]),
                10 | 11 => e(VOID, 1, &[INTERNAL]),
                12 => e(INT2, 1, &[INT4]) && p.amproclefttype == ANY && p.amprocrighttype == ANY,
                _ => {
                    info(
                        "operator family \"%s\" of access method %s contains function %s with invalid support number %d",
                        vec![fam.into(), am.into(), func(), p.amprocnum.into()],
                    );
                    result = false;
                    continue;
                }
            }
        } else {
            match p.amprocnum {
                1 => x(INT4, 2, &[keytype, keytype]),
                2 => x(INTERNAL, 2, &[opcintype, INTERNAL, INTERNAL]),
                3 => x(
                    INTERNAL,
                    5,
                    &[
                        opcintype, INTERNAL, INT2, INTERNAL, INTERNAL, INTERNAL, INTERNAL,
                    ],
                ),
                4 => x(
                    BOOL,
                    6,
                    &[
                        INTERNAL, INT2, opcintype, INT4, INTERNAL, INTERNAL, INTERNAL, INTERNAL,
                    ],
                ),
                5 => x(INT4, 4, &[keytype, keytype, INT2, INTERNAL]),
                6 => x(
                    CHAR,
                    7,
                    &[
                        INTERNAL, INT2, opcintype, INT4, INTERNAL, INTERNAL, INTERNAL,
                    ],
                ),
                7 => e(VOID, 1, &[INTERNAL]),
                _ => {
                    info(
                        "operator family \"%s\" of access method %s contains function %s with invalid support number %d",
                        vec![fam.into(), am.into(), func(), p.amprocnum.into()],
                    );
                    result = false;
                    continue;
                }
            }
        };
        if !ok {
            info(
                "operator family \"%s\" of access method %s contains function %s with wrong signature for support number %d",
                vec![fam.into(), am.into(), func(), p.amprocnum.into()],
            );
            result = false;
        }
    }
    for a in &ops {
        let opname = || Arg::from(format_operator(cx, a.amopopr));
        if a.amopstrategy < 1 || (!gist && a.amopstrategy > 63) {
            info(
                "operator family \"%s\" of access method %s contains operator %s with invalid strategy number %d",
                vec![fam.into(), am.into(), opname(), a.amopstrategy.into()],
            );
            result = false;
        }
        let mut rettype = BOOL;
        if gist {
            if a.amoppurpose != b's' {
                if !procs.iter().any(|p| {
                    p.amprocnum == 8
                        && p.amproclefttype == a.amoplefttype
                        && p.amprocrighttype == a.amoplefttype
                }) {
                    info(
                        "operator family \"%s\" of access method %s contains unsupported ORDER BY specification for operator %s",
                        vec![fam.into(), am.into(), opname()],
                    );
                    result = false;
                }
                rettype = cat.oper(a.amopopr).map_or(0, |o| o.oprresult);
                let sortable = cat.rows.opclass.iter().any(|c| {
                    c.opcmethod == 403 && c.opcfamily == a.amopsortfamily && c.opcintype == rettype
                });
                if !sortable {
                    info(
                        "operator family \"%s\" of access method %s contains incorrect ORDER BY opfamily specification for operator %s",
                        vec![fam.into(), am.into(), opname()],
                    );
                    result = false;
                }
            }
        } else if a.amoppurpose != b's' || a.amopsortfamily != 0 {
            info(
                "operator family \"%s\" of access method %s contains invalid ORDER BY specification for operator %s",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
        let sig = cat.oper(a.amopopr).is_some_and(|op| {
            op.oprresult == rettype
                && op.oprkind == b'b'
                && op.oprleft == a.amoplefttype
                && op.oprright == a.amoprighttype
        });
        if !sig {
            info(
                "operator family \"%s\" of access method %s contains operator %s with wrong signature",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
    }
    let funcset = groups(&ops, &procs)
        .get(&(opcintype, opcintype))
        .map(|g| g.1);
    let has = |i: u32| funcset.is_some_and(|f| f & (1 << i) != 0);
    // the optional support functions
    let optional: &[u32] = if gist {
        &[3, 4, 8, 9, 10, 11, 12]
    } else {
        &[1, 4, 5, 6, 7]
    };
    for i in 1..=if gist { 12u32 } else { 7 } {
        if has(i) || optional.contains(&i) {
            continue;
        }
        info(
            "operator class \"%s\" of access method %s is missing support function %d",
            vec![(&o.opcname).into(), am.into(), (i as i32).into()],
        );
        result = false;
    }
    if !gist && !(has(4) || has(6)) {
        info(
            "operator class \"%s\" of access method %s is missing support function %d or %d",
            vec![(&o.opcname).into(), am.into(), 4.into(), 6.into()],
        );
        result = false;
    }
    (result, out)
}

/// spgvalidate and brinvalidate.
// matches src/backend/access/spgist/spgvalidate.c, src/backend/access/brin/brin_validate.c
// ponytail: spgvalidate calls the config function to learn the leaf type;
// here the leaf type is the declared one (opckeytype or the input type).
fn validate_spg_brin(cx: &IoCx, opclass: Oid) -> (bool, Vec<PgError>) {
    let cat = cx.cat;
    let o = cat.opclass(opclass).unwrap();
    let spg = o.opcmethod == 4000;
    let am = if spg { "spgist" } else { "brin" };
    let opcintype = o.opcintype;
    let fam = cat.opfamily(o.opcfamily).map_or("", |f| f.opfname.as_str());
    let mut ops: Vec<PgAmop> = cat.family_amops(o.opcfamily).cloned().collect();
    ops.sort_by_key(|a| (a.amoplefttype, a.amoprighttype, a.amopstrategy));
    let mut procs: Vec<PgAmproc> = cat.family_amprocs(o.opcfamily).cloned().collect();
    procs.sort_by_key(|a| (a.amproclefttype, a.amprocrighttype, a.amprocnum));
    let mut out = Vec::new();
    let mut info = |id: &'static str, args: Vec<Arg>| {
        out.push(PgError::new(
            Severity::Info,
            sqlstate::INVALID_OBJECT_DEFINITION,
            id,
            args,
        ));
    };
    let ty = |t: Oid| crate::analyze::format_type_be(cat, cx.sp, t);
    let mut result = true;
    let mut grouplist = groups(&ops, &procs);
    let (mut allfuncs, mut allops) = (0u64, 0u64);
    // spgist: the (left, right, leaf type) of the config function seen
    let mut config: Option<(Oid, Oid, Oid)> = None;
    for p in &procs {
        let (l, r) = (p.amproclefttype, p.amprocrighttype);
        let func = || Arg::from(format_procedure(cx, p.amproc));
        let f = p.amproc;
        if spg && l != r {
            info(
                "operator family \"%s\" of access method %s contains support function %s with different left and right input types",
                vec![fam.into(), am.into(), func()],
            );
            result = false;
        }
        let ok = if spg {
            match p.amprocnum {
                1 => {
                    let leaf = if o.opckeytype != 0 { o.opckeytype } else { l };
                    config = Some((l, r, leaf));
                    // compress isn't needed when the leaf type is the input type
                    if leaf == l {
                        grouplist.entry((l, r)).or_default().1 |= 1 << 6;
                    }
                    check_amproc(cx, f, VOID, 2, &[INTERNAL, INTERNAL])
                }
                2..=4 => check_amproc(cx, f, VOID, 2, &[INTERNAL, INTERNAL]),
                5 => check_amproc(cx, f, BOOL, 2, &[INTERNAL, INTERNAL]),
                6 => match config {
                    Some((cl, cr, leaf)) if cl == l && cr == r => {
                        check_amproc(cx, f, leaf, 1, &[l])
                    }
                    _ => false,
                },
                7 => check_amproc(cx, f, VOID, 1, &[INTERNAL]),
                _ => {
                    info(
                        "operator family \"%s\" of access method %s contains function %s with invalid support number %d",
                        vec![fam.into(), am.into(), func(), p.amprocnum.into()],
                    );
                    result = false;
                    continue;
                }
            }
        } else {
            match p.amprocnum {
                1 => check_amproc(cx, f, INTERNAL, 1, &[INTERNAL]),
                2 => check_amproc(cx, f, BOOL, 4, &[INTERNAL; 4]),
                3 => check_amproc(cx, f, BOOL, 3, &[INTERNAL, INTERNAL, INTERNAL, INT4]),
                4 => check_amproc(cx, f, BOOL, 3, &[INTERNAL; 3]),
                5 => check_amproc(cx, f, VOID, 1, &[INTERNAL]),
                11..=15 => true,
                _ => {
                    info(
                        "operator family \"%s\" of access method %s contains function %s with invalid support number %d",
                        vec![fam.into(), am.into(), func(), p.amprocnum.into()],
                    );
                    result = false;
                    continue;
                }
            }
        };
        if !ok {
            info(
                "operator family \"%s\" of access method %s contains function %s with wrong signature for support number %d",
                vec![fam.into(), am.into(), func(), p.amprocnum.into()],
            );
            result = false;
        }
        allfuncs |= 1 << p.amprocnum;
    }
    for a in &ops {
        let opname = || Arg::from(format_operator(cx, a.amopopr));
        if a.amopstrategy < 1 || a.amopstrategy > 63 {
            info(
                "operator family \"%s\" of access method %s contains operator %s with invalid strategy number %d",
                vec![fam.into(), am.into(), opname(), a.amopstrategy.into()],
            );
            result = false;
        } else if a.amoplefttype == a.amoprighttype {
            allops |= 1 << a.amopstrategy;
        }
        let mut rettype = BOOL;
        let bad_order = if spg && a.amoppurpose != b's' {
            rettype = cat.oper(a.amopopr).map_or(0, |o| o.oprresult);
            !cat.rows.opclass.iter().any(|c| {
                c.opcmethod == 403 && c.opcfamily == a.amopsortfamily && c.opcintype == rettype
            })
        } else {
            !spg && (a.amoppurpose != b's' || a.amopsortfamily != 0)
        };
        if bad_order {
            info(
                "operator family \"%s\" of access method %s contains invalid ORDER BY specification for operator %s",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
        let sig = cat.oper(a.amopopr).is_some_and(|op| {
            op.oprresult == rettype
                && op.oprkind == b'b'
                && op.oprleft == a.amoplefttype
                && op.oprright == a.amoprighttype
        });
        if !sig {
            info(
                "operator family \"%s\" of access method %s contains operator %s with wrong signature",
                vec![fam.into(), am.into(), opname()],
            );
            result = false;
        }
    }
    let mut opclassgroup = None;
    for (&(l, r), &(opset, funcset)) in &grouplist {
        if l == opcintype && r == opcintype {
            opclassgroup = Some((opset, funcset));
        }
        if spg {
            if opset == 0 {
                info(
                    "operator family \"%s\" of access method %s is missing operator(s) for types %s and %s",
                    vec![fam.into(), am.into(), ty(l).into(), ty(r).into()],
                );
                result = false;
            }
            // SP-GiST has no cross-type support functions
            if l != r {
                continue;
            }
            for i in 1..=7u32 {
                if funcset & (1 << i) != 0 || i == 7 {
                    continue;
                }
                info(
                    "operator family \"%s\" of access method %s is missing support function %d for type %s",
                    vec![fam.into(), am.into(), (i as i32).into(), ty(l).into()],
                );
                result = false;
            }
        } else {
            // cross-type operators with no support functions at all pass
            if funcset == 0 && l != r {
                continue;
            }
            if opset != allops {
                info(
                    "operator family \"%s\" of access method %s is missing operator(s) for types %s and %s",
                    vec![fam.into(), am.into(), ty(l).into(), ty(r).into()],
                );
                result = false;
            }
            if funcset != allfuncs {
                info(
                    "operator family \"%s\" of access method %s is missing support function(s) for types %s and %s",
                    vec![fam.into(), am.into(), ty(l).into(), ty(r).into()],
                );
                result = false;
            }
        }
    }
    if spg {
        if opclassgroup.is_none() {
            info(
                "operator class \"%s\" of access method %s is missing operator(s)",
                vec![(&o.opcname).into(), am.into()],
            );
            result = false;
        }
    } else {
        if opclassgroup.is_none_or(|g| g.0 != allops) {
            info(
                "operator class \"%s\" of access method %s is missing operator(s)",
                vec![(&o.opcname).into(), am.into()],
            );
            result = false;
        }
        for i in 1..=4u32 {
            if opclassgroup.is_some_and(|g| g.1 & (1 << i) != 0) {
                continue;
            }
            info(
                "operator class \"%s\" of access method %s is missing support function %d",
                vec![(&o.opcname).into(), am.into(), (i as i32).into()],
            );
            result = false;
        }
    }
    (result, out)
}
