//! Logical decoding's SQL interface (replication/logical/logicalfuncs.c,
//! slotfuncs.c `pg_create_logical_replication_slot` and
//! `pg_replication_slot_advance`, message.c `pg_logical_emit_message`), and
//! the decoding context they share with the walsender ([`Decoding`],
//! logical.c): WAL from [`storage::logical::Decoder`], each change's
//! relation and values read with the catalogs as they were
//! ([`catalog::CatalogSnapshot::load_historic`]), handed to the slot's
//! output plugin through the extension API ([`ext::decoding`]).

use super::funcs::{FnCx, Native, Rows};
use super::typeio::IoCx;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use ext::decoding as dec;
use std::collections::HashMap;
use std::sync::Arc;
use storage::Oid;
use storage::logical::{Change, Event, Queued, Txn};
use storage::xlog::Lsn;
use types::Datum;

fn lsn(l: u64) -> Option<Datum> {
    Some(Datum::from_i64(l as i64))
}

fn name_arg(d: &Option<Datum>) -> String {
    let b = d.as_ref().map_or(&[][..], |d| d.as_bytes());
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// `LoadOutputPlugin`: the plugin library `name`'s `_PG_output_plugin_init`,
/// if `output_plugin_libraries` (when set) names it.
fn output_plugin(io: &IoCx, name: &str) -> Result<&'static dyn dec::OutputPlugin> {
    // StartupDecodingContext: REPACK (CONCURRENTLY) decodes without a plugin
    if name == "pgrepack" {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "unsupported use of logical decoding plugin \"%s\"", "pgrepack"
        )
        .detail(
            "This plugin can only be used by %s.",
            errors::args!["REPACK (CONCURRENTLY)"],
        ));
    }
    let cat = io.cat;
    let allowed = (io.env)
        .and_then(|e| e.guc.guc().show_opt("output_plugin_libraries"))
        .filter(|l| !l.is_empty());
    if let Some(l) = allowed
        && !guc::split_guc_list(&l, b',').is_some_and(|l| l.iter().any(|a| a == name))
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "library \"%s\" may not be used as an output plugin", name
        )
        .hint(
            "If it is safe for all REPLICATION users to use this library as an output plugin, add it to \"%s\" and reload the server configuration.",
            errors::args!["output_plugin_libraries"],
        ));
    }
    if (cat.rows.libraries).library(name).is_none() {
        return Err(error!(
            sqlstate::UNDEFINED_FILE,
            "could not access file \"%s\": No such file or directory", name
        ));
    }
    match cat.ext_function(name, "_PG_output_plugin_init") {
        Some(ext::Function::OutputPlugin(p)) => Ok(p),
        _ => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "output plugins have to declare the _PG_output_plugin_init symbol"
        )),
    }
}

/// `output_plugin_error_callback`: an error of slot `names.0`'s plugin
/// `names.1` in callback `cb` (at `lsn`, if any).
fn cb_error(
    names: &(String, String),
    cb: &'static str,
    lsn: Lsn,
) -> impl Fn(ext::Error) -> errors::PgError {
    let m = match lsn {
        0 => errors::Msg {
            id: "slot \"%s\", output plugin \"%s\", in the %s callback",
            args: errors::args![names.0.as_str(), names.1.as_str(), cb],
        },
        _ => errors::Msg {
            id: "slot \"%s\", output plugin \"%s\", in the %s callback, associated LSN %X/%08X",
            args: errors::args![
                names.0.as_str(),
                names.1.as_str(),
                cb,
                (lsn >> 32) as u32,
                lsn as u32
            ],
        },
    };
    move |e| super::sqlfunc::add_context(ext::host::host_error(e), m.clone())
}

/// A WAL reader over the server's timeline and those before it.
pub(crate) fn reader(c: &storage::Cluster) -> Result<storage::xlogreader::Reader<'_>> {
    let mut r = storage::xlogreader::Reader::new(&c.smgr, &c.control);
    // (a standby: the timeline being replayed)
    let tli = match c.in_recovery() {
        true => c.standby_flush().1,
        false => c.wal_flush_info()?.1,
    };
    r.set_timelines(storage::standby::expected_tles(&c.smgr, tli));
    Ok(r)
}

/// `FirstNormalObjectId`: below are the system catalogs.
const FIRST_NORMAL_OBJECT_ID: Oid = 16384;

/// Where output rows go while a transaction is replayed (the walsender's
/// `WalSndWriteData`), so a big one needn't be held whole.
pub type Sink<'s> = &'s mut dyn FnMut(Vec<(Lsn, u32, Vec<u8>)>) -> Result<()>;

/// Rows a [`Sink`] gets at a time.
const SINK_ROWS: usize = 256;

/// Historic catalogs, with relations by (tablespace, file).
type HistCat = (Arc<CatalogSnapshot>, Arc<HashMap<(Oid, Oid), Oid>>);

/// A decoding session (`LogicalDecodingContext`) on one slot.
pub struct Decoding {
    pub slot: String,
    /// The slot's and its plugin's names (error context).
    names: Arc<(String, String)>,
    db: Oid,
    dec: storage::logical::Decoder,
    plugin: Option<Box<dyn dec::Decoder>>,
    pub options: dec::Options,
    pub out: dec::Writer,
    /// `start_decoding_at`: commits before it were sent already.
    start_at: Lsn,
    /// The next record to read, and the previous one's start.
    next: Lsn,
    prev: Option<Lsn>,
    /// Historic catalogs by (catalog-changing commits seen, own xid,
    /// own command id), with relations by (tablespace, file).
    cats: HashMap<(u64, u32, u32), HistCat>,
    /// Streamed transactions' command ids where their last block ended
    /// (`ReorderBufferSaveTXNSnapshot`).
    stream_cids: HashMap<u32, u32>,
    libraries: Arc<ext::Libraries>,
    /// WAL pages read so far (`pg_stat_io`).
    pub wal_reads: u64,
}

