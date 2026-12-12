//! `pg_current_xact_id`, `pg_current_xact_id_if_assigned`,
//! `pg_current_snapshot`, `pg_snapshot_xip`, `pg_xact_status` and the
//! `txid_*` names for them (src/backend/utils/adt/xid8funcs.c), and the
//! commit timestamp functions (commit_ts.c). The
//! snapshot's xmin/xmax/visibility functions are in `types::builtins`.

use super::funcs::{FnCx, Native};
use errors::{Result, error, sqlstate};
use storage::TransactionId;
use types::Datum;

/// `FullTransactionIdFromAllowableAt`.
fn full_xid(next: u64, xid: TransactionId) -> u64 {
    if xid < 3 {
        return xid as u64;
    }
    let mut epoch = (next >> 32) as i64;
    if xid > next as u32 {
        epoch -= 1;
    }
    ((epoch as u64) << 32) | xid as u64
}

fn xact<'a>(cx: &FnCx<'_, 'a>) -> Result<&'a storage::Transaction> {
    cx.io.env.map(|e| e.xact).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "pg_current_xact_id" => Scalar(|cx, _| {
            let x = xact(cx)?;
            // assign first: read before, another session's newer xid could
            // leave ours above `next` (wrongly taken as the previous epoch)
            let xid = x.top_xid()?;
            let next = x.cluster().next_full_xid();
            Ok(Some(Datum::from_i64(full_xid(next, xid) as i64)))
        }),
        "pg_current_xact_id_if_assigned" => Scalar(|cx, _| {
            let x = xact(cx)?;
            let next = x.cluster().next_full_xid();
            Ok(x.top_xid_if_any()
                .map(|xid| Datum::from_i64(full_xid(next, xid) as i64)))
        }),
        "pg_current_snapshot" => Scalar(|cx, _| {
            let x = xact(cx)?;
            let next = x.cluster().next_full_xid();
            let s = cx
                .io
                .env
                .and_then(|e| e.snapshot.cloned())
                .unwrap_or_else(|| x.snapshot());
            let mut xip: Vec<u64> = s.xip.iter().map(|&v| full_xid(next, v)).collect();
            xip.sort_unstable();
            xip.dedup();
            let snap = types::xid::Snapshot {
                xmin: full_xid(next, s.xmin),
                xmax: full_xid(next, s.xmax),
                xip,
            };
            Ok(Some(Datum::from_bytes(snap.to_bytes())))
        }),
        // matches src/backend/utils/time/snapmgr.c pg_export_snapshot
        "pg_export_snapshot" => Scalar(|cx, _| {
            let env = cx.io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            let snap = env.snapshot.cloned().unwrap_or_else(|| env.xact.snapshot());
            let iso = env
                .guc
                .guc()
                .get("transaction_isolation")
                .unwrap_or_default();
            let db = cx.io.cat.db.oid;
            let who = (
                env.session.backend_pid,
                db,
                crate::snapmgr::iso_level(&iso),
                env.read_only,
            );
            let name =
                crate::snapmgr::export(env.xact, &snap, who, &env.session.exported_snapshots)?;
            Ok(Some(Datum::from_bytes(name.into_bytes())))
        }),
        "pg_snapshot_xip" => Set(|_, a| {
            let snap = a[0].as_ref().unwrap().as_bytes();
            let rows: Vec<_> = types::xid::pg_snapshot_xip(snap)
                .into_iter()
                .map(|v| Ok(vec![Some(Datum::from_i64(v as i64))]))
                .collect();
            Ok(Box::new(rows.into_iter()))
        }),
        // matches src/backend/utils/adt/xid.c xid_age
        "xid_age" => Scalar(|cx, a| {
            let xid = a[0].as_ref().unwrap().as_oid();
            // permanent xids are infinitely old
            if xid < 3 {
                return Ok(Some(Datum::from_i32(i32::MAX)));
            }
            let now = xact(cx)?.stable_latest_xid();
            Ok(Some(Datum::from_i32(now.wrapping_sub(xid) as i32)))
        }),
        "pg_xact_status" => Scalar(|cx, a| {
            let x = xact(cx)?;
            let c = x.cluster();
            let fxid = a[0].as_ref().unwrap().as_i64() as u64;
            let xid = fxid as u32;
            if xid == 0 {
                return Ok(None);
            }
            if xid >= 3 && fxid >= c.next_full_xid() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "transaction ID %llu is in the future", fxid as i64
                ));
            }
            // older than oldestClogXid (the checkpoint's oldestXid; we never
            // truncate pg_xact)
            if xid >= 3 && (xid.wrapping_sub(c.control.oldest_xid) as i32) < 0 {
                return Ok(None);
            }
            let s = if x.is_current(xid) || c.xid_in_progress(xid) {
                "in progress"
            } else if c.xid_did_commit(xid)? {
                "committed"
            } else {
                "aborted"
            };
            Ok(Some(Datum::from_bytes(s.as_bytes())))
        }),
        // commit_ts.c
        "pg_xact_commit_timestamp" => Scalar(|cx, a| {
            let c = xact(cx)?.cluster();
            let xid = a[0].as_ref().unwrap().as_oid();
            Ok(c.commit_ts.get(&c.smgr, xid)?.map(|t| Datum::from_i64(t.0)))
        }),
        "pg_xact_commit_timestamp_origin" => Set(|cx, a| {
            let c = xact(cx)?.cluster();
            let xid = a[0].as_ref().unwrap().as_oid();
            let row = match c.commit_ts.get(&c.smgr, xid)? {
                Some((ts, node)) => vec![
                    Some(Datum::from_i64(ts)),
                    Some(Datum::from_oid(node as u32)),
                ],
                None => vec![None, None],
            };
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        "pg_last_committed_xact" => Set(|cx, _| {
            let (xid, ts, node) = xact(cx)?.cluster().commit_ts.latest()?;
            let row = if xid >= 3 {
                vec![
                    Some(Datum::from_oid(xid)),
                    Some(Datum::from_i64(ts)),
                    Some(Datum::from_oid(node as u32)),
                ]
            } else {
                vec![None, None, None]
            };
            Ok(Box::new(std::iter::once(Ok(row))))
        }),
        _ => return None,
    })
}
