//! Index conditions from pattern matches (src/backend/utils/adt/like_support.c
//! `like_regex_support`, `text_starts_with_support`'s
//! `SupportRequestIndexCondition`, `match_pattern_prefix`): `x LIKE 'abc%'`,
//! `x ~ '^abc'`, `x ^@ 'abc'` and `starts_with(x, 'abc')` give a btree
//! `x >= 'abc' AND x < 'abd'` (or `x = 'abc'` for an exact pattern), SP-GiST
//! text `x ^@ 'abc'`. The original clause stays as a filter (lossy).
//!
//! Collations are all C here (deterministic, `collate_is_c`).

use crate::nodes::*;
use catalog::CatalogSnapshot;
use storage::Oid;
use types::{Datum, typoid};

const TEXT_PATTERN_BTREE_FAM_OID: Oid = 2095;
const BPCHAR_PATTERN_BTREE_FAM_OID: Oid = 2097;
const TEXT_SPGIST_FAM_OID: Oid = 4017;

#[derive(Clone, Copy, PartialEq)]
enum Ptype {
    Like,
    LikeIc,
    Regex,
    RegexIc,
    Prefix,
}

#[derive(PartialEq)]
enum PrefixStatus {
    None,
    Partial,
    Exact,
}

/// `get_index_clause_from_support` with a pattern support function:
/// the index quals for `clause` (an operator or function call on
/// `funcid`) whose argument `indexarg` is the index column, if any.
pub(super) fn index_condition(
    cat: &CatalogSnapshot,
    clause: &Expr,
    funcid: Oid,
    indexarg: usize,
    opfamily: Oid,
    indexcollation: Oid,
) -> Option<(Vec<Expr>, bool)> {
    let args = match clause {
        Expr::Op(o) => &o.args,
        Expr::Func(f) => &f.args,
        _ => return None,
    };
    if let Some(s) = super::support::ext_support(cat, funcid) {
        let col = &super::support::no_col;
        let cpu = super::support::CPU_OPERATOR_COST;
        let index = ext::planner::IndexColumn {
            indexarg,
            opfamily,
            collation: indexcollation,
        };
        let coll = clause.collation();
        let c = super::support::with_call(cat, funcid, args, coll, col, cpu, |cx, c| {
            s.index_condition(cx, c, &index)
        })?;
        let quals = (c.quals.iter())
            .map(|q| super::support::host_expr(cat, q, args))
            .collect::<Option<Vec<_>>>()?;
        return Some((quals, c.lossy));
    }
    let sname = super::support::internal_support(cat, funcid);
    if sname == "network_subset_support" {
        return network_subset(cat, clause, funcid, indexarg, opfamily).map(|q| (q, true));
    }
    let ptype = match sname {
        "textlike_support" => Ptype::Like,
        "texticlike_support" => Ptype::LikeIc,
        "textregexeq_support" => Ptype::Regex,
        "texticregexeq_support" => Ptype::RegexIc,
        "text_starts_with_support" => Ptype::Prefix,
        _ => return None,
    };
    if indexarg != 0 {
        return None;
    }
    let [left, right] = args.as_slice() else {
        return None;
    };
    match_pattern_prefix(cat, left, right, ptype, opfamily, indexcollation).map(|q| (q, true))
}