impl Decoding {
    /// `CreateDecodingContext` for slot `s` (acquired by the caller).
    /// `plugin`: start the output plugin with these options (`None`: fast
    /// forward, as `pg_replication_slot_advance`).
    pub fn new(
        io: &IoCx,
        s: &storage::slot::Slot,
        plugin: Option<&[(String, Option<String>)]>,
    ) -> Result<Decoding> {
        let cat = io.cat;
        let mut dec = storage::logical::Decoder::new(s.database(), &s.snapbuild);
        dec.fast_forward = plugin.is_none();
        if let Some(e) = io.env {
            let g = e.guc.guc();
            dec.immediate = g.enum_str("debug_logical_replication_streaming") == "immediate";
            let kb = g.int("logical_decoding_work_mem").max(64) as usize;
            dec.set_spill(storage::logical::Spill {
                cluster: e.xact.cluster().clone(),
                slot: s.name(),
                limit: kb * 1024,
            });
        }
        let mut d = Decoding {
            slot: s.name(),
            names: Arc::new((s.name(), s.plugin())),
            db: s.database(),
            dec,
            plugin: None,
            options: dec::Options::default(),
            out: dec::Writer::default(),
            start_at: s.confirmed_flush(),
            next: s.restart_lsn(),
            prev: None,
            cats: HashMap::new(),
            stream_cids: HashMap::new(),
            libraries: cat.rows.libraries.clone(),
            wal_reads: 0,
        };
        if let Some(opts) = plugin {
            let p = output_plugin(io, &s.plugin())?;
            let ecx = crate::funccmds::ExtCx::new(Some(io));
            let (state, o) = p
                .startup(&ecx, opts, false)
                .map_err(cb_error(&d.names, "startup", 0))?;
            d.plugin = Some(state);
            d.options = o;
            d.dec.streaming = o.streaming;
            d.dec.stream_from = d.start_at;
            // ctx->twophase: the slot's, or turned on for it now
            d.dec.twophase = o.twophase && (s.two_phase() || o.twophase_opt_given);
            d.dec.two_phase_at = s.two_phase_at();
            if d.dec.twophase
                && !s.two_phase()
                && let Some(e) = io.env
            {
                let c = e.xact.cluster();
                c.slots.set_two_phase_at(&c.smgr, &s.name(), d.start_at)?;
                d.dec.two_phase_at = d.start_at;
            }
        }
        Ok(d)
    }

    /// `LogicalDecodingProcessRecord` for the records up to `end`, stopping
    /// early once `stop` says so (after a record). Returns the end of the
    /// last record read (`EndRecPtr`).
    pub fn run(
        &mut self,
        io: &IoCx,
        end: Lsn,
        stop: &mut dyn FnMut(&Self, Lsn) -> bool,
    ) -> Result<Lsn> {
        self.run_with(io, end, stop, None)
    }

