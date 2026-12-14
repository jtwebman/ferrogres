//! REPACK (CONCURRENTLY)'s decoding of the changes made while the table
//! is copied (src/backend/commands/repack.c `check_concurrent_repack_requirements`,
//! `process_concurrent_changes`, `apply_concurrent_*`, `find_target_tuple`;
//! repack_worker.c `repack_setup_logical_decoding`).
//!
//! Stock runs the decoding in a background worker that spills the
//! changes to files; here the REPACK session decodes the WAL itself
//! (it holds no xid until the slot is consistent, so it never waits for
//! itself): a temporary slot `pg_repack_<pid>` (it makes the WAL carry
//! what decoding needs, and holds that WAL), a snapshot builder whose
//! consistent point gives the copy's snapshot, and a reorder buffer kept
//! to the table's files (spilling to the slot's folder past
//! `logical_decoding_work_mem`). Committed transactions' changes are applied to
//! the new heap by the replica identity index. The slot goes when
//! [`Concurrent`] is dropped; a crash loses it with the uncommitted new
//! files, and the old table is untouched.

use crate::QueryCtx;
use crate::exec::expr::Row;
use crate::indexcmds::IndexInfo;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use std::collections::HashMap;
use storage::logical::{Change, Decoder, Event, HistoricSnapshot, Txn};
use storage::xlog::Lsn;
use storage::{Oid, RelFileLocator, heapam};
use types::Datum;

const HEAP_TABLE_AM_OID: Oid = 2;

fn cannot_code(code: errors::SqlState, rel: &str) -> errors::PgError {
    error!(
        code,
        "cannot execute %s on relation \"%s\"", "REPACK (CONCURRENTLY)", rel
    )
}

fn cannot(rel: &str) -> errors::PgError {
    cannot_code(sqlstate::FEATURE_NOT_SUPPORTED, rel)
}

/// An error of what stock's decoding worker does, as its leader
/// re-raises it (`ProcessRepackMessage`).
fn worker(mut e: errors::PgError) -> errors::PgError {
    let me = errors::Msg {
        id: "REPACK decoding worker",
        args: errors::args![],
    };
    e.context = Some(match e.context.take() {
        Some(cx) => errors::Msg {
            id: "%s\n%s",
            args: errors::args![cx, me],
        },
        None => me,
    });
    e
}