/// `network_subset_support` / `match_network_function` /
/// `match_network_subset` (network.c): `i << c` gives
/// `i > network_scan_first(c) AND i <= network_scan_last(c)` (`>=` for
/// `<<=`), the indexkey on the side of the subnet.
fn network_subset(
    cat: &CatalogSnapshot,
    clause: &Expr,
    funcid: Oid,
    indexarg: usize,
    opfamily: Oid,
) -> Option<Vec<Expr>> {
    let args = match clause {
        Expr::Op(o) => &o.args,
        Expr::Func(f) => &f.args,
        _ => return None,
    };
    let [l, r] = args.as_slice() else {
        return None;
    };
    let (sub_side, is_eq) = match (super::support::internal(cat, funcid), indexarg) {
        ("network_sub", 0) => (true, false),
        ("network_subeq", 0) => (true, true),
        ("network_sup", 1) => (false, false),
        ("network_supeq", 1) => (false, true),
        _ => return None,
    };
    let (key, Expr::Const(c)) = (if sub_side { (l, r) } else { (r, l) }) else {
        return None;
    };
    let v = c.value.as_ref()?.as_bytes();
    let in_family = |op: Oid| {
        cat.amops_of(op)
            .any(|a| a.amopfamily == opfamily && a.amoppurpose == b's')
    };
    let (ge, le) = (if is_eq { 1206 } else { 1205 }, 1204);
    if !in_family(ge) || !in_family(le) {
        return None;
    }
    let mk = |opno: Oid, v: Vec<u8>| {
        Expr::Op(OpExpr {
            kind: OpKind::Op,
            opno,
            opfuncid: cat.oper(opno).map_or(0, |o| o.oprcode),
            opresulttype: typoid::BOOL,
            opretset: false,
            opcollid: 0,
            inputcollid: 0,
            args: vec![
                key.clone(),
                Expr::Const(Const {
                    consttype: typoid::INET,
                    consttypmod: -1,
                    constcollid: 0,
                    constlen: -1,
                    value: Some(Datum::from_bytes(v)),
                    location: Loc(-1),
                }),
            ],
            location: Loc(-1),
        })
    };
    let last = types::network::inet_set_masklen(&types::network::network_broadcast(v), -1).ok()?;
    Some(vec![
        mk(ge, types::network::network_network(v)),
        mk(le, last),
    ])
}

/// `match_pattern_prefix`.
fn match_pattern_prefix(
    cat: &CatalogSnapshot,
    left: &Expr,
    right: &Expr,
    ptype: Ptype,
    opfamily: Oid,
    indexcollation: Oid,
) -> Option<Vec<Expr>> {
    let Expr::Const(patt) = right else {
        return None;
    };
    let (status, prefix) = pattern_fixed_prefix(patt, ptype)?;
    if status == PrefixStatus::None {
        return None;
    }
    // (eq, lt, ge, prefix operators), the prefix's type
    let (eq, lt, ge, pre, rtype) = match left.typ() {
        typoid::TEXT if opfamily == TEXT_PATTERN_BTREE_FAM_OID => (98, 2314, 2317, 0, typoid::TEXT),
        typoid::TEXT if opfamily == TEXT_SPGIST_FAM_OID => (98, 2314, 2317, 3877, typoid::TEXT),
        typoid::TEXT => (98, 664, 667, 0, typoid::TEXT),
        typoid::NAME => (254, 255, 257, 0, typoid::TEXT),
        typoid::BPCHAR if opfamily == BPCHAR_PATTERN_BTREE_FAM_OID => {
            (1054, 2326, 2329, 0, typoid::BPCHAR)
        }
        typoid::BPCHAR => (1054, 1058, 1061, 0, typoid::BPCHAR),
        typoid::BYTEA => (1955, 1957, 1960, 0, typoid::BYTEA),
        _ => return None,
    };
    let in_family = |op: Oid| {
        cat.amops_of(op)
            .any(|a| a.amopfamily == opfamily && a.amoppurpose == b's')
    };
    let konst = |v: Vec<u8>| {
        Expr::Const(Const {
            consttype: rtype,
            consttypmod: -1,
            // like_support.c string_to_const / string_to_bytea_const
            constcollid: match rtype {
                typoid::BYTEA => 0,
                _ => 100, // DEFAULT_COLLATION_OID
            },
            constlen: -1,
            value: Some(Datum::from_bytes(v)),
            location: Loc(-1),
        })
    };
    let op = |opno: Oid, v: Vec<u8>| {
        Expr::Op(OpExpr {
            kind: OpKind::Op,
            opno,
            opfuncid: cat.oper(opno).map_or(0, |o| o.oprcode),
            opresulttype: typoid::BOOL,
            opretset: false,
            opcollid: 0,
            inputcollid: indexcollation,
            args: vec![left.clone(), konst(v)],
            location: Loc(-1),
        })
    };
    if status == PrefixStatus::Exact {
        return in_family(eq).then(|| vec![op(eq, prefix)]);
    }
    if pre != 0 && in_family(pre) {
        return Some(vec![op(pre, prefix)]);
    }
    if !in_family(ge) {
        return None;
    }
    let mut out = vec![op(ge, prefix.clone())];
    if in_family(lt)
        && let Some(g) = make_greater_string(prefix, rtype == typoid::BYTEA)
    {
        out.push(op(lt, g));
    }
    Some(out)
}