    /// [`Decoding::run`] with output handed to `sink` as it is made.
    pub fn run_with(
        &mut self,
        io: &IoCx,
        end: Lsn,
        stop: &mut dyn FnMut(&Self, Lsn) -> bool,
        mut sink: Option<Sink>,
    ) -> Result<Lsn> {
        let c = io.env.map(|e| e.xact.cluster().clone()).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "function needs a session but has none"
            )
        })?;
        let mut rd = reader(&c)?;
        let mut last_end = self.next;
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
            let plugin = &mut self.plugin;
            let mut filter =
                |x: u32, gid: &str| plugin.as_mut().is_some_and(|p| p.filter_prepare(x, gid));
            for ev in self.dec.process_with(&r, &mut filter)? {
                self.event(io, &c, ev, &mut sink)?;
            }
            self.prev = Some(r.lsn);
            last_end = r.end;
            self.next = if r.rmid == storage::xlog::RM_XLOG_ID && r.op() == 0x40 {
                r.end.next_multiple_of(rd.seg_size())
            } else {
                r.end
            };
            if let Some(e) = io.env
                && e.cancel.load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "canceling statement due to user request"
                ));
            }
            if stop(self, r.end) {
                break;
            }
        }
        self.wal_reads += rd.reads;
        Ok(last_end)
    }

    /// `LogicalConfirmReceivedLocation`: the client has everything up to
    /// `lsn`; the slot's restart point moves on where it can.
    pub fn confirm(&mut self, c: &storage::Cluster, lsn: Lsn, save: bool) -> Result<()> {
        let restart = self.dec.restart_point(lsn).map(|r| {
            let xmin = if r.catalog_xmin == 0 {
                self.dec.catalog_xmin()
            } else {
                r.catalog_xmin
            };
            (r.lsn, xmin, r.state)
        });
        (c.slots).set_logical_progress(&c.smgr, &self.slot, lsn, restart, save)
    }

    /// Where streaming starts: commits before `lsn` (or the slot's
    /// `confirmed_flush`, if later) aren't sent (`start_decoding_at`).
    pub fn set_start(&mut self, lsn: Lsn) {
        self.start_at = self.start_at.max(lsn);
        self.dec.stream_from = self.start_at;
    }

    /// The next WAL record to read.
    pub fn next_lsn(&self) -> Lsn {
        self.next
    }

    fn event(
        &mut self,
        io: &IoCx,
        c: &storage::Cluster,
        ev: Event,
        sink: &mut Option<Sink>,
    ) -> Result<()> {
        match ev {
            Event::Prepare(txn) | Event::CommitPrepared(txn) | Event::RollbackPrepared(txn)
                if txn.origin_id != 0
                    && (self.plugin.as_mut())
                        .is_some_and(|p| p.filter_by_origin(txn.origin_id)) => {}
            Event::Prepare(txn) if self.plugin.is_some() => {
                let mode = match txn.streamed {
                    true => Mode::StreamPrepare,
                    false => Mode::Prepare,
                };
                self.replay(io, c, &txn, sink, mode)?;
                self.dec.stats.total_txns += !txn.streamed as i64;
                self.dec.stats.total_bytes += txn.total_size as i64;
            }
            Event::CommitPrepared(txn) if self.plugin.is_some() => {
                if txn.has_changes() {
                    // prepared before two_phase_at: not sent at PREPARE
                    self.replay(io, c, &txn, sink, Mode::Prepare)?;
                }
                self.finish_prepared(io, &txn, true)?;
            }
            Event::RollbackPrepared(txn) if self.plugin.is_some() => {
                self.finish_prepared(io, &txn, false)?;
            }
            Event::Prepare(_) | Event::CommitPrepared(_) | Event::RollbackPrepared(_) => {}
            Event::Commit(txn) if txn.streamed => {
                if self.plugin.is_some() {
                    self.replay(io, c, &txn, sink, Mode::StreamCommit)?;
                }
            }
            Event::Commit(txn) => {
                // FilterByOrigin: the transaction isn't decoded at all
                let filtered = txn.origin_id != 0
                    && (self.plugin.as_mut()).is_some_and(|p| p.filter_by_origin(txn.origin_id));
                if txn.commit_lsn >= self.start_at && self.plugin.is_some() && !filtered {
                    self.replay(io, c, &txn, sink, Mode::Commit)?;
                    if txn.has_changes() {
                        self.dec.stats.total_txns += 1;
                        self.dec.stats.total_bytes += txn.total_size as i64;
                    }
                }
            }
            Event::Stream(txn) => {
                if self.plugin.is_some() {
                    self.replay(io, c, &txn, sink, Mode::Stream)?;
                }
            }
            Event::StreamAbort {
                top,
                xid,
                lsn,
                time,
            } => {
                if let Some(p) = self.plugin.as_mut() {
                    let t = dec::Txn {
                        xid: top,
                        ..Default::default()
                    };
                    let ecx = crate::funccmds::ExtCx::new(Some(io));
                    self.out.set_position(lsn, xid);
                    if xid == top {
                        self.stream_cids.remove(&top);
                    }
                    p.stream_abort(&ecx, &mut self.out, &t, xid, lsn, time)
                        .map_err(cb_error(&self.names, "stream_abort", lsn))?;
                }
            }
            Event::Message {
                lsn,
                xid,
                origin,
                prefix,
                content,
            } => {
                if lsn >= self.start_at
                    && let Some(p) = self.plugin.as_mut()
                    && (origin == 0 || !p.filter_by_origin(origin))
                {
                    let ecx = crate::funccmds::ExtCx::new(Some(io));
                    self.out.set_position(lsn, xid);
                    p.message(&ecx, &mut self.out, None, lsn, false, &prefix, &content)
                        .map_err(cb_error(&self.names, "message", lsn))?;
                }
            }
            Event::Consistent(_) => {}
        }
        Ok(())
    }

    /// The catalogs as change `q` of `txn` saw them, at command id `cid`.
    fn catalog(
        &mut self,
        c: &storage::Cluster,
        txn: &Txn,
        q: &Queued,
        cid: u32,
    ) -> Result<HistCat> {
        let own = txn.catalog_changes;
        let key = match own {
            true => (q.cat_seq, txn.xid, cid),
            false => (q.cat_seq, 0, 0),
        };
        if let Some(v) = self.cats.get(&key) {
            return Ok(v.clone());
        }
        if self.cats.len() > 64 {
            self.cats.clear();
        }
        let mut snap = self.dec.snapshot(txn, q, cid);
        if !own {
            snap.own.clear(); // (shared by transactions without catalog changes)
        }
        let snap = Arc::new(snap);
        let cat = CatalogSnapshot::load_historic(c, self.db, self.libraries.clone(), snap)?;
        let dbspc = cat.db.tablespace;
        let files = (cat.rows.class.iter())
            .filter(|r| r.relfilenode != 0)
            .map(|r| {
                let spc = if r.reltablespace == 0 {
                    dbspc
                } else {
                    r.reltablespace
                };
                ((spc, r.relfilenode), r.oid)
            })
            .collect();
        let v = (Arc::new(cat), Arc::new(files));
        self.cats.insert(key, v.clone());
        Ok(v)
    }

    /// `ReorderBufferProcessTXN`: the plugin's callbacks for `txn`.
    fn replay(
        &mut self,
        io: &IoCx,
        c: &storage::Cluster,
        txn: &Txn,
        sink: &mut Option<Sink>,
        mode: Mode,
    ) -> Result<()> {
        let mut plugin = self.plugin.take().expect("plugin");
        let r = self.replay_with(io, c, txn, &mut *plugin, sink, mode);
        self.plugin = Some(plugin);
        r
    }

    /// `ReorderBufferProcessTXN` (streaming: a block of an in-progress
    /// transaction, `ReorderBufferStreamTXN`; a streamed transaction's
    /// commit: its last block, then `stream_commit`).
    fn replay_with(
        &mut self,
        io: &IoCx,
        c: &storage::Cluster,
        txn: &Txn,
        p: &mut dyn dec::Decoder,
        sink: &mut Option<Sink>,
        mode: Mode,
    ) -> Result<()> {
        let streaming = matches!(
            mode,
            Mode::Stream | Mode::StreamCommit | Mode::StreamPrepare
        );
        let prepare = matches!(mode, Mode::Prepare | Mode::StreamPrepare);
        let names = self.names.clone();
        let h = |cb, lsn| cb_error(&names, cb, lsn);
        let mut t = plugin_txn(txn);
        if prepare {
            // ReorderBufferReplay with the PREPARE's position and time
            (t.commit_lsn, t.end_lsn) = (txn.prepare_lsn, txn.prepare_end);
            t.commit_time = txn.prepare_time;
        }
        if streaming {
            // the transaction's own catalog rows may have changed since
            // its last block
            self.cats.retain(|k, _| k.1 != txn.xid);
        } else {
            let ecx = crate::funccmds::ExtCx::new(Some(io));
            self.out.set_position(txn.first_lsn, txn.xid);
            match prepare {
                true => p.begin_prepare(&ecx, &mut self.out, &t),
                false => p.begin(&ecx, &mut self.out, &t),
            }
            .map_err(h(
                if prepare { "begin_prepare" } else { "begin" },
                txn.first_lsn,
            ))?;
        }
        // the last change's position once a block is open
        let mut started: Option<u64> = None;
        let mut cid = match mode {
            Mode::Commit | Mode::Prepare => 0,
            _ => self.stream_cids.remove(&txn.xid).unwrap_or(0),
        };
        // reassembled TOAST values by chunk_id: (chunk_seq, data)
        let mut toast: HashMap<Oid, Vec<(i32, Vec<u8>)>> = HashMap::new();
        let mut changes = txn.changes();
        while let Some(q) = changes.next()? {
            let q = &*q;
            if let Some(f) = sink
                && self.out.len() >= SINK_ROWS
            {
                f(self.out.take())?;
            }
            if streaming {
                if started.is_none() {
                    let ecx = crate::funccmds::ExtCx::new(Some(io));
                    self.out.set_position(q.lsn, txn.xid);
                    p.stream_start(&ecx, &mut self.out, &t)
                        .map_err(h("stream_start", q.lsn))?;
                }
                started = Some(q.lsn);
                // SetupCheckXidLive: a (sub)transaction found aborted
                // before its change's catalog lookup ends the block, and
                // what is left of it is dropped (ReorderBufferResetTXN)
                if !matches!(q.change, Change::CommandId(_) | Change::Message { .. })
                    && self.dec.did_abort(q.xid)
                {
                    self.dec.mark_aborted(q.xid);
                    break;
                }
            }
            let rel = match &q.change {
                Change::CommandId(c) => {
                    cid = *c;
                    continue;
                }
                Change::Message { prefix, content } => {
                    let (cat, _) = self.catalog(c, txn, q, cid)?;
                    let io2 = with_catalog(io, &cat);
                    let ecx = crate::funccmds::ExtCx::new(Some(&io2));
                    self.out.set_position(q.lsn, txn.xid);
                    match streaming {
                        true => {
                            p.stream_message(&ecx, &mut self.out, &t, q.lsn, true, prefix, content)
                        }
                        false => {
                            p.message(&ecx, &mut self.out, Some(&t), q.lsn, true, prefix, content)
                        }
                    }
                    .map_err(h("message", q.lsn))?;
                    continue;
                }
                Change::Truncate {
                    relids,
                    cascade,
                    restart_seqs,
                } => {
                    let (cat, _) = self.catalog(c, txn, q, cid)?;
                    let rels: Vec<dec::Relation> =
                        (relids.iter()).filter_map(|&o| relation(&cat, o)).collect();
                    if rels.is_empty() {
                        continue;
                    }
                    let io2 = with_catalog(io, &cat);
                    let ecx = crate::funccmds::ExtCx::new(Some(&io2));
                    self.out.set_position(q.lsn, txn.xid);
                    match streaming {
                        true => p.stream_truncate(
                            &ecx,
                            &mut self.out,
                            &t,
                            q.xid,
                            &rels,
                            *cascade,
                            *restart_seqs,
                        ),
                        false => {
                            p.truncate(&ecx, &mut self.out, &t, &rels, *cascade, *restart_seqs)
                        }
                    }
                    .map_err(h("truncate", q.lsn))?;
                    continue;
                }
                Change::Insert { rel, .. }
                | Change::Update { rel, .. }
                | Change::Delete { rel, .. } => *rel,
            };
            let (cat, files) = self.catalog(c, txn, q, cid)?;
            let Some(&relid) = files.get(&(rel.spc, rel.rel)) else {
                continue; // a file the catalogs don't know then (a rewrite's)
            };
            let Some(class) = cat.rel(relid) else {
                continue;
            };
            let desc = cat.tuple_desc(relid);
            if class.relkind == b't' {
                // ReorderBufferToastAppendChunk
                if let Change::Insert { new, .. } = &q.change {
                    let v = deform(&cat, relid, &desc, new, &mut |_| None)?;
                    if let (Some(Value(id)), Some(Value(seq)), Some(Value(data))) =
                        (v.first(), v.get(1), v.get(2))
                    {
                        toast
                            .entry(id.as_oid())
                            .or_default()
                            .push((seq.as_i32(), data.as_bytes().to_vec()));
                    }
                }
                continue;
            }
            // RelationIsLogicallyLogged: not a system catalog
            if class.relkind != b'r'
                || class.relpersistence != b'p'
                || relid < FIRST_NORMAL_OBJECT_ID
            {
                continue;
            }
            // a table rewrite's rows (relrewrite: see query::tablecmds)
            let rewrite = class.relrewrite != 0;
            if rewrite && !self.options.receive_rewrites {
                continue;
            }
            let mut used = Vec::new();
            let mut row = |t: &Option<Vec<u8>>| -> Result<Option<Vec<dec::Value>>> {
                let Some(t) = t else { return Ok(None) };
                let vals = deform(&cat, relid, &desc, t, &mut |p| {
                    let chunks = toast.get(&p.valueid)?;
                    used.push(p.valueid);
                    let mut chunks = chunks.clone();
                    chunks.sort_by_key(|c| c.0);
                    let data: Vec<u8> = chunks.into_iter().flat_map(|c| c.1).collect();
                    if !p.is_compressed() {
                        return Some(data);
                    }
                    let tcinfo = u32::from_le_bytes(data.get(..4)?.try_into().ok()?);
                    types::varlena::decompress(tcinfo, &data[4..]).ok()
                })?;
                Ok(Some(vals.into_iter().map(|v| v.into()).collect()))
            };
            let (old, new) = match &q.change {
                Change::Insert { new, .. } => (None, row(&Some(new.clone()))?),
                Change::Update { old, new, .. } => (row(old)?, row(new)?),
                Change::Delete { old, .. } => (row(old)?, None),
                _ => unreachable!(),
            };
            let change = match &q.change {
                Change::Insert { .. } => dec::Change::Insert {
                    new: new.as_deref(),
                },
                Change::Update { .. } => dec::Change::Update {
                    old: old.as_deref(),
                    new: new.as_deref(),
                },
                _ => dec::Change::Delete {
                    old: old.as_deref(),
                },
            };
            let Some(r) = relation(&cat, relid) else {
                continue;
            };
            let io2 = with_catalog(io, &cat);
            let ecx = crate::funccmds::ExtCx::new(Some(&io2));
            self.out.set_position(q.lsn, txn.xid);
            match streaming {
                true => p.stream_change(&ecx, &mut self.out, &t, q.xid, &r, &change),
                false => p.change(&ecx, &mut self.out, &t, &r, &change),
            }
            .map_err(h("change", q.lsn))?;
            // ReorderBufferToastReset: the values this row used are done
            for id in used {
                toast.remove(&id);
            }
        }
        let ecx = crate::funccmds::ExtCx::new(Some(io));
        if let Some(last) = started {
            self.out.set_position(last, txn.xid);
            p.stream_stop(&ecx, &mut self.out, &t)
                .map_err(h("stream_stop", last))?;
        }
        if mode == Mode::Stream {
            self.stream_cids.insert(txn.xid, cid);
            return Ok(());
        }
        self.out.set_position(t.end_lsn, txn.xid);
        let (cb, r) = match mode {
            Mode::StreamCommit => (
                "stream_commit",
                p.stream_commit(&ecx, &mut self.out, &t, t.commit_lsn),
            ),
            Mode::StreamPrepare => (
                "stream_prepare",
                p.stream_prepare(&ecx, &mut self.out, &t, t.commit_lsn),
            ),
            Mode::Prepare => ("prepare", p.prepare(&ecx, &mut self.out, &t, t.commit_lsn)),
            _ => ("commit", p.commit(&ecx, &mut self.out, &t, t.commit_lsn)),
        };
        r.map_err(h(cb, t.commit_lsn))
    }

    /// `ReorderBufferFinishPrepared`'s `commit_prepared` /
    /// `rollback_prepared` callback.
    fn finish_prepared(&mut self, io: &IoCx, txn: &Txn, commit: bool) -> Result<()> {
        let p = self.plugin.as_mut().expect("plugin");
        let t = plugin_txn(txn);
        let ecx = crate::funccmds::ExtCx::new(Some(io));
        self.out.set_position(txn.end_lsn, txn.xid);
        self.stream_cids.remove(&txn.xid);
        let r = match commit {
            true => p.commit_prepared(&ecx, &mut self.out, &t, txn.commit_lsn),
            false => {
                p.rollback_prepared(&ecx, &mut self.out, &t, txn.prepare_end, txn.prepare_time)
            }
        };
        r.map_err(cb_error(
            &self.names,
            if commit {
                "commit_prepared"
            } else {
                "rollback_prepared"
            },
            txn.commit_lsn,
        ))
    }

    /// `UpdateDecodingStats`: the counts so far to the slot's statistics.
    pub fn report_stats(&mut self, io: &IoCx) {
        let st = self.dec.take_stats();
        if st != Default::default()
            && let Some(h) = io.env.and_then(|e| e.session.stats_hub.as_ref())
        {
            h.report_slot(&self.slot, &st);
        }
    }

    /// `FreeDecodingContext`: the plugin's `shutdown_cb`.
    pub fn finish(&mut self, io: &IoCx) {
        self.report_stats(io);
        if let Some(mut p) = self.plugin.take() {
            p.shutdown(&crate::funccmds::ExtCx::new(Some(io)));
        }
    }
}

