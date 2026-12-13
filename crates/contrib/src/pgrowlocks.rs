//! contrib/pgrowlocks (pgrowlocks.c).

use crate::inspect::{
    LP_NORMAL, boold, is_new, item_id, max_off, open_name, rows, tid, u16_at, u32_at,
};
use ext::storage::Fork;
use ext::{Cx, Datum, Function, Library, Registry, Result, Rows, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "pgrowlocks",
    register: |r: &mut Registry| r.add("pgrowlocks", Function::WithCxSet(pgrowlocks)),
};

const HEAP_XMAX_LOCK_ONLY: u16 = 0x0080;
const HEAP_XMAX_EXCL_LOCK: u16 = 0x0040;
const HEAP_XMAX_KEYSHR_LOCK: u16 = 0x0010;
const HEAP_XMAX_SHR_LOCK: u16 = HEAP_XMAX_EXCL_LOCK | HEAP_XMAX_KEYSHR_LOCK;
const HEAP_XMAX_IS_MULTI: u16 = 0x1000;
const HEAP_KEYS_UPDATED: u16 = 0x2000;

const XID_ARRAY: u32 = 1011;
const TEXT_ARRAY: u32 = 1009;
const INT4_ARRAY: u32 = 1007;

/// `mxstatus` names as pgrowlocks prints them.
fn mode_name(status: u8) -> &'static str {
    match status {
        5 => "Update",
        4 => "No Key Update",
        3 => "For Update",
        2 => "For No Key Update",
        1 => "For Share",
        _ => "For Key Share",
    }
}

// matches contrib/pgrowlocks/pgrowlocks.c pgrowlocks
fn pgrowlocks(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Rows> {
    let (i, r) = open_name(cx, a[0].as_ref().unwrap())?;
    let name = r.name.as_str();
    if r.relkind == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is a partitioned table", name
        )
        .detail("Partitioned tables do not contain rows.", vec![]));
    } else if r.relkind != b'r' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not a table", name
        ));
    } else if r.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    // SELECT on the table, or membership in pg_stat_scan_tables
    if !cx.superuser() {
        let q = cx.query(
            "SELECT has_table_privilege($1, 'SELECT')",
            &[(ext::typoid::OID, Some(Datum::from_oid(r.oid)))],
            true,
            0,
        )?;
        let ok = q.rows[0][0].as_ref().is_some_and(|d| d.as_bool());
        if !ok && !cx.has_privs_of_role("pg_stat_scan_tables")? {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied for table %s", name
            ));
        }
    }
    let arr = |oid, s: String| cx.type_input(oid, &s, -1);
    let mut out = Vec::new();
    for blk in 0..i.nblocks(&r, Fork::Main)? {
        let p = i.read_page(&r, Fork::Main, blk)?;
        let p = &p[..];
        if is_new(p) {
            continue;
        }
        for off in 1..=max_off(p) {
            let id = item_id(p, off);
            if id.flags != LP_NORMAL || !i.heap_tuple_locked(p, blk, off)? {
                continue;
            }
            let t = &p[id.off as usize..];
            let (xmax, infomask, infomask2) = (u32_at(t, 4), u16_at(t, 20), u16_at(t, 18));
            let (multi, xids, modes, pids);
            if infomask & HEAP_XMAX_IS_MULTI != 0 {
                multi = true;
                let m = i.multixact_members(xmax)?;
                xids = format!(
                    "{{{}}}",
                    m.iter()
                        .map(|x| x.0.to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                );
                modes = format!(
                    "{{{}}}",
                    m.iter()
                        .map(|x| mode_name(x.1))
                        .collect::<Vec<_>>()
                        .join(",")
                );
                pids = format!(
                    "{{{}}}",
                    m.iter()
                        .map(|x| i.backend_xid_pid(x.0).to_string())
                        .collect::<Vec<_>>()
                        .join(",")
                );
            } else {
                multi = false;
                xids = format!("{{{xmax}}}");
                modes = format!(
                    "{{{}}}",
                    if infomask & HEAP_XMAX_LOCK_ONLY != 0 {
                        if infomask & HEAP_XMAX_SHR_LOCK == HEAP_XMAX_SHR_LOCK {
                            "For Share"
                        } else if infomask & HEAP_XMAX_KEYSHR_LOCK != 0 {
                            "For Key Share"
                        } else if infomask & HEAP_XMAX_EXCL_LOCK != 0 {
                            if infomask2 & HEAP_KEYS_UPDATED != 0 {
                                "For Update"
                            } else {
                                "For No Key Update"
                            }
                        } else {
                            "transient upgrade status"
                        }
                    } else if infomask2 & HEAP_KEYS_UPDATED != 0 {
                        "Update"
                    } else {
                        "No Key Update"
                    }
                );
                pids = format!("{{{}}}", i.backend_xid_pid(xmax));
            }
            out.push(vec![
                Some(tid(blk, off)),
                Some(Datum::from_oid(xmax)),
                boold(multi),
                Some(arr(XID_ARRAY, xids)?),
                Some(arr(TEXT_ARRAY, modes)?),
                Some(arr(INT4_ARRAY, pids)?),
            ]);
        }
    }
    rows(out)
}