/// `pattern_fixed_prefix`: how much of the pattern is fixed, and that
/// prefix.
fn pattern_fixed_prefix(patt: &Const, ptype: Ptype) -> Option<(PrefixStatus, Vec<u8>)> {
    let p = patt.value.as_ref()?.as_bytes();
    Some(match ptype {
        Ptype::Prefix => (PrefixStatus::Partial, p.to_vec()),
        Ptype::Like | Ptype::LikeIc => like_fixed_prefix(p, ptype == Ptype::LikeIc),
        Ptype::Regex | Ptype::RegexIc => {
            let mut cache = types::regexp::RegexCache::new();
            match types::regexp::regexp_fixed_prefix(&mut cache, p, ptype == Ptype::RegexIc).ok()? {
                None => (PrefixStatus::None, Vec::new()),
                Some((s, true)) => (PrefixStatus::Exact, s),
                Some((s, false)) => (PrefixStatus::Partial, s),
            }
        }
    })
}

/// `like_fixed_prefix` / `like_fixed_prefix_ci` (C ctype: the ASCII
/// letters are the cased characters).
fn like_fixed_prefix(p: &[u8], ci: bool) -> (PrefixStatus, Vec<u8>) {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < p.len() {
        if p[pos] == b'%' || p[pos] == b'_' {
            break;
        }
        if p[pos] == b'\\' {
            pos += 1;
            if pos >= p.len() {
                break;
            }
        }
        if ci && p[pos].is_ascii_alphabetic() {
            break;
        }
        out.push(p[pos]);
        pos += 1;
    }
    let status = if pos == p.len() {
        PrefixStatus::Exact
    } else if !out.is_empty() {
        PrefixStatus::Partial
    } else {
        PrefixStatus::None
    };
    (status, out)
}

/// `make_greater_string` (C collation): the shortest string greater than
/// every string starting with `s`, by bumping its last character
/// (`pg_utf8_increment`: within the same byte length; bytea: the last
/// byte), dropping characters that can't be bumped.
fn make_greater_string(mut s: Vec<u8>, bytea: bool) -> Option<Vec<u8>> {
    while !s.is_empty() {
        if bytea {
            let last = s.len() - 1;
            if s[last] < 0xFF {
                s[last] += 1;
                return Some(s);
            }
            s.pop();
            continue;
        }
        let text = String::from_utf8_lossy(&s).into_owned();
        let c = text.chars().next_back()?;
        let cut = text.len() - c.len_utf8();
        let mut n = c as u32 + 1;
        if (0xD800..0xE000).contains(&n) {
            n = 0xE000;
        }
        let bumped =
            char::from_u32(n).filter(|b| b.len_utf8() == c.len_utf8() && (c as u32) != 0x7F);
        let mut t = text.as_bytes()[..cut].to_vec();
        if let Some(b) = bumped {
            let mut buf = [0; 4];
            t.extend_from_slice(b.encode_utf8(&mut buf).as_bytes());
            return Some(t);
        }
        s = t;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let (st, p) = like_fixed_prefix(b"abc%", false);
        assert!(st == PrefixStatus::Partial && p == b"abc");
        let (st, p) = like_fixed_prefix(b"a\\%c", false);
        assert!(st == PrefixStatus::Exact && p == b"a%c");
        let (st, _) = like_fixed_prefix(b"%abc", false);
        assert!(st == PrefixStatus::None);
        let (st, p) = like_fixed_prefix(b"12ab%", true);
        assert!(st == PrefixStatus::Partial && p == b"12");
        assert_eq!(make_greater_string(b"abc".to_vec(), false).unwrap(), b"abd");
        assert_eq!(
            make_greater_string(b"ab\x7f".to_vec(), false).unwrap(),
            b"ac"
        );
        assert_eq!(
            make_greater_string("aé".as_bytes().to_vec(), false).unwrap(),
            "aê".as_bytes()
        );
        assert_eq!(make_greater_string(b"a\xff".to_vec(), true).unwrap(), b"b");
    }
}