/// How [`Decoding::replay_with`] hands a transaction over.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Commit,
    Stream,
    StreamCommit,
    /// Two-phase: at PREPARE (`begin_prepare` .. `prepare`), or a
    /// streamed one's last block and `stream_prepare`.
    Prepare,
    StreamPrepare,
}

/// The plugin's view of `txn`.
fn plugin_txn(txn: &Txn) -> dec::Txn {
    dec::Txn {
        xid: txn.xid,
        commit_lsn: txn.commit_lsn,
        origin_id: txn.origin_id,
        origin_lsn: txn.origin_lsn,
        commit_time: txn.commit_time,
        first_lsn: txn.first_lsn,
        end_lsn: txn.end_lsn,
        gid: txn.gid.clone(),
        prepare_time: txn.prepare_time,
    }
}

/// A deformed column: a value, NULL, or an out-of-line value whose chunks
/// weren't logged with it.
enum Col {
    Value(Datum),
    Null,
    Unchanged,
}
use Col::Value;

impl From<Col> for dec::Value {
    fn from(c: Col) -> dec::Value {
        match c {
            Col::Value(d) => dec::Value::Datum(ext::host::datum(&d)),
            Col::Null => dec::Value::Null,
            Col::Unchanged => dec::Value::UnchangedToast,
        }
    }
}