/// `check_concurrent_repack_requirements`: the replica identity index.
pub(crate) fn check_requirements(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> Result<Oid> {
    let rel = cat.rel(relid).unwrap();
    let name = rel.relname.as_str();
    if ctx.guc.guc().enum_str("wal_level") == "minimal" {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot execute %s in this configuration", "REPACK (CONCURRENTLY)"
        )
        .detail(
            "This operation requires \"wal_level\" to be set to \"replica\" or higher.",
            errors::args![],
        ));
    }
    let detail = |e: errors::PgError, d: &'static str| e.detail(d, errors::args![]);
    if rel.relam != HEAP_TABLE_AM_OID && rel.relkind != b'm' && rel.relkind != b't' {
        return Err(detail(
            cannot(name),
            "This operation is only supported for the \"heap\" access method.",
        ));
    }
    // IsCatalogRelation
    if relid < crate::cluster::FIRST_UNPINNED_OBJECT_ID {
        return Err(detail(
            cannot(name),
            "This operation is not supported for system catalogs.",
        ));
    }
    let user_catalog = (rel.reloptions.iter().flatten())
        .filter_map(|o| o.strip_prefix("user_catalog_table="))
        .any(|v| types::parse_bool(v) == Some(true));
    if user_catalog {
        return Err(detail(
            cannot(name),
            "This operation is not supported for user catalog tables.",
        ));
    }
    if rel.relkind == b't' {
        return Err(detail(
            cannot(name),
            "This operation is not supported for TOAST tables.",
        ));
    }
    let prereq = cannot_code(sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE, name);
    if rel.relpersistence != b'p' {
        return Err(detail(
            prereq,
            "This operation is only supported for permanent relations.",
        ));
    }
    if rel.relkind == b'm' {
        return Err(detail(
            cannot(name),
            crate::tablecmds::relkind_detail(rel.relkind),
        ));
    }
    if matches!(rel.relreplident, b'n' | b'f') {
        let what = if rel.relreplident == b'n' {
            "REPLICA IDENTITY NOTHING"
        } else {
            "REPLICA IDENTITY FULL"
        };
        return Err(prereq.detail(
            "This operation does not support tables with %s.",
            errors::args![what],
        ));
    }
    // RelationGetIndexList's rd_pkindex / rd_replidindex
    let (mut pk, mut pk_deferrable, mut candidate) = (None, false, None);
    let mut ixs: Vec<_> = cat.indexes_of(relid).filter(|i| i.indislive).collect();
    ixs.sort_by_key(|i| i.indexrelid);
    for i in ixs {
        if !i.indisunique || i.indpred.is_some() {
            continue;
        }
        if i.indisprimary && i.indisvalid {
            pk = Some(i.indexrelid);
            pk_deferrable = !i.indimmediate;
        }
        if i.indimmediate && i.indisvalid && i.indisreplident {
            candidate = Some(i.indexrelid);
        }
    }
    let ident = match rel.relreplident {
        b'd' if !pk_deferrable => pk,
        b'i' => candidate,
        _ => None,
    };
    match ident {
        Some(i) => Ok(i),
        None if pk.is_some() && pk_deferrable => Err(cannot(name)
            .detail(
                "This operation does not support deferrable primary keys.",
                errors::args![],
            )
            .hint(
                "Use ALTER TABLE ... REPLICA IDENTITY USING INDEX to designate another index as replica identity.",
                errors::args![],
            )),
        None => Err(prereq.detail(
            "Relation \"%s\" has no identity index.",
            errors::args![name],
        )),
    }
}

/// The decoding of the table's changes (stock's decoding worker).
pub(crate) struct Concurrent {
    c: std::sync::Arc<storage::Cluster>,
    slot: String,
    pid: i32,
    dec: Decoder,
    next: Lsn,
    prev: Option<Lsn>,
    /// The table's and its TOAST table's files (as they were).
    heap: RelFileLocator,
    toast: Option<RelFileLocator>,
    relid: Oid,
    toastrelid: Oid,
    ident: Oid,
}

impl Drop for Concurrent {
    fn drop(&mut self) {
        let _ = self.c.slots.drop_slot(&self.c.smgr, &self.slot, self.pid);
    }
}

/// The table's changes of committed transaction, in order.
enum Op {
    Insert(Row),
    /// The old row's key (if logged: it changed), the new row and the
    /// columns whose out-of-line values weren't logged (unchanged).
    Update(Option<Row>, Row, Vec<usize>),
    Delete(Row),
}