/// `heap_getattr` of every column of WAL tuple `t`, out-of-line values
/// from `detoast` (`None`: not there).
fn deform(
    cat: &CatalogSnapshot,
    relid: Oid,
    desc: &[storage::Attr],
    t: &[u8],
    detoast: &mut dyn FnMut(&types::varlena::External) -> Option<Vec<u8>>,
) -> Result<Vec<Col>> {
    let tup = storage::heap::HeapTuple::parse(t.to_vec(), (0, 0), 0)?;
    let natts = tup.natts();
    let mut missing = Vec::new();
    let vals = tup.deform_with(desc, &mut |p| {
        Ok(detoast(p).unwrap_or_else(|| {
            missing.push(p.valueid);
            Vec::new()
        }))
    })?;
    let cols = cat.columns(relid);
    Ok((vals.into_iter().enumerate())
        .map(|(i, v)| match v {
            Some(Datum::Toasted(tz)) if tz.chunk_id.is_some_and(|id| missing.contains(&id)) => {
                Col::Unchanged
            }
            Some(d) => Col::Value(d),
            None if i >= natts => cols
                .get(i)
                .and_then(|a| a.missing_value())
                .map_or(Col::Null, Col::Value),
            None => Col::Null,
        })
        .collect())
}

/// What the plugin learns of relation `relid`.
pub(crate) fn relation(cat: &CatalogSnapshot, relid: Oid) -> Option<dec::Relation> {
    let r = cat.rel(relid)?;
    let keys = crate::publicationcmds::identity_key_attrs(cat, r);
    let nsp = |o| {
        cat.namespace(o)
            .map_or(String::new(), |n| n.nspname.clone())
    };
    Some(dec::Relation {
        oid: relid,
        namespace: nsp(r.relnamespace),
        name: r.relname.clone(),
        rewrite_of: (r.relrewrite != 0)
            .then(|| cat.rel(r.relrewrite).map(|o| o.relname.clone()))
            .flatten(),
        columns: (cat.columns(relid).iter())
            .map(|a| dec::Column {
                name: a.attname.clone(),
                typ: a.atttypid,
                typmod: a.atttypmod,
                dropped: a.attisdropped,
                key: r.relreplident == b'f' || keys.contains(&a.attnum),
                generated: a.attgenerated,
                attnum: a.attnum,
            })
            .collect(),
        kind: r.relkind,
        is_partition: r.relispartition,
        replident: r.relreplident,
    })
}

/// `io` reading catalogs `cat` (type output of the decoded values).
fn with_catalog<'a>(io: &IoCx<'a>, cat: &'a CatalogSnapshot) -> IoCx<'a> {
    IoCx {
        cat,
        sp: io.sp,
        cfg: io.cfg,
        dt: io.dt,
        env: io.env,
    }
}

/// `CheckLogicalDecodingRequirements` + the slot permission checks.
fn check(cx: &FnCx) -> Result<()> {
    super::slotfuncs::check(cx)
}

/// `CheckLogicalDecodingRequirements`' check on a standby: the primary
/// has logical decoding on.
pub fn check_standby_decoding(c: &storage::Cluster) -> Result<()> {
    if c.in_recovery() && !c.slots.decoding_enabled() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "logical decoding on standby requires \"effective_wal_level\" >= \"logical\" on the primary"
        )
        .hint(
            "Set \"wal_level\" >= \"logical\" or create at least one logical slot when \"wal_level\" = \"replica\".",
            vec![],
        ));
    }
    Ok(())
}

/// The slot `name`, acquired by this backend for the call and released
/// when dropped.
struct Acquired<'a> {
    c: &'a storage::Cluster,
    name: String,
    pid: i32,
    slot: storage::slot::Slot,
}

impl<'a> Acquired<'a> {
    fn new(c: &'a storage::Cluster, name: &str, pid: i32) -> Result<Self> {
        let slot = c.slots.acquire_valid(name, pid)?;
        Ok(Acquired {
            c,
            name: name.to_string(),
            pid,
            slot,
        })
    }
}

impl Drop for Acquired<'_> {
    fn drop(&mut self) {
        self.c.slots.release(&self.name, self.pid);
    }
}

/// `CreateDecodingContext`'s refusal of a slot synchronized from the
/// primary while in recovery.
pub fn check_decodable(c: &storage::Cluster, s: &storage::slot::Slot) -> Result<()> {
    if c.in_recovery() && s.synced() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot use replication slot \"%s\" for logical decoding",
            s.name()
        )
        .detail(
            "This replication slot is being synchronized from the primary server.",
            vec![],
        )
        .hint("Specify another replication slot.", vec![]));
    }
    Ok(())
}

/// `pg_create_logical_replication_slot(name, plugin, temporary, twophase,
/// failover)`.
fn create_logical(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    check(cx)?;
    let (name, plugin) = (name_arg(&a[0]), name_arg(&a[1]));
    let flag = |i: usize| {
        a.get(i)
            .and_then(|d| d.as_ref())
            .is_some_and(|d| d.as_bool())
    };
    let (at, _) = create_logical_slot(cx.io, &name, &plugin, (flag(2), flag(3), flag(4)))?;
    Ok(Box::new(std::iter::once(Ok(vec![
        Some(Datum::from_bytes(types::name_padded(&name))),
        lsn(at),
    ]))))
}

/// `create_logical_replication_slot` (also the walsender's
/// CREATE_REPLICATION_SLOT ... LOGICAL): slot `name` with output plugin
/// `plugin`, (temporary, two_phase, failover); returns its consistent
/// point.
pub fn create_logical_slot(
    io: &IoCx,
    name: &str,
    plugin: &str,
    (temporary, two_phase, failover): (bool, bool, bool),
) -> Result<(Lsn, storage::xact::Snapshot)> {
    let env = io.env.ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    storage::slot::validate_name(name)?;
    if failover && env.xact.cluster().in_recovery() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot enable failover for a replication slot created on the standby"
        ));
    }
    if failover && temporary {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot enable failover for a temporary replication slot"
        ));
    }
    if env.xact.top_xid_if_any().is_some() {
        return Err(error!(
            sqlstate::ACTIVE_SQL_TRANSACTION,
            "cannot create logical replication slot in transaction that has performed writes"
        ));
    }
    let c = env.xact.cluster();
    check_standby_decoding(c)?;
    storage::injection_point!(env.xact, "replication-slot-create-begin")?;
    let max = env.guc.guc().int("max_replication_slots").max(0) as usize;
    let pid = env.session.backend_pid;
    let db = io.cat.db.oid;
    c.slots.create_with(
        &c.smgr,
        (name, temporary),
        max,
        None,
        pid,
        Some((db, plugin, two_phase, failover)),
    )?;
    let made = (|| {
        c.ensure_logical_decoding_enabled(env.xact)?;
        let p = output_plugin(io, plugin)?;
        let ecx = crate::funccmds::ExtCx::new(Some(io));
        let (mut st, _) = p.startup(&ecx, &[], true).map_err(ext::host::host_error)?;
        st.shutdown(&ecx);
        find_start_point(io, c, name, pid)
    })();
    let at = match made {
        Ok(at) => at,
        Err(e) => {
            let _ = c.slots.drop_slot(&c.smgr, name, pid);
            return Err(e);
        }
    };
    c.slots.release(name, pid);
    if let Some(h) = &env.session.stats_hub {
        h.reset_slot(name, false); // pgstat_create_replslot
    }
    Ok(at)
}

/// `DecodingContextFindStartpoint`: log a running-transactions record
/// and decode from it until the snapshot is consistent; the slot then
/// restarts at that record and starts sending at the consistent point.
fn find_start_point(
    io: &IoCx,
    c: &storage::Cluster,
    name: &str,
    pid: i32,
) -> Result<(Lsn, storage::xact::Snapshot)> {
    // ReplicationSlotReserveWal: a standby starts at the replay position
    // and waits for the primary's next XLOG_RUNNING_XACTS
    let standby = c.in_recovery();
    let replayed = || {
        c.recovery
            .replay_end
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    let (start, xmin) = match standby {
        true => (
            replayed(),
            crate::slotsync::oldest_safe_decoding_xid_in_recovery(c),
        ),
        false => {
            let (start, end, xmin) = c.log_standby_snapshot()?;
            c.flush_wal(end)?;
            (start, xmin)
        }
    };
    let slot = c.slots.acquire(name, pid)?;
    let mut d = Decoding::new(io, &slot, None)?;
    d.next = start;
    // the catalog rows decoding will need stay (catalog_xmin) from now
    c.slots
        .set_logical_progress(&c.smgr, name, 0, Some((start, xmin, Vec::new())), false)?;
    loop {
        let flushed = match standby {
            true => replayed(),
            false => c.wal_flush_info()?.0,
        };
        let mut at = None;
        d.run(io, flushed, &mut |d, end| {
            if d.dec.consistent() {
                at = Some(end);
            }
            at.is_some()
        })?;
        if let Some(at) = at {
            d.dec.mark_restart(d.next);
            let first = d.dec.restart_point(start);
            let state = first.map(|r| r.state).unwrap_or_default();
            (c.slots).set_logical_progress(
                &c.smgr,
                name,
                at,
                Some((start, d.dec.catalog_xmin(), state)),
                true,
            )?;
            if slot.two_phase() {
                c.slots.set_two_phase_at(&c.smgr, name, at)?;
            }
            let (xmin, xmax, xip) = d.dec.initial_snapshot();
            let snap = storage::xact::Snapshot {
                xmin,
                xmax,
                xip,
                subxip: Vec::new(),
                suboverflowed: false,
                curcid: 0,
            };
            return Ok((at, snap));
        }
        // XLOG_RUNNING_XACTS again later, once some have ended
        std::thread::sleep(std::time::Duration::from_millis(10));
        if let Some(env) = io.env {
            env.xact.check_cancel()?;
        }
        if standby {
            // (replay brings the primary's)
            check_standby_decoding(c)?;
            continue;
        }
        let (_, end, _) = c.log_standby_snapshot()?;
        c.flush_wal(end)?;
    }
}

/// The options array of `pg_logical_slot_get_changes(..., VARIADIC options)`.
fn options(a: Option<&Datum>) -> Result<Vec<(String, Option<String>)>> {
    let Some(d) = a else { return Ok(Vec::new()) };
    let elem = types::array::Elem {
        typ: types::typoid::TEXT,
        len: -1,
        byval: false,
        align: b'i',
        delim: b',',
    };
    let arr = types::array::Array::decode(d.as_bytes(), &elem)?;
    if arr.dims.len() > 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "array must be one-dimensional"
        ));
    }
    if arr.items.iter().any(Option::is_none) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "array must not contain nulls"
        ));
    }
    if !arr.items.len().is_multiple_of(2) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "array must have even number of elements"
        ));
    }
    let s =
        |d: &Option<Datum>| String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned();
    Ok((arr.items.chunks(2))
        .map(|p| (s(&p[0]), Some(s(&p[1]))))
        .collect())
}