impl Concurrent {
    /// `repack_setup_logical_decoding` + `DecodingContextFindStartpoint`
    /// for table `relid`; also the snapshot to copy it with
    /// (`export_initial_snapshot`).
    pub(crate) fn start(
        ctx: &QueryCtx,
        cat: &CatalogSnapshot,
        relid: Oid,
        ident: Oid,
    ) -> Result<(Concurrent, HistoricSnapshot)> {
        let x = ctx.xact;
        let c = x.cluster();
        let pid = ctx.session.backend_pid;
        let slot = format!("pg_repack_{pid}");
        let db = cat.db.oid;
        // CheckSlotRequirements(repack)
        let max = ctx.guc.guc().int("max_repack_replication_slots").max(0) as usize;
        if max == 0 {
            return Err(worker(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "REPACK can only be used if \"%s\" > 0", "max_repack_replication_slots"
            )));
        }
        let heap = cat.locator(c, relid)?;
        let toastrelid = cat.rel(relid).map_or(0, |r| r.reltoastrelid);
        let toast = (toastrelid != 0)
            .then(|| cat.locator(c, toastrelid))
            .transpose()?;
        (c.slots)
            .create_with(
                &c.smgr,
                (&slot, true),
                max,
                None,
                pid,
                Some((db, storage::slot::REPACK_PLUGIN, false, false)),
            )
            .map_err(worker)?;
        let mut dec = Decoder::new(db, &[]);
        // past logical_decoding_work_mem the changes go to the slot's folder
        let kb = ctx.guc.guc().int("logical_decoding_work_mem").max(64) as usize;
        dec.set_spill(storage::logical::Spill {
            cluster: c.clone(),
            slot: slot.clone(),
            limit: kb * 1024,
        });
        dec.only = Some(
            std::iter::once(heap.rel)
                .chain(toast.map(|t| t.rel))
                .collect(),
        );
        let mut me = Concurrent {
            c: c.clone(),
            slot,
            pid,
            dec,
            next: 0,
            prev: None,
            heap,
            toast,
            relid,
            toastrelid,
            ident,
        };
        c.ensure_logical_decoding_enabled(x)?;
        let (start, end, xmin) = c.log_standby_snapshot()?;
        c.flush_wal(end)?;
        // the WAL from here stays while the slot lives
        (c.slots).set_logical_progress(
            &c.smgr,
            &me.slot,
            0,
            Some((start, xmin, Vec::new())),
            false,
        )?;
        me.next = start;
        loop {
            let (flushed, ..) = c.wal_flush_info()?;
            if me.decode(ctx, flushed, true, &mut |_, _| Ok(()))? {
                let snap = me.dec.initial_historic_snapshot();
                // SnapBuildInitialSnapshot: a transaction is committed to
                // the snapshot once its commit record is decoded, but to
                // MVCC only once it has left the running set: wait for it
                let w = storage::lmgr::Wait {
                    cancel: ctx.cancel,
                    lock_timeout: ctx.guc.guc().int("lock_timeout").max(0) as u32,
                    rel: "",
                };
                for &xid in &snap.committed {
                    if c.xid_in_progress(xid) {
                        x.xact_wait(xid, &w, storage::lmgr::Oper::None, (0, 0))
                            .map_err(worker)?;
                    }
                }
                return Ok((me, snap));
            }
            // SnapBuildWaitSnapshot: through the lock manager, so the
            // deadlock detector sees REPACK waiting for them (stock's
            // worker is in REPACK's lock group)
            let waits = me.dec.waiting_for().to_vec();
            if waits.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            // the worker adopts the leader's lock_timeout
            let w = storage::lmgr::Wait {
                cancel: ctx.cancel,
                lock_timeout: ctx.guc.guc().int("lock_timeout").max(0) as u32,
                rel: "",
            };
            for xid in waits {
                x.xact_wait(xid, &w, storage::lmgr::Oper::None, (0, 0))
                    .map_err(|mut e| {
                        if e.code == sqlstate::QUERY_CANCELED {
                            // the leader's own cancel (it waits for the worker)
                            e.context = None;
                            return e;
                        }
                        worker(e)
                    })?;
            }
            // XLOG_RUNNING_XACTS again, now that they have ended
            let (_, end, _) = c.log_standby_snapshot()?;
            c.flush_wal(end)?;
        }
    }

    /// Read the WAL up to `end`, handing each committed transaction to
    /// `apply`. `until_consistent`: stop right after the record that makes
    /// the snapshot consistent (true if it did).
    fn decode(
        &mut self,
        ctx: &QueryCtx,
        end: Lsn,
        until_consistent: bool,
        apply: &mut dyn FnMut(&mut Self, &Txn) -> Result<()>,
    ) -> Result<bool> {
        let c = self.c.clone();
        let mut rd = crate::exec::logicalfuncs::reader(&c)?;
        while self.next < end {
            let r = match rd.read(self.next, self.prev)? {
                Ok(r) => r,
                Err(e) => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "could not find record for logical decoding: %s",
                        e.message.render()
                    ));
                }
            };
            let evs = self.dec.process(&r)?;
            self.prev = Some(r.lsn);
            self.next = if r.rmid == storage::xlog::RM_XLOG_ID && r.op() == 0x40 {
                r.end.next_multiple_of(rd.seg_size())
            } else {
                r.end
            };
            crate::indexcmds::ctx_check_cancel(ctx)?;
            let mut consistent = false;
            for ev in evs {
                match ev {
                    Event::Commit(txn) => apply(self, &txn)?,
                    Event::Consistent(_) => consistent = true,
                    _ => {} // (no streaming or two-phase decoding here)
                }
            }
            if until_consistent && consistent {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The table's changes in `txn`, TOAST values put back together
    /// (`ReorderBufferToastReplace`), as rows of `cat` (the catalogs
    /// before the rewrite: same columns).
    fn ops(
        &self,
        cat: &CatalogSnapshot,
        txn: &Txn,
        each: &mut dyn FnMut(Op) -> Result<()>,
    ) -> Result<()> {
        let c = &*self.c;
        let desc = cat.tuple_desc(self.relid);
        let cols = cat.columns(self.relid);
        let tdesc = cat.tuple_desc(self.toastrelid);
        let same =
            |a: &RelFileLocator, b: &RelFileLocator| (a.spc, a.db, a.rel) == (b.spc, b.db, b.rel);
        let mut chunks: HashMap<Oid, Vec<(i32, Vec<u8>)>> = HashMap::new();
        let mut it = txn.changes();
        while let Some(q) = it.next()? {
            let rel = match &q.change {
                Change::Insert { rel, .. }
                | Change::Update { rel, .. }
                | Change::Delete { rel, .. } => *rel,
                _ => continue,
            };
            if let (Some(t), Change::Insert { new, .. }) = (&self.toast, &q.change)
                && same(&rel, t)
            {
                let tup = storage::HeapTuple::parse(new.clone(), (0, 0), 0)?;
                let v = tup.deform_with(&tdesc, &mut |_| Ok(Vec::new()))?;
                if let (Some(Some(id)), Some(Some(seq)), Some(Some(data))) =
                    (v.first(), v.get(1), v.get(2))
                {
                    (chunks.entry(id.as_oid()).or_default())
                        .push((seq.as_i32(), data.as_bytes().to_vec()));
                }
                continue;
            }
            if !same(&rel, &self.heap) {
                continue;
            }
            let row = |t: &[u8]| -> Result<(Row, Vec<usize>)> {
                let tup = storage::HeapTuple::parse(t.to_vec(), (0, 0), 0)?;
                let natts = tup.natts();
                let mut missing = Vec::new();
                let mut v = tup.deform_with(&desc, &mut |p| {
                    let Some(ch) = chunks.get(&p.valueid) else {
                        missing.push(p.valueid);
                        return Ok(Vec::new());
                    };
                    let mut ch = ch.clone();
                    ch.sort_by_key(|c| c.0);
                    let data: Vec<u8> = ch.into_iter().flat_map(|c| c.1).collect();
                    if !p.is_compressed() {
                        return Ok(data);
                    }
                    let Some(tc) = data.get(..4) else {
                        return Err(error!(sqlstate::DATA_CORRUPTED, "invalid varlena header"));
                    };
                    types::varlena::decompress(
                        u32::from_le_bytes(tc.try_into().unwrap()),
                        &data[4..],
                    )
                })?;
                storage::dbenc::from_disk(
                    || storage::dbenc::of(c, self.heap.db),
                    Some(c),
                    &storage::dbenc::types(c, self.heap.db),
                    &desc,
                    &mut v,
                )?;
                let mut unchanged = Vec::new();
                for (i, d) in v.iter_mut().enumerate() {
                    if cols[i].attisdropped {
                        *d = None;
                    } else if d.is_none() && i >= natts {
                        *d = cols[i].missing_value();
                    } else if let Some(Datum::Toasted(tz)) = d
                        && tz.chunk_id.is_some_and(|id| missing.contains(&id))
                    {
                        unchanged.push(i);
                    }
                }
                Ok((v, unchanged))
            };
            let op = match &q.change {
                Change::Insert { new, .. } => Op::Insert(row(new)?.0),
                Change::Update {
                    old,
                    new: Some(new),
                    ..
                } => {
                    let old = old.as_deref().map(row).transpose()?.map(|r| r.0);
                    let (new, unchanged) = row(new)?;
                    Op::Update(old, new, unchanged)
                }
                Change::Delete { old: Some(old), .. } => Op::Delete(row(old)?.0),
                _ => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "incomplete change of relation \"%s\" in WAL",
                        cat.rel(self.relid).map_or("", |r| r.relname.as_str())
                    ));
                }
            };
            // ReorderBufferToastReset: the chunks belong to this row
            chunks.clear();
            each(op)?;
        }
        Ok(())
    }

    /// `process_concurrent_changes`: decode what was flushed by now and
    /// apply it to the table's new files (`cur`: the catalogs with them;
    /// `old`: as they were).
    pub(crate) fn catch_up(
        &mut self,
        ctx: &QueryCtx,
        old: &CatalogSnapshot,
        cur: &CatalogSnapshot,
        prog: &crate::pgstat::Progress,
    ) -> Result<()> {
        use crate::cluster::{P_TUPLES_DELETED, P_TUPLES_INSERTED, P_TUPLES_UPDATED};
        prog.set(crate::cluster::P_PHASE, crate::cluster::PHASE_CATCH_UP);
        let c = self.c.clone();
        // XLogFlush(GetXLogInsertEndRecPtr()): asynchronous commits too
        c.flush_wal(c.end_lsn()?)?;
        let (end, ..) = c.wal_flush_info()?;
        let cctx = QueryCtx {
            catalog: cur,
            ..*ctx
        };
        let cx = crate::copy::bare_cx(&cctx);
        let x = ctx.xact;
        let relid = self.relid;
        let heap = cur.locator(&c, relid)?;
        let desc = cur.tuple_desc(relid);
        let ixs = crate::indexcmds::open_indexes(cur, &c, relid)?;
        let relname = cur.rel(relid).map_or(String::new(), |r| r.relname.clone());
        let failed = |what: &str| {
            error!(
                sqlstate::T_R_SERIALIZATION_FAILURE,
                "could not apply concurrent %s on relation \"%s\"",
                what,
                relname.as_str()
            )
        };
        let ident = self.ident;
        // find_target_tuple: the row with this identity key
        let find = |key: &Row| -> Result<storage::heap::Tid> {
            let ix = ixs
                .iter()
                .find(|i| i.oid == ident)
                .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "could not find identity index"))?;
            crate::indexcmds::find_conflict(&cx, heap, ix, key)?
                .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "could not find target tuple"))
        };
        let index = |row: &Row, tid| -> Result<()> {
            crate::indexcmds::insert_entries(&cx, heap, &ixs as &[IndexInfo], row, tid)
        };
        self.decode(ctx, end, false, &mut |me, txn| {
            me.ops(old, txn, &mut |op| {
                // the changes so far are visible to the lookups
                x.command_counter_increment()?;
                match op {
                    Op::Insert(row) => {
                        let tid = heapam::insert(x, heap, &desc, &row)?;
                        index(&row, tid)?;
                        prog.add(P_TUPLES_INSERTED, 1);
                    }
                    Op::Update(key, mut row, unchanged) => {
                        let tid = find(key.as_ref().unwrap_or(&row))?;
                        // prepare_concurrent_update: values not logged are
                        // the target row's
                        if !unchanged.is_empty()
                            && let Some(t) = heapam::read_tuple(&c, heap, tid)?
                        {
                            let v = t.deform(&c, cur, &desc)?;
                            for i in unchanged {
                                row[i] = v.get(i).cloned().flatten();
                            }
                        }
                        let new = heapam::update(x, heap, tid, &desc, &row)?
                            .map_err(|_| failed("UPDATE"))?;
                        index(&row, new)?;
                        prog.add(P_TUPLES_UPDATED, 1);
                    }
                    Op::Delete(key) => {
                        let tid = find(&key)?;
                        heapam::delete_wait(x, None, heap, tid, false, Some(&desc))?
                            .map_err(|_| failed("DELETE"))?;
                        prog.add(P_TUPLES_DELETED, 1);
                    }
                }
                Ok(())
            })
        })?;
        x.command_counter_increment()
    }
}