/// `pg_logical_slot_get_changes_guts`.
fn get_changes(cx: &FnCx, a: &[Option<Datum>], confirm: bool, binary: bool) -> Result<Rows> {
    check(cx)?;
    let Some(slot_name) = a[0].as_ref().map(|_| name_arg(&a[0])) else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "slot name must not be null"
        ));
    };
    let upto_lsn = a[1].as_ref().map_or(0, |d| d.as_i64() as u64);
    let upto_n = a[2].as_ref().map_or(0, |d| d.as_i32());
    if upto_n < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "upto_nchanges must not be negative"
        ));
    }
    let opts = options(a.get(3).and_then(|d| d.as_ref()))?;
    let env = cx.env()?;
    let c = env.xact.cluster();
    check_standby_decoding(c)?;
    let held = Acquired::new(c, &slot_name, env.session.backend_pid)?;
    let s = &held.slot;
    if s.database() == 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot use physical replication slot for logical decoding"
        ));
    }
    if s.database() != cx.io.cat.db.oid {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slot \"%s\" was not created in this database",
            slot_name.as_str()
        ));
    }
    check_decodable(c, s)?;
    let mut d = Decoding::new(cx.io, s, Some(&opts))?;
    if !binary && d.options.binary {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "logical decoding output plugin \"%s\" produces binary output, but function \"%s\" expects textual data",
            s.plugin(),
            crate::funccmds::format_procedure(&crate::funccmds::analyze_cx(cx.io), cx.funcid)
        ));
    }
    let (end_of_wal, ..) = c.wal_flush_info()?;
    // WaitForStandbyConfirmation: a failover slot's changes go no
    // further than synchronized_standby_slots' standbys have
    // ponytail: the WARNING is logged once, not sent each second
    if s.failover() {
        let upto = if upto_lsn == 0 {
            end_of_wal
        } else {
            upto_lsn.min(end_of_wal)
        };
        let mut warned = false;
        loop {
            let list = c.slots.standby_slots.lock().unwrap().clone();
            let Some((_, why)) = c.slots.standby_slots_behind(&list, upto) else {
                break;
            };
            if let Some(e) = why.filter(|_| !warned) {
                env.xact.log_now(e);
                warned = true;
            }
            env.xact.check_cancel()?;
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    let mut rows = Vec::new();
    let end = d.run(cx.io, end_of_wal, &mut |d, end| {
        (upto_lsn != 0 && upto_lsn <= end)
            || (upto_n != 0 && rows.len() + d.out_len() >= upto_n as usize)
    });
    // (rows written by the record that stopped the loop are kept)
    let end = match end {
        Ok(e) => e,
        Err(e) => {
            d.finish(cx.io);
            return Err(e);
        }
    };
    rows.extend(d.out.take());
    d.finish(cx.io);
    if confirm && end != 0 && end > s.confirmed_flush() {
        d.confirm(c, end, false)?;
    }
    drop(held);
    let out: Vec<_> = (rows.into_iter())
        .map(|(l, x, data)| {
            Ok(vec![
                lsn(l),
                Some(Datum::from_i32(x as i32)),
                Some(Datum::from_bytes(data)),
            ])
        })
        .collect();
    Ok(Box::new(out.into_iter()))
}

impl Decoding {
    fn out_len(&self) -> usize {
        self.out.len()
    }
}

/// `pg_replication_slot_advance(slot_name, upto_lsn)`.
fn advance(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    check(cx)?;
    let name = name_arg(&a[0]);
    let target = a[1].as_ref().map_or(0, |d| d.as_i64() as u64);
    if target == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid target WAL LSN"
        ));
    }
    let env = cx.env()?;
    let c = env.xact.cluster();
    let held = Acquired::new(c, &name, env.session.backend_pid)?;
    let s = held.slot.clone();
    if s.restart_lsn() == 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "replication slot \"%s\" cannot be advanced",
            name.as_str()
        )
        .detail(
            "This slot has never previously reserved WAL, or it has been invalidated.",
            vec![],
        ));
    }
    let (flushed, ..) = c.wal_flush_info()?;
    let moveto = target.min(flushed);
    let logical = s.database() != 0;
    if logical && s.database() != cx.io.cat.db.oid {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slot \"%s\" was not created in this database",
            name.as_str()
        ));
    }
    let start = if logical {
        s.confirmed_flush()
    } else {
        s.restart_lsn()
    };
    if logical {
        check_decodable(c, &s)?;
    }
    let end = if moveto <= start {
        start
    } else if logical {
        let mut d = Decoding::new(cx.io, &s, None)?;
        d.run(cx.io, moveto, &mut |_, end| end >= moveto)?;
        d.confirm(c, moveto, true)?;
        moveto
    } else {
        c.slots.set_restart_lsn(&name, moveto);
        moveto
    };
    drop(held);
    Ok(Box::new(std::iter::once(Ok(vec![
        Some(Datum::from_bytes(types::name_padded(&name))),
        lsn(end),
    ]))))
}

/// logical.c `LogicalSlotAdvanceAndCheckSnapState` for slot `s` (held by
/// the caller): decode up to `target` without output, confirm it; whether
/// the snapshot builder is consistent there.
pub(crate) fn advance_and_check_snap_state(
    io: &IoCx,
    s: &storage::slot::Slot,
    target: Lsn,
) -> Result<bool> {
    let c = io.env.map(|e| e.xact.cluster().clone()).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "function needs a session but has none"
        )
    })?;
    let mut d = Decoding::new(io, s, None)?;
    if d.next < target {
        d.run(io, target, &mut |_, end| end >= target)?;
    }
    let consistent = d.dec.consistent();
    d.confirm(&c, target, true)?;
    Ok(consistent)
}

/// `binary_upgrade_check_logical_slot_pending_wal(slot_name, scan_cutoff_lsn)`
/// (pg_upgrade_support.c, logical.c `LogicalReplicationSlotCheckPendingWal`):
/// the start of the last decodable record after the slot's confirmed_flush,
/// stopping at the first one from `cutoff` on; `None` if there is none.
pub(crate) fn pending_wal(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let name = name_arg(&a[0]);
    let cutoff = a[1].as_ref().map_or(0, |d| d.as_i64() as u64);
    let env = cx.env()?;
    let c = env.xact.cluster();
    let held = Acquired::new(c, &name, env.session.backend_pid)?;
    let (end, ..) = c.wal_flush_info()?;
    let mut d = Decoding::new(cx.io, &held.slot, None)?;
    d.set_start(held.slot.confirmed_flush());
    d.run(cx.io, end, &mut |d, _| {
        d.dec.pending != 0 && d.dec.pending >= cutoff
    })?;
    Ok((d.dec.pending != 0).then(|| Datum::from_i64(d.dec.pending as i64)))
}

/// `copy_replication_slot`: slot `a[1]` like `a[0]` (`a[2]`: temporary,
/// `a[3]`: another plugin), from where it is.
// ponytail: the new plugin isn't loaded (stock checks it can be).
fn copy_slot(cx: &FnCx, a: &[Option<Datum>], logical: bool) -> Result<Rows> {
    check(cx)?;
    let env = cx.env()?;
    let (src, dst) = (name_arg(&a[0]), name_arg(&a[1]));
    let c = env.xact.cluster();
    if logical {
        check_standby_decoding(c)?;
    }
    let s = (c.slots.list().into_iter())
        .find(|s| s.name() == src)
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "replication slot \"%s\" does not exist",
                src.as_str()
            )
        })?;
    let src_logical = s.database() != 0;
    if src_logical != logical {
        return Err(match src_logical {
            true => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot copy physical replication slot \"%s\" as a logical replication slot",
                src.as_str()
            ),
            false => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot copy logical replication slot \"%s\" as a physical replication slot",
                src.as_str()
            ),
        });
    }
    if s.restart_lsn() == 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot copy a replication slot that doesn't reserve WAL"
        ));
    }
    if s.invalidated() != 0 {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot copy invalidated replication slot \"%s\"",
            src.as_str()
        ));
    }
    let temporary = a
        .get(2)
        .and_then(|d| d.as_ref())
        .map_or(s.temporary(), |d| d.as_bool());
    let plugin = match a.get(3) {
        Some(p) => name_arg(p),
        None => s.plugin(),
    };
    let max = env.guc.guc().int("max_replication_slots").max(0) as usize;
    let pid = env.session.backend_pid;
    let lg = logical.then(|| (s.database(), plugin.as_str(), false, false));
    (c.slots).create_with(
        &c.smgr,
        (&dst, temporary),
        max,
        Some(s.restart_lsn()),
        pid,
        lg,
    )?;
    let done = match logical {
        true => c.ensure_logical_decoding_enabled(env.xact).and_then(|()| {
            let restart = (s.restart_lsn(), s.catalog_xmin(), s.snapbuild.to_vec());
            (c.slots).set_logical_progress(
                &c.smgr,
                &dst,
                s.confirmed_flush(),
                Some(restart),
                !temporary,
            )
        }),
        false => {
            c.slots.set_xmin(&dst, s.xmin(), s.catalog_xmin());
            Ok(())
        }
    };
    if let Err(e) = done {
        let _ = c.slots.drop_slot(&c.smgr, &dst, pid);
        return Err(e);
    }
    c.slots.release(&dst, pid);
    if let (true, Some(h)) = (logical, &env.session.stats_hub) {
        h.reset_slot(&dst, false);
    }
    let confirmed = if logical { s.confirmed_flush() } else { 0 };
    Ok(Box::new(std::iter::once(Ok(vec![
        Some(Datum::from_bytes(types::name_padded(&dst))),
        (confirmed != 0).then(|| Datum::from_i64(confirmed as i64)),
    ]))))
}

/// `pg_sync_replication_slots()`.
fn sync_slots(cx: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    super::slotfuncs::check_permissions(cx)?;
    let env = cx.env()?;
    let c = env.xact.cluster();
    if !c.in_recovery() {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "replication slots can only be synchronized to a standby server"
        ));
    }
    let g = env.guc.guc();
    crate::slotsync::validate_params(&g, crate::slotsync::logical_decoding_enabled(c))?;
    let conninfo = g.str("primary_conninfo").to_string();
    crate::slotsync::dbname_from_conninfo(&conninfo)?;
    let app = match g.str("cluster_name") {
        "" => "slotsync".to_string(),
        n => format!("{n}_slotsync"),
    };
    let mut conn = crate::slotsync::connect(&conninfo, &app)?;
    let slot = g.str("primary_slot_name").to_string();
    drop(g);
    crate::slotsync::sync_replication_slots(cx.io, &mut conn, &slot)?;
    Ok(Some(Datum::ByVal(0)))
}

/// `pg_logical_emit_message(transactional, prefix, message[, flush])`.
fn emit_message(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let b = |i: usize| a.get(i).and_then(|d| d.as_ref());
    let transactional = b(0).is_some_and(|d| d.as_bool());
    let prefix = b(1).map_or(String::new(), |d| {
        String::from_utf8_lossy(d.as_bytes()).into_owned()
    });
    let msg = b(2).map_or(&[][..], |d| d.as_bytes());
    let flush = b(3).is_some_and(|d| d.as_bool());
    let l = storage::logical::log_message(
        env.xact,
        cx.io.cat.db.oid,
        &prefix,
        msg,
        transactional,
        flush,
    )?;
    Ok(lsn(l))
}

pub fn native(prosrc: &str) -> Option<Native> {
    Some(match prosrc {
        "pg_create_logical_replication_slot" => Native::Set(create_logical),
        "pg_logical_slot_get_changes" => Native::Set(|cx, a| get_changes(cx, a, true, false)),
        "pg_logical_slot_peek_changes" => Native::Set(|cx, a| get_changes(cx, a, false, false)),
        "pg_logical_slot_get_binary_changes" => Native::Set(|cx, a| get_changes(cx, a, true, true)),
        "pg_logical_slot_peek_binary_changes" => {
            Native::Set(|cx, a| get_changes(cx, a, false, true))
        }
        "pg_replication_slot_advance" => Native::Set(advance),
        "pg_copy_logical_replication_slot_a"
        | "pg_copy_logical_replication_slot_b"
        | "pg_copy_logical_replication_slot_c" => Native::Set(|cx, a| copy_slot(cx, a, true)),
        "pg_copy_physical_replication_slot_a" | "pg_copy_physical_replication_slot_b" => {
            Native::Set(|cx, a| copy_slot(cx, a, false))
        }
        "pg_sync_replication_slots" => Native::Scalar(sync_slots),
        "pg_logical_emit_message_text" | "pg_logical_emit_message_bytea" => {
            Native::Scalar(emit_message)
        }
        _ => return None,
    })
}
