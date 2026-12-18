//! Logical replication workers (replication/logical/launcher.c, worker.c,
//! tablesync.c): the launcher starts an apply worker for each enabled
//! subscription. The worker is a session without a client (like an
//! autovacuum worker): it connects to the publisher through `pgclient`,
//! streams pgoutput (protocol 4, text values) and applies each change as
//! the statement a user would type, with `session_replication_role =
//! replica`, so triggers, constraints and partition routing are the
//! executor's own. Each statement shape is prepared once with the values
//! as `$n` parameters of the local column types (a protocol prepared
//! statement's plan cache), so a row costs no parse or plan. Commits
//! carry the subscription's replication origin (`pg_<subid>`), whose
//! progress is where streaming restarts.
//!
//! Each table to synchronize gets a tablesync worker thread (at most
//! max_sync_workers_per_subscription at a time), stock's state machine:
//! DATASYNC while it copies from a slot of its own made with `SNAPSHOT
//! 'use'` (consistent point `X`); the copy commits as FINISHEDCOPY with
//! the table's origin `pg_<subid>_<relid>` at `X`; then SYNCWAIT (in the
//! worker's shared entry) until the apply worker, between transactions at
//! `P`, sets CATCHUP to `max(X, P)` and waits; the tablesync worker streams
//! its slot from its origin, applying only its table, until it got there,
//! and marks the table SYNCDONE at that position `S` (its slot and origin
//! go). The apply worker applies the table's changes from transactions
//! committed at or after `S`, and makes it READY (`r`) once the stream
//! got past `S` (its origin moves there with it). The sequences in INIT
//! state get their publisher's values from a sequencesync worker
//! (sequencesync.c).
//!
//! Big transactions come streamed while in progress (`streaming = on`):
//! each block's changes are spooled to a temporary file per transaction
//! (`base/pgsql_tmp`, like stock's `stream_write_change` to a fileset), a
//! rolled-back subtransaction's part is skipped, and the file is applied
//! as one transaction at its stream commit (`apply_spooled_messages`).
//!
//! With `streaming = parallel` (applyparallelworker.c) a streamed
//! transaction gets a parallel apply worker thread of its own (while
//! fewer than max_parallel_apply_workers_per_subscription are busy and
//! every table is READY), fed the messages through a bounded channel
//! instead of shared memory queues: it applies them inside an open
//! transaction as they arrive (subtransactions as savepoints) and
//! commits, prepares or rolls back at the stream's end while the leader
//! waits, which keeps the commit order. When the channel stays full for
//! 9 s (or `debug_logical_replication_streaming = immediate`) the rest
//! goes to a file the worker reads once the transaction has ended
//! (`pa_switch_to_partial_serialize`). The leader's and workers' waits for
//! each other are session locks the deadlock detector sees (Locking
//! Considerations atop applyparallelworker.c): the leader holds a stream's
//! stream lock between its blocks, a worker waits on it when it has no next
//! block; a worker holds its transaction lock till the end, the leader
//! waits on it at the end.
//!
//! With `retain_dead_tuples`, the launcher keeps the `pg_conflict_detection`
//! slot, whose xmin holds back VACUUM, at the oldest
//! `oldest_nonremovable_xid` of the apply workers, which advance it in
//! rounds ([`RdtPhase`]); `max_retention_duration` stops and resumes that.
//!
//! With `two_phase` (enabled once every table is READY), a remote PREPARE
//! is prepared here as `pg_gid_<subid>_<xid>` and finished by COMMIT /
//! ROLLBACK PREPARED, each carrying the origin.
//!
//! ponytail: no parallel worker pool (a thread and session per streamed
//! transaction), binary values are turned into text (receive, then
//! output) to be applied, sync workers poll each other (no latches), rows are
//! searched by the publisher's replica identity columns (through the local
//! index stock would pick, [`ReplScans`]), commits are
//! synchronous (so the flush position reported is the applied one), the
//! launcher rereads every database's catalogs each second (and when woken),
//! and an update_deleted search scans the whole table.

use crate::session::{Registered, Session, encoding_name, panic_error};
use crate::{Flags, Handle, Shared};
use catalog::{CatalogSnapshot, PgSubscription};
use errors::{PgError, args, sqlstate};
use query::walrcv::{qualified, quote_ident, quote_literal};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use storage::Oid;
use storage::buffile::SharedFile;
use storage::lmgr::{ACCESS_EXCLUSIVE, ACCESS_SHARE, APPLY_STREAM, APPLY_XACT};
use storage::origin::RepWorker;

type R<T> = Result<T, PgError>;

/// What the launcher keeps between rounds.
#[derive(Default)]
struct Starts {
    /// Subscriptions with a worker thread.
    running: HashSet<Oid>,
    /// When each one's worker last started (`last_start_time`).
    last: HashMap<Oid, Instant>,
}

/// `ApplyLauncherMain`. It also keeps the conflict detection slot
/// ([`storage::slot::CONFLICT_DETECTION_SLOT`]): made while a subscription
/// has `retain_dead_tuples` (enabled or not), its xmin moved on to the
/// oldest `oldest_nonremovable_xid` of the retaining apply workers once
/// all of them are enabled and running, dropped when none retains.
pub fn launcher(shared: Arc<Shared>) {
    let starts: Arc<Mutex<Starts>> = Default::default();
    // the launcher owns the slot (its `MyReplicationSlot`)
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    // its pg_stat_activity row (stock: a background worker's)
    shared.stats.set_backend(pid, |b| b.aux = LAUNCHER);
    let slot = storage::slot::CONFLICT_DETECTION_SLOT;
    // databases with actively retaining subscriptions in the last round
    let mut retained: HashSet<Oid> = HashSet::new();
    loop {
        // WaitLatch: a commit of CREATE/ALTER SUBSCRIPTION or a worker's
        // exit wakes it (ApplyLauncherWakeup), else it looks each second
        for _ in 0..10 {
            if shared.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            if shared
                .cluster()
                .repworkers
                .launcher_wait(Duration::from_millis(100))
            {
                break;
            }
        }
        let c = shared.cluster();
        if c.in_recovery() {
            continue;
        }
        let g = shared.guc();
        if g.int("max_logical_replication_workers") == 0
            || g.int("max_active_replication_origins") == 0
        {
            continue;
        }
        let retry = Duration::from_millis(g.int("wal_retrieve_retry_interval").max(1) as u64);
        let Ok(scat) = shared.catalogs().shared() else {
            continue;
        };
        // acquire_conflict_slot_if_exists (each round: the slot found after
        // a restart is ours too, and dropped if no longer needed)
        let mut have_slot = c.slots.acquire(slot, pid).is_ok();
        // the slot is left alone in a round that missed a database
        let mut complete = true;
        let mut retain = false;
        let mut can_update_xmin = true;
        let mut reset_done = false;
        let mut xmin = 0u32;
        let mut current: HashSet<Oid> = HashSet::new();
        let workers = c.repworkers.list();
        for d in scat.rows.database.iter().filter(|d| d.datallowconn) {
            let Ok(cat) = shared.catalogs().get(d.oid, &d.datname) else {
                complete = false;
                continue;
            };
            for s in cat.rows.subscription.iter() {
                let retaining = s.subretaindeadtuples && s.subretentionactive;
                if s.subretaindeadtuples {
                    retain = true;
                    // CreateConflictDetectionSlot: before the worker
                    // starts, also for a disabled subscription
                    if !have_slot {
                        launcher_log(
                            &shared,
                            errors::Severity::Log,
                            "creating replication conflict detection slot",
                            vec![],
                        );
                        let max = g.int("max_replication_slots").max(0) as usize;
                        match c.create_conflict_slot(max, pid) {
                            Ok(()) => have_slot = true,
                            Err(e) => {
                                shared.logger.log_as(LAUNCHER, &e);
                                continue;
                            }
                        }
                    }
                    if s.subretentionactive {
                        current.insert(d.oid);
                        // no xmin advance while one of them is disabled
                        can_update_xmin &= s.subenabled;
                        // a database newly retaining: back to the safe
                        // horizon before its worker starts from the xmin
                        // (one reset covers them all)
                        if !reset_done && (slot_xmin(&c) == 0 || !retained.contains(&d.oid)) {
                            match c.reset_conflict_slot_xmin() {
                                Ok(Some(x)) => launcher_debug(
                                    &shared,
                                    "reset conflict detection slot's xmin to %u",
                                    x,
                                ),
                                Ok(None) => {}
                                Err(e) => shared.logger.log_as(LAUNCHER, &e),
                            }
                            reset_done = true;
                        }
                    }
                }
                if !s.subenabled || s.subslotname.is_none() {
                    continue;
                }
                // collect_min_nonremovable_xid
                if retaining {
                    let w = workers.iter().find(|w| {
                        w.subid == s.oid && w.relid == 0 && w.leader_pid == 0 && !w.seqsync
                    });
                    match w.map_or(0, |w| w.oldest_nonremovable_xid) {
                        0 => can_update_xmin = false,
                        x if xmin == 0 || storage::xact::xid_precedes(x, xmin) => xmin = x,
                        _ => {}
                    }
                }
                {
                    let mut st = starts.lock().unwrap();
                    if st.running.contains(&s.oid)
                        || st.last.get(&s.oid).is_some_and(|t| t.elapsed() < retry)
                    {
                        continue;
                    }
                    st.running.insert(s.oid);
                    st.last.insert(s.oid, Instant::now());
                }
                let (shared, starts) = (shared.clone(), starts.clone());
                let (db, dbname, subid) = (d.oid, d.datname.clone(), s.oid);
                let _ = errors::stack::spawn_server_thread(
                    "logical replication worker",
                    || {},
                    move || {
                        let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
                        let restart_now = matches!(
                            apply_worker(&shared, pid, (db, &dbname), subid, None, Kind::Apply),
                            Ok(Stop::Restart)
                        );
                        let mut st = starts.lock().unwrap();
                        st.running.remove(&subid);
                        if restart_now {
                            st.last.remove(&subid);
                        }
                        drop(st);
                        // logicalrep_worker_onexit: restart it at once
                        shared.cluster().repworkers.wake_launcher();
                    },
                );
            }
        }
        // drop the slot if no subscription retains, else move its xmin on
        // (to 0 when every retaining worker stopped retention)
        if have_slot && complete {
            if !retain {
                if let Err(e) = c.slots.drop_slot(&c.smgr, slot, pid) {
                    shared.logger.log_as(LAUNCHER, &e);
                }
            } else if can_update_xmin && slot_xmin(&c) != xmin {
                // update_conflict_slot_xmin: not saved each time (as
                // PhysicalConfirmReceivedLocation); a restart only keeps
                // more until the next round
                c.slots.set_xmin(slot, xmin, 0);
                launcher_debug(&shared, "updated xmin: %u", xmin);
            }
        }
        retained = current;
    }
}

const LAUNCHER: &str = "logical replication launcher";

fn launcher_log(
    shared: &Arc<Shared>,
    sev: errors::Severity,
    msg: &'static str,
    a: Vec<errors::Arg>,
) {
    let e = PgError::new(sev, sqlstate::SUCCESSFUL_COMPLETION, msg, a);
    shared.logger.log_as(LAUNCHER, &e);
}

fn launcher_debug(shared: &Arc<Shared>, msg: &'static str, xmin: u32) {
    launcher_log(shared, errors::Severity::Debug1, msg, args![xmin]);
}

/// The conflict detection slot's xmin (0: none, or no slot).
fn slot_xmin(c: &storage::Cluster) -> u32 {
    let l = c.slots.list();
    let s = l
        .iter()
        .find(|s| s.name() == storage::slot::CONFLICT_DETECTION_SLOT);
    s.map_or(0, |s| s.xmin())
}

/// The client a worker doesn't have; during a table copy its "client"
/// is the publisher's COPY OUT.
struct Io<'a>(Option<&'a mut pgclient::Conn>);

impl crate::tcop::ClientIo for Io<'_> {
    fn flush_out(&mut self, out: &mut Vec<u8>) -> std::io::Result<()> {
        out.clear();
        Ok(())
    }
    fn read_msg(&mut self) -> Result<wire::FrontendMessage, wire::Error> {
        let Some(c) = self.0.as_mut() else {
            return Err(wire::Error::Eof);
        };
        Ok(match c.get_copy_data() {
            Some(d) => wire::FrontendMessage::CopyData(d),
            None => match c.get_result().filter(|r| !r.ok()) {
                Some(r) => wire::FrontendMessage::CopyFail(r.error_message().trim_end().into()),
                None => wire::FrontendMessage::CopyDone,
            },
        })
    }
}

/// The command tag of the last CommandComplete in `out`.
fn last_tag(out: &[u8]) -> Option<String> {
    let (mut at, mut tag) = (0, None);
    while at + 5 <= out.len() {
        let len = u32::from_be_bytes(out[at + 1..at + 5].try_into().unwrap()) as usize;
        let end = (at + 1 + len).min(out.len());
        if out[at] == b'C' {
            let t = &out[at + 5..end];
            tag = Some(String::from_utf8_lossy(t.strip_suffix(&[0]).unwrap_or(t)).into_owned());
        }
        at = end;
    }
    tag
}

/// A relation the publisher described (`LogicalRepRelation`) and its
/// local target.
#[derive(Clone)]
struct RemoteRel {
    nsp: String,
    name: String,
    /// (name, part of the replica identity)
    cols: Vec<(String, bool)>,
    replident: u8,
    /// The local table, its kind.
    local: Option<(Oid, u8)>,
    /// The local types of the columns (0 where there is none), the
    /// statements' parameter types.
    types: Vec<Oid>,
}

/// A column of a tuple: `None` unchanged TOAST, `Some(None)` NULL.
type Val = Option<Option<String>>;

/// A column as received: its bytes, and whether they are binary.
type Raw = Option<Option<(Vec<u8>, bool)>>;

/// A pgoutput message being read.
struct Msg<'a>(&'a [u8], usize);

impl Msg<'_> {
    fn u8(&mut self) -> u8 {
        let v = self.0.get(self.1).copied().unwrap_or(0);
        self.1 += 1;
        v
    }
    fn n<const N: usize>(&mut self) -> [u8; N] {
        let mut b = [0; N];
        if let Some(s) = self.0.get(self.1..self.1 + N) {
            b.copy_from_slice(s);
        }
        self.1 += N;
        b
    }
    fn u16(&mut self) -> u16 {
        u16::from_be_bytes(self.n())
    }
    fn u32(&mut self) -> u32 {
        u32::from_be_bytes(self.n())
    }
    fn u64(&mut self) -> u64 {
        u64::from_be_bytes(self.n())
    }
    fn cstr(&mut self) -> String {
        let rest = self.0.get(self.1..).unwrap_or(&[]);
        let n = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        self.1 += n + 1;
        String::from_utf8_lossy(&rest[..n]).into_owned()
    }
    /// `logicalrep_read_tuple`.
    fn tuple(&mut self) -> Vec<Raw> {
        let n = self.u16();
        (0..n)
            .map(|_| match self.u8() {
                b'n' => Some(None),
                b'u' => None,
                k => {
                    let len = self.u32() as usize;
                    let v = self.0.get(self.1..self.1 + len).unwrap_or(&[]);
                    self.1 += len;
                    Some(Some((v.to_vec(), k == b'b')))
                }
            })
            .collect()
    }
}

struct Apply<'a> {
    shared: &'a Arc<Shared>,
    sess: Session,
    out: Vec<u8>,
    pid: i32,
    db: Oid,
    dbname: String,
    sub: PgSubscription,
    conninfo: String,
    origin: u16,
    rels: HashMap<u32, RemoteRel>,
    /// The tables' sync states (`srsubstate`, `srsublsn`).
    states: HashMap<Oid, (u8, u64)>,
    /// The catalogs the states and subscription were read from.
    seen: Option<Arc<CatalogSnapshot>>,
    /// The remote transaction being applied: its final LSN.
    in_xact: Option<u64>,
    received: u64,
    /// The end of the last remote transaction applied.
    applied: u64,
    last_reported: (u64, u64),
    /// Where streamed transactions are spooled.
    temp: Option<std::rc::Rc<storage::buffile::TempFiles>>,
    /// Streamed transactions not yet committed or aborted, by xid.
    streams: HashMap<u32, Spool>,
    /// The open stream block's transaction.
    stream: Option<u32>,
    /// The change statements prepared so far, by text and parameter types.
    plans: HashMap<(String, Vec<Oid>), query::preparecmds::PreparedStmt>,
    /// The index each target table's rows are found by (the session's
    /// planner hook).
    scans: Rc<ReplScans>,
    /// The leader's parallel apply workers, by remote xid.
    pa: HashMap<u32, Pa>,
    /// In a parallel apply worker: the transaction's remote xid, its
    /// subtransactions with a savepoint (`subxactlist`), and the changes
    /// of the current streaming block.
    pa_xid: u32,
    pa_subxacts: Vec<u32>,
    pa_changes: u32,
    /// A parallel apply worker: a streaming block ended (wait for the
    /// next unless it is already there).
    pa_block_end: bool,
    /// Set once the parallel apply worker holds its transaction lock.
    pa_started: Arc<AtomicBool>,
    /// The parallel apply stream and transaction locks held.
    locks: storage::lmgr::SessionLocks,
    /// What an error's context shows (`apply_error_callback_arg`).
    ectx: ErrCtx,
    /// `skip_xact_finish_lsn`: the remote transaction being skipped.
    skip: u64,
    /// A parallel apply worker.
    parallel: bool,
    /// Inside start_apply's (start_table_sync's, start_sequence_sync's)
    /// PG_TRY: an error disables the subscription (`disable_on_error`)
    /// and counts in pg_stat_subscription_stats; one connecting or
    /// starting the stream does neither.
    applying: bool,
    kind: Kind,
    /// The apply worker: when it last started each table's tablesync
    /// worker.
    table_starts: HashMap<Oid, Instant>,
    /// The apply worker: when it last started a sequencesync worker
    /// (`last_seqsync_start_time`), which sets `seq_done` once it
    /// finished.
    seq_start: Option<Instant>,
    seq_done: Arc<AtomicBool>,
    /// The subscription has sequences in INIT state.
    pending_seqs: bool,
    /// The apply worker's `oldest_nonremovable_xid` (also in its
    /// [`RepWorker`] for the launcher), and how it advances.
    nonremovable: u32,
    rdt: Rdt,
}

/// `ApplyErrorCallbackArg`: the message being applied, its relation, and
/// the remote transaction with its finish LSN.
#[derive(Default)]
struct ErrCtx {
    command: u8,
    rel: Option<(String, String)>,
    xid: u32,
    finish: u64,
}

/// `logicalrep_message_type`.
fn message_type(t: u8) -> String {
    match t {
        b'B' => "BEGIN",
        b'C' => "COMMIT",
        b'O' => "ORIGIN",
        b'I' => "INSERT",
        b'U' => "UPDATE",
        b'D' => "DELETE",
        b'T' => "TRUNCATE",
        b'R' => "RELATION",
        b'Y' => "TYPE",
        b'M' => "MESSAGE",
        b'b' => "BEGIN PREPARE",
        b'P' => "PREPARE",
        b'K' => "COMMIT PREPARED",
        b'r' => "ROLLBACK PREPARED",
        b'S' => "STREAM START",
        b'E' => "STREAM STOP",
        b'c' => "STREAM COMMIT",
        b'A' => "STREAM ABORT",
        b'p' => "STREAM PREPARE",
        _ => return format!("??? ({t})"),
    }
    .into()
}

/// A parallel apply worker as its leader sees it
/// (`ParallelApplyWorkerInfo`).
struct Pa {
    tx: mpsc::SyncSender<Vec<u8>>,
    thread: thread::JoinHandle<R<Stop>>,
    flags: Arc<Flags>,
    /// `PARALLEL_TRANS_STARTED`.
    started: Arc<AtomicBool>,
    /// The leader holds the transaction's stream lock.
    stream_locked: bool,
    /// PARTIAL_SERIALIZE: the rest of the messages, which the worker reads
    /// once the transaction's end is in it.
    spool: Option<Arc<SharedFile>>,
    file: PaFile,
}

/// The file a parallel apply worker reads after its channel, given to it
/// complete (`FS_SERIALIZE_DONE`).
type PaFile = Arc<Mutex<Option<Arc<SharedFile>>>>;

/// What a parallel apply worker starts with.
struct Feed {
    leader: i32,
    rx: mpsc::Receiver<Vec<u8>>,
    file: PaFile,
    flags: Arc<Flags>,
    started: Arc<AtomicBool>,
    rels: HashMap<u32, RemoteRel>,
    origin: u16,
}

/// What a parallel apply worker gets next.
enum Next {
    Msg(Vec<u8>),
    /// Nothing yet.
    Empty,
    /// The leader is gone (or the file ended).
    Gone,
}

/// `pa_has_spooled_message_pending` and the channel: the leader's next
/// message, from the file once the channel is drained.
fn pa_recv(rx: &mpsc::Receiver<Vec<u8>>, file: &PaFile, wait: bool) -> R<Next> {
    let mut gone = match rx.try_recv() {
        Ok(d) => return Ok(Next::Msg(d)),
        Err(e) => e == mpsc::TryRecvError::Disconnected,
    };
    let from_file = |gone| -> R<Next> {
        let f = file.lock().unwrap().clone();
        Ok(match f {
            Some(f) => f.next_record()?.map_or(Next::Gone, Next::Msg),
            None if gone => Next::Gone,
            None => Next::Empty,
        })
    };
    if gone || !wait {
        return from_file(gone);
    }
    if file.lock().unwrap().is_some() {
        return from_file(false);
    }
    match rx.recv_timeout(Duration::from_millis(100)) {
        Ok(d) => return Ok(Next::Msg(d)),
        Err(e) => gone = e == mpsc::RecvTimeoutError::Disconnected,
    }
    from_file(gone)
}

/// Messages a parallel apply worker's channel holds (stock's 16 MB
/// queue).
const PA_QUEUE: usize = 4096;

/// A statement's parameters: (type, text value or NULL).
type Params = Vec<(Oid, Option<String>)>;

/// Rows a statement returned, as text.
type Rows = Vec<Vec<Option<String>>>;

/// A streamed transaction's changes so far (worker.c's changes file and
/// `subxact_data`): messages without their xid, `[len u32][type][body]`.
struct Spool {
    file: storage::buffile::BufFile,
    /// Subtransactions by where their first change starts.
    subxacts: Vec<(u32, u64)>,
    /// Parts of rolled-back subtransactions: (start, end).
    cut: Vec<(u64, u64)>,
}

impl Spool {
    /// Appends the message made of `parts`.
    fn put(&mut self, parts: &[&[u8]]) -> R<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.file.write(&(len as u32).to_le_bytes())?;
        for p in parts {
            self.file.write(p)?;
        }
        Ok(())
    }

    /// The next message read, past the cut parts.
    fn next(&mut self) -> R<Option<Vec<u8>>> {
        while let Some(&(_, e)) = (self.cut.iter()).find(|c| c.0 == self.file.tell() && c.1 > c.0) {
            self.file.seek(e);
        }
        let mut len = [0u8; 4];
        if !self.file.read(&mut len)? {
            return Ok(None);
        }
        let mut m = vec![0u8; u32::from_le_bytes(len) as usize];
        Ok(self.file.read(&mut m)?.then_some(m))
    }
}

/// `pa_savepoint_name`.
fn pa_savepoint(subid: Oid, xid: u32) -> String {
    format!("pg_sp_{subid}_{xid}")
}

/// What makes an apply worker stop.
enum Stop {
    /// It is to be started again at once (parameter change), or once
    /// enabled again (disabled by an error): its start time is forgotten.
    Restart,
    Exit,
    /// A parallel apply worker finished its transaction.
    Done,
}

/// A worker's job (`LogicalRepWorkerType`; a parallel apply worker is an
/// apply worker with a [`Feed`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Apply,
    /// The table synchronization worker of a table.
    Table(Oid),
    /// The sequence synchronization worker.
    Seq,
}

/// `ApplyWorkerMain`, `SequenceSyncWorkerMain`, `TableSyncWorkerMain`, or
/// `ParallelApplyWorkerMain` with `feed`.
fn apply_worker(
    shared: &Arc<Shared>,
    pid: i32,
    (db, dbname): (Oid, &str),
    subid: Oid,
    mut feed: Option<Feed>,
    kind: Kind,
) -> R<Stop> {
    let flags = (feed.as_ref()).map_or_else(|| Arc::new(Flags::default()), |f| f.flags.clone());
    let backend = match (&feed, kind) {
        (Some(_), _) => "logical replication parallel apply worker",
        (None, Kind::Apply) => "logical replication apply worker",
        (None, Kind::Table(_)) => "logical replication tablesync worker",
        (None, Kind::Seq) => "logical replication sequencesync worker",
    };
    shared.sessions.lock().unwrap().insert(
        pid,
        Handle {
            key: Vec::new(),
            flags: flags.clone(),
            wake: Box::new(|| {}),
            kill: Box::new(|| {}),
            db,
            user: String::new(),
            superuser: true,
            autovacuum: false,
        },
    );
    let _registered = Registered(shared, pid);
    if shared.shutting_down.load(Ordering::SeqCst) || shared.crashed.load(Ordering::SeqCst) {
        return Ok(Stop::Exit);
    }
    let report = |e: PgError| shared.logger.log_as(backend, &e);
    let Some(proc) = shared.procs.lock().unwrap().pop_front() else {
        return Ok(Stop::Exit);
    };
    let _proc = crate::session::ProcSlot(shared, proc);
    let cat = match shared.catalogs().get(db, dbname) {
        Ok(c) => c,
        Err(e) => {
            report(e);
            return Ok(Stop::Exit);
        }
    };
    let Some(sub) = cat.subscription_by_oid(subid).cloned() else {
        return Ok(Stop::Exit);
    };
    let Some(role) = cat.authid(sub.subowner) else {
        return Ok(Stop::Exit);
    };
    let (user, superuser) = (role.rolname.clone(), role.rolsuper);
    let g = &shared.guc();
    let mut opts: Vec<(String, String)> = [
        ("session_replication_role", "replica"),
        ("search_path", ""),
        ("synchronous_commit", "on"),
        ("statement_timeout", "0"),
        ("lock_timeout", "0"),
        ("idle_in_transaction_session_timeout", "0"),
        ("transaction_timeout", "0"),
        ("default_transaction_isolation", "read committed"),
        ("datestyle", "ISO"),
        ("intervalstyle", "postgres"),
        ("extra_float_digits", "3"),
        // the publisher sends UTF8 (walrcv::connect); statements are made of it
        ("client_encoding", "UTF8"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    // SequenceSyncWorkerMain: sequences are set whatever
    // default_transaction_read_only says
    if kind == Kind::Seq {
        opts.push(("default_transaction_read_only".into(), "off".into()));
    }
    let mut guc = (**g).clone();
    let encoding = (cat.database(db)).map_or(6, |d| d.encoding);
    if let Err(e) = guc.start_backend(&user, true, &opts, encoding_name(encoding)) {
        report(e);
        return Ok(Stop::Exit);
    }
    let sess = Session::new(
        shared,
        (pid, proc),
        (cat.clone(), dbname),
        (&user, superuser),
        guc,
        flags.clone(),
    );
    sess.log.with(|c| {
        c.backend = backend;
        c.pid = pid;
    });
    let now = query::pgstat::now();
    shared.stats.set_backend(pid, |b| {
        b.aux = backend;
        b.db = db;
        b.user = sub.subowner;
        b.backend_start = now;
        b.proc_number = proc;
        b.state = "active";
        b.wait = sess.wait.clone();
    });
    let c = shared.cluster();
    let w = RepWorker {
        subid,
        pid,
        leader_pid: feed.as_ref().map_or(0, |f| f.leader),
        db,
        relid: if let Kind::Table(r) = kind { r } else { 0 },
        seqsync: kind == Kind::Seq,
        // logicalrep_worker_launch: a retaining apply worker starts from
        // the conflict detection slot's xmin (the launcher made the slot,
        // and reset it for a new database, before starting it; it moves
        // the xmin on only once this worker reports)
        oldest_nonremovable_xid: if kind == Kind::Apply
            && feed.is_none()
            && sub.subretaindeadtuples
            && sub.subretentionactive
        {
            slot_xmin(&c)
        } else {
            0
        },
        ..Default::default()
    };
    let nonremovable = w.oldest_nonremovable_xid;
    if !c.repworkers.start(w) {
        return Ok(Stop::Exit);
    }
    let conninfo = sub.subconninfo.clone().unwrap_or_default();
    let scans = Rc::new(ReplScans::default());
    *sess.query.server_planning.borrow_mut() = Some(scans.clone());
    let mut a = Apply {
        shared,
        sess,
        out: Vec::new(),
        pid,
        db,
        dbname: dbname.to_string(),
        sub,
        conninfo,
        origin: feed.as_ref().map_or(0, |f| f.origin),
        rels: feed
            .as_mut()
            .map(|f| std::mem::take(&mut f.rels))
            .unwrap_or_default(),
        states: HashMap::new(),
        seen: None,
        in_xact: None,
        received: 0,
        applied: 0,
        last_reported: (0, 0),
        temp: None,
        streams: HashMap::new(),
        stream: None,
        plans: HashMap::new(),
        scans,
        pa: HashMap::new(),
        pa_xid: 0,
        pa_subxacts: Vec::new(),
        pa_changes: 0,
        pa_block_end: false,
        pa_started: feed
            .as_ref()
            .map_or_else(Default::default, |f| f.started.clone()),
        locks: storage::lmgr::SessionLocks::new(&c, pid),
        ectx: ErrCtx::default(),
        skip: 0,
        parallel: feed.is_some(),
        applying: false,
        kind,
        table_starts: HashMap::new(),
        seq_start: None,
        seq_done: Arc::default(),
        pending_seqs: false,
        nonremovable,
        rdt: Rdt::default(),
    };
    let mut r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match (&feed, kind) {
        (Some(f), _) => a.run_parallel(f),
        (None, Kind::Seq) => a.run_seq(),
        _ => a.run(),
    }))
    .unwrap_or_else(|p| Err(panic_error(&*p)));
    if let Err(e) = &r {
        a.sess.error(&mut a.out, e.clone());
        // pgstat_report_subscription_error (a parallel worker's error is
        // its leader's)
        if !a.parallel && a.applying && e.severity < errors::Severity::Fatal {
            let i = match kind {
                Kind::Seq => 1,
                Kind::Table(_) => 2,
                Kind::Apply => 0,
            };
            shared.stats.count_sub(subid, i);
        }
        // DisableSubscriptionAndExit
        if !a.parallel
            && a.applying
            && a.sub.subdisableonerr
            && e.severity < errors::Severity::Fatal
        {
            match a.disable() {
                Err(e) => a.sess.error(&mut a.out, e),
                // ApplyLauncherForgetWorkerStartTime: ALTER SUBSCRIPTION
                // ENABLE starts it again at once, not wal_retrieve_retry_interval
                // after this start
                Ok(()) if kind == Kind::Apply => r = Ok(Stop::Restart),
                Ok(()) => {}
            }
        }
    }
    // logicalrep_worker_detach: the parallel workers go with the leader
    a.locks.unlock_all();
    for (_, p) in a.pa.drain() {
        p.flags.terminate.store(true, Ordering::SeqCst);
        drop(p.tx);
        let _ = p.thread.join();
    }
    a.sess.end_session();
    a.locks.unlock_all();
    // what DROP SUBSCRIPTION waits for: the origin is free then
    c.origins.release_all(pid);
    c.repworkers.finish(pid);
    r
}

impl Apply<'_> {
    fn log(&self, msg: &'static str, a: Vec<errors::Arg>) {
        self.sess.log.log(&PgError::new(
            errors::Severity::Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            msg,
            a,
        ));
    }

    /// `DisableSubscriptionAndExit` after the error was reported.
    fn disable(&mut self) -> R<()> {
        // AbortOutOfAnyTransaction
        if self.sess.xact.in_block() {
            let _ = self.sql("ROLLBACK");
        }
        let subid = self.sub.oid;
        self.with_xact(|cat, x| {
            let n = cat.sub_update(x, subid, |e| e.bool("subenabled", false))?;
            Ok(((), Some(n)))
        })?;
        let name = self.sub.subname.clone();
        self.log(
            "subscription \"%s\" has been disabled because of an error",
            args![name.as_str()],
        );
        Ok(())
    }

    /// `apply_error_callback`: the CONTEXT of an error applying a message.
    fn add_context(&self, mut e: PgError) -> PgError {
        let x = &self.ectx;
        if x.command == 0 {
            return e;
        }
        let origin = match self.kind {
            Kind::Table(r) => format!("pg_{}_{r}", self.sub.oid),
            _ => format!("pg_{}", self.sub.oid),
        };
        let cmd = message_type(x.command);
        let (hi, lo) = ((x.finish >> 32) as u32, x.finish as u32);
        let m = match (&x.rel, x.xid, x.finish) {
            (None, 0, _) => errors::Msg {
                id: "processing remote data for replication origin \"%s\" during message type \"%s\"",
                args: args![origin, cmd],
            },
            (None, xid, 0) => errors::Msg {
                id: "processing remote data for replication origin \"%s\" during message type \"%s\" in transaction %u",
                args: args![origin, cmd, xid],
            },
            (None, xid, _) => errors::Msg {
                id: "processing remote data for replication origin \"%s\" during message type \"%s\" in transaction %u, finished at %X/%08X",
                args: args![origin, cmd, xid, hi, lo],
            },
            (Some((nsp, rel)), xid, 0) => errors::Msg {
                id: "processing remote data for replication origin \"%s\" during message type \"%s\" for replication target relation \"%s.%s\" in transaction %u",
                args: args![origin, cmd, nsp.as_str(), rel.as_str(), xid],
            },
            (Some((nsp, rel)), xid, _) => errors::Msg {
                id: "processing remote data for replication origin \"%s\" during message type \"%s\" for replication target relation \"%s.%s\" in transaction %u, finished at %X/%08X",
                args: args![origin, cmd, nsp.as_str(), rel.as_str(), xid, hi, lo],
            },
        };
        e.context = Some(match e.context.take() {
            Some(c) => errors::Msg {
                id: "%s\n%s",
                args: args![c, m],
            },
            None => m,
        });
        e
    }

    /// `set_apply_error_context_xact`.
    fn set_xact(&mut self, xid: u32, finish: u64) {
        self.ectx.xid = xid;
        self.ectx.finish = finish;
    }

    /// `reset_apply_error_context_info` (the message type is restored by
    /// [`Self::apply_message`]).
    fn reset_xact(&mut self) {
        self.ectx.rel = None;
        self.set_xact(0, 0);
    }

    /// `maybe_start_skipping_changes`.
    fn maybe_skip(&mut self, finish: u64) {
        let skip = self.sub.subskiplsn as u64;
        if skip == 0 || skip != finish {
            return;
        }
        self.skip = finish;
        self.log(
            "logical replication starts skipping transaction at LSN %X/%08X",
            args![(finish >> 32) as u32, finish as u32],
        );
    }

    /// `stop_skipping_changes`.
    fn stop_skipping(&mut self) {
        let skip = std::mem::take(&mut self.skip);
        if skip != 0 {
            self.log(
                "logical replication completed skipping transaction at LSN %X/%08X",
                args![(skip >> 32) as u32, skip as u32],
            );
        }
    }

    /// `clear_subscription_skip_lsn`: a set skip-LSN goes with the first
    /// remote transaction finished, in its transaction (or one of its own).
    fn clear_skip_lsn(&mut self, finish: u64) -> R<()> {
        let mine = self.sub.subskiplsn;
        if mine == 0 || self.parallel {
            return Ok(());
        }
        let own = self.sess.xact.tx().is_err();
        if own {
            self.sql("BEGIN")?;
        }
        let subid = self.sub.oid;
        let cur = self.sess.xact.catalog()?.expect("a database session");
        let x = self.sess.xact.tx()?;
        x.lock_object(0, catalog::PG_SUBSCRIPTION, subid, ACCESS_SHARE, false)?;
        // a skip-LSN changed meanwhile stays
        if (cur.subscription_by_oid(subid)).is_some_and(|s| s.subskiplsn == mine) {
            let n = cur.sub_update(x, subid, |e| e.lsn(0))?;
            let base = self.sess.xact.catalog_base(&cur);
            self.sess.xact.set_catalog(base, Arc::new(n));
        }
        if own {
            self.sql("COMMIT")?;
        }
        self.sub.subskiplsn = 0;
        let mine = mine as u64;
        if mine != finish {
            let e = PgError::new(
                errors::Severity::Warning,
                sqlstate::WARNING,
                "skip-LSN of subscription \"%s\" cleared",
                args![self.sub.subname.as_str()],
            )
            .detail(
                "Remote transaction's finish WAL location (LSN) %X/%08X did not match skip-LSN %X/%08X.",
                args![
                    (finish >> 32) as u32,
                    finish as u32,
                    (mine >> 32) as u32,
                    mine as u32
                ],
            );
            self.sess.log.log(&e);
        }
        Ok(())
    }

    /// One statement as a simple query; its tag.
    fn sql(&mut self, sql: &str) -> R<Option<String>> {
        self.sql_io(sql, None)
    }

    fn sql_io(&mut self, sql: &str, copy: Option<&mut pgclient::Conn>) -> R<Option<String>> {
        self.sess.flags.cancel.store(false, Ordering::SeqCst);
        self.out.clear();
        let mut io = Io(copy);
        self.sess
            .simple_query(&mut self.out, &mut io, sql.as_bytes())?;
        let tag = last_tag(&self.out);
        self.out.clear();
        Ok(tag)
    }

    /// Runs the change statement `sql` with parameters `params` from a
    /// plan cached for its text and types (`GetCachedPlan`); the rows it
    /// processed.
    ///
    /// With `owner` the statement runs as that user (the table owner,
    /// `SwitchToUntrustedUser`).
    fn exec(&mut self, sql: String, params: Params, owner: Option<Oid>) -> R<u64> {
        self.exec_rows(sql, params, owner, None)
    }

    /// [`Self::exec`], the rows it returns going to `rows`.
    fn exec_rows(
        &mut self,
        sql: String,
        params: Params,
        owner: Option<Oid>,
        mut rows: Option<&mut Rows>,
    ) -> R<u64> {
        let (types, vals): (Vec<Oid>, Vec<Option<String>>) = params.into_iter().unzip();
        let key = (sql, types);
        if !self.plans.contains_key(&key) {
            // ponytail: shapes (NULL keys, unchanged TOAST) of dropped or
            // altered tables pile up; drop them all now and then
            if self.plans.len() >= 256 {
                self.plans.clear();
            }
            let raw = self.sess.parse(&key.0)?.pop().expect("one statement");
            // a query's result columns, which the plan made again must keep
            let result = match rows {
                Some(_) => self.sess.with_query_ctx(|ctx| {
                    let p = query::prepare_for_bind_params(&key.0, &raw, ctx, &key.1)?.0;
                    Ok(p.columns().map(<[_]>::to_vec))
                })?,
                None => None,
            };
            let ent = query::preparecmds::PreparedStmt::new(
                key.0.as_str().into(),
                Some(Rc::new(raw)),
                key.1.clone(),
                result,
                None,
            );
            self.plans.insert(key.clone(), ent);
        }
        let ent = self.plans[&key].clone();
        // begin_replication_step / end_replication_step: a statement start
        // and, after it, a CommandCounterIncrement
        self.sess.flags.cancel.store(false, Ordering::SeqCst);
        self.sess.xact.stmt_start = types::datetime::current_timestamp();
        let n = loop {
            let r = self.sess.with_query_ctx(|ctx| {
                let (user, _restricted) = match owner {
                    Some(o) => {
                        let (c, g) = ctx.switch_to_untrusted_user(o)?;
                        (Some(c), g)
                    }
                    None => (None, None),
                };
                let ctx = user.as_ref().unwrap_or(ctx);
                // a lock wait that took up changes to the table: plan again
                ctx.xact.arm_lock_retry(false);
                let params = (vals.iter().zip(&ent.param_types))
                    .map(|(v, &t)| {
                        v.as_deref()
                            .map(|v| query::bind_param(ctx, t, v))
                            .transpose()
                    })
                    .collect::<R<Vec<_>>>()?;
                let p = query::preparecmds::bind_plan(&ent, &params, ctx)?;
                query::check_permissions(&p, ctx)?;
                let mut sink = |r: Vec<Option<String>>, _| {
                    if let Some(rows) = rows.as_mut() {
                        rows.push(r);
                    }
                    Ok(())
                };
                let (tag, notices) = query::execute_params(&p, ctx, &params, &mut sink)?;
                let n = tag.rsplit(' ').next().and_then(|n| n.parse().ok());
                Ok((n.unwrap_or(0), notices))
            });
            if !self.sess.xact.tx().is_ok_and(|t| t.take_lock_retry()) {
                break r;
            }
        };
        let (n, notices) = n?;
        self.sess.xact.command_counter_increment()?;
        if !notices.is_empty() || !self.sess.query.notices.borrow().is_empty() {
            self.sess.notices.extend(notices);
            self.out.clear();
            let r = self.sess.send_notices(&mut self.out);
            self.out.clear();
            r?;
        }
        Ok(n)
    }

    /// The latest committed catalogs.
    fn catalog(&self) -> R<Arc<CatalogSnapshot>> {
        self.shared.catalogs().get(self.db, &self.dbname)
    }

    /// Runs `f` in a transaction of its own; the catalogs it returns are
    /// the transaction's.
    fn with_xact<T>(
        &mut self,
        f: impl FnOnce(&CatalogSnapshot, &storage::Transaction) -> R<(T, Option<CatalogSnapshot>)>,
    ) -> R<T> {
        self.sql("BEGIN")?;
        let cur = self.sess.xact.catalog()?.expect("a database session");
        let (t, new) = f(&cur, self.sess.xact.tx()?)?;
        if let Some(n) = new {
            let base = self.sess.xact.catalog_base(&cur);
            self.sess.xact.set_catalog(base, Arc::new(n));
        }
        self.sql("COMMIT")?;
        Ok(t)
    }

    /// `maybe_reread_subscription` and the table states, when the
    /// catalogs changed.
    fn reread(&mut self) -> R<Option<Stop>> {
        let cat = self.catalog()?;
        if self.seen.as_ref().is_some_and(|s| Arc::ptr_eq(s, &cat)) {
            return Ok(None);
        }
        let name = self.sub.subname.clone();
        let Some(new) = cat.subscription_by_oid(self.sub.oid).cloned() else {
            self.log(
                "logical replication worker for subscription \"%s\" will stop because the subscription was removed",
                args![name.as_str()],
            );
            return Ok(Some(Stop::Exit));
        };
        if !new.subenabled {
            self.log(
                "logical replication worker for subscription \"%s\" will stop because the subscription was disabled",
                args![name.as_str()],
            );
            return Ok(Some(Stop::Exit));
        }
        if self.sess.superuser && !cat.is_superuser(new.subowner) {
            self.log(
                "logical replication worker for subscription \"%s\" will restart because the subscription owner's superuser privileges have been revoked",
                args![name.as_str()],
            );
            return Ok(Some(Stop::Restart));
        }
        let o = &self.sub;
        if new.subconninfo != o.subconninfo
            || new.subname != o.subname
            || new.subslotname != o.subslotname
            || new.subpublications != o.subpublications
            || new.subbinary != o.subbinary
            || new.substream != o.substream
            || new.suborigin != o.suborigin
            || new.subserver != o.subserver
            || new.subowner != o.subowner
            || new.subpasswordrequired != o.subpasswordrequired
            || new.subrunasowner != o.subrunasowner
            || new.subfailover != o.subfailover
        {
            self.log(
                "logical replication worker for subscription \"%s\" will restart because of a parameter change",
                args![name.as_str()],
            );
            return Ok(Some(Stop::Restart));
        }
        self.sub = new;
        // FetchRelationStates: tables, and whether a sequence waits
        let is_seq = |r: Oid| cat.rel(r).is_some_and(|c| c.relkind == b'S');
        let mine = || (cat.rows.subscription_rel.iter()).filter(|r| r.srsubid == self.sub.oid);
        self.pending_seqs = mine().any(|r| r.srsubstate != b'r' && is_seq(r.srrelid));
        self.states = mine()
            .filter(|r| !is_seq(r.srrelid))
            .map(|r| (r.srrelid, (r.srsubstate, r.srsublsn.unwrap_or(0) as u64)))
            .collect();
        // the local targets may have changed
        for r in self.rels.values_mut() {
            r.local = local_target(&cat, &r.nsp, &r.name);
            r.types = col_types(&cat, r.local, &r.cols);
        }
        self.seen = Some(cat);
        Ok(None)
    }

    fn connect(&mut self, appname: &str) -> R<pgclient::Conn> {
        let cat = self.catalog()?;
        // GetSubscription: a subscription to a foreign server has the
        // FDW's connection string
        if self.sub.subserver != 0 {
            self.conninfo = query::subscription_conninfo(&cat, &self.sub)?;
        }
        let must_use_password =
            self.sub.subpasswordrequired && !cat.is_superuser(self.sub.subowner);
        match query::walrcv::connect(&self.conninfo, appname, must_use_password)? {
            Ok(c) => Ok(c),
            Err(msg) => Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                match self.kind {
                    Kind::Apply => {
                        "apply worker for subscription \"%s\" could not connect to the publisher: %s"
                    }
                    Kind::Table(_) => {
                        "table synchronization worker for subscription \"%s\" could not connect to the publisher: %s"
                    }
                    Kind::Seq => {
                        "sequencesync worker for subscription \"%s\" could not connect to the publisher: %s"
                    }
                },
                args![self.sub.subname.as_str(), msg],
            )),
        }
    }

    /// `InitializeLogRepWorker`: the subscription's lock, so a DROP
    /// SUBSCRIPTION that holds it ends first (its stop request ends the
    /// wait), then whether the subscription is still there.
    fn lock_subscription(&mut self) -> R<bool> {
        let (c, pid, subid) = (self.shared.cluster(), self.pid, self.sub.oid);
        let flags = self.sess.flags.clone();
        let stop = {
            let c = c.clone();
            move || flags.terminate.load(Ordering::SeqCst) || c.repworkers.should_stop(pid)
        };
        self.sql("BEGIN")?;
        let x = self.sess.xact.tx()?;
        x.set_lock_wait(storage::lmgr::LockWait {
            cancel: Some(Rc::new(stop.clone())),
            ..Default::default()
        });
        let locked = x.lock_object(0, catalog::PG_SUBSCRIPTION, subid, ACCESS_SHARE, false);
        self.sql(if locked.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
        if let Err(e) = locked {
            return if stop() { Ok(false) } else { Err(e) };
        }
        if self.catalog()?.subscription_by_oid(subid).is_none() {
            self.log(
                "logical replication worker for subscription %u will not start because the subscription was removed during startup",
                args![subid],
            );
            return Ok(false);
        }
        Ok(true)
    }

    fn run(&mut self) -> R<Stop> {
        if !self.lock_subscription()? {
            return Ok(Stop::Exit);
        }
        if let Some(s) = self.reread()? {
            return Ok(s);
        }
        let name = self.sub.subname.clone();
        let c = self.shared.cluster();
        let (slot, appname) = if let Kind::Table(relid) = self.kind {
            // run_tablesync_worker: the copy, then the stream from the
            // table's own slot and origin up to the apply worker's position
            self.applying = true;
            let Some(slot) = self.table_sync_start(relid)? else {
                return Ok(Stop::Exit);
            };
            self.applying = false;
            (slot.clone(), slot)
        } else {
            let Some(slot) = self.sub.subslotname.clone() else {
                return Err(errors::error!(
                    sqlstate::INTERNAL_ERROR,
                    "subscription has no replication slot set"
                ));
            };
            // the origin, made by CREATE SUBSCRIPTION (replorigin_session_setup)
            let oname = format!("pg_{}", self.sub.oid);
            let origin = self.with_xact(|cat, x| {
                let id = query::exec::originfuncs::origin_by_name(cat, x, &oname, true)?;
                let id = match id {
                    Some(id) => id,
                    None => query::exec::originfuncs::create(cat, x, &oname)?,
                };
                Ok((id, None))
            })?;
            c.origins.acquire(origin, self.pid, 0)?;
            self.origin = origin;
            self.log(
                "logical replication apply worker for subscription \"%s\" has started",
                args![name.as_str()],
            );
            (slot, name.clone())
        };
        let start = c.origins.get(self.origin).map_or(0, |s| s.remote_lsn);
        let mut conn = self.connect(&appname)?;
        // run_apply_worker: two_phase stays PENDING till every table is
        // READY (a tablesync worker streams without it)
        if self.kind == Kind::Apply
            && self.sub.subtwophasestate == TWOPHASE_PENDING
            && self.all_ready()
        {
            let subid = self.sub.oid;
            self.with_xact(|cat, x| {
                let n =
                    cat.sub_update(x, subid, |e| e.char("subtwophasestate", TWOPHASE_ENABLED))?;
                Ok(((), Some(n)))
            })?;
            self.sub.subtwophasestate = TWOPHASE_ENABLED;
        }
        // libpqrcv_startstreaming
        let pubs: Vec<String> = (self.sub.subpublications.iter())
            .map(|p| quote_ident(p))
            .collect();
        let origin_opt = self.sub.suborigin.clone().unwrap_or_else(|| "any".into());
        let cmd = format!(
            "START_REPLICATION SLOT {} LOGICAL {:X}/{:08X} (proto_version '4', {}{}origin {}, publication_names {}{})",
            quote_ident(&slot),
            start >> 32,
            start as u32,
            match self.sub.substream {
                b'f' => "",
                b'p' => "streaming 'parallel', ",
                _ => "streaming 'on', ",
            },
            if self.sub.subtwophasestate == TWOPHASE_ENABLED && self.kind == Kind::Apply {
                "two_phase 'on', "
            } else {
                ""
            },
            quote_literal(&origin_opt),
            quote_literal(&pubs.join(",")),
            if self.sub.subbinary {
                ", binary 'true'"
            } else {
                ""
            }
        );
        let r = conn.exec(&cmd);
        if r.status != pgclient::Status::CopyOut {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::PROTOCOL_VIOLATION,
                "could not start WAL streaming: %s",
                args![r.error_message().trim_end().to_string()],
            ));
        }
        self.applying = true;
        self.received = start;
        self.applied = start;
        // retention enabled after the launcher started us: it sets the xid
        // at the start
        if self.kind == Kind::Apply
            && self.sub.subretaindeadtuples
            && self.sub.subretentionactive
            && self.nonremovable == 0
        {
            self.log(
                "logical replication worker for subscription \"%s\" will restart because the option %s was enabled during startup",
                args![name.as_str(), "retain_dead_tuples"],
            );
            return Ok(Stop::Restart);
        }
        let mut last_feedback = Instant::now();
        loop {
            if self.shared.shutting_down.load(Ordering::SeqCst)
                || self.sess.flags.terminate.load(Ordering::SeqCst)
            {
                return Ok(Stop::Exit);
            }
            if c.repworkers.should_stop(self.pid) {
                return Ok(Stop::Exit);
            }
            if self.in_xact.is_none() {
                if let Some(s) = self.reread()? {
                    return Ok(s);
                }
                if let Kind::Table(relid) = self.kind {
                    // ProcessSyncingTablesForSync
                    if self.stream.is_none() && self.table_sync_done(relid)? {
                        drop(conn);
                        self.table_sync_finish(relid, &slot)?;
                        return Ok(Stop::Exit);
                    }
                } else {
                    self.process_tables()?;
                    self.sync_sequences();
                }
                if self.kind == Kind::Apply
                    && self.sub.subtwophasestate == TWOPHASE_PENDING
                    && self.all_ready()
                {
                    self.log(
                        "logical replication apply worker for subscription \"%s\" will restart so that two_phase can be enabled",
                        args![name.as_str()],
                    );
                    return Ok(Stop::Restart);
                }
            }
            // LogicalRepApplyLoop: pgstat_report_stat(true) outside a transaction
            if self.in_xact.is_none() {
                self.report_stats(true);
            }
            let w = (self.sess.wait).start(storage::wait_event::LOGICAL_APPLY_MAIN);
            let ok = conn.wait(Duration::from_millis(100));
            drop(w);
            if !ok {
                return Err(conn_lost(&conn));
            }
            if let Some(e) = conn.take_error() {
                return Err(PgError::new(
                    errors::Severity::Error,
                    sqlstate::CONNECTION_FAILURE,
                    "could not receive data from WAL stream: %s",
                    args![e.error_message().trim_end().to_string()],
                ));
            }
            let mut reply = false;
            let mut status = false;
            while let Some(d) = conn.try_copy_data() {
                let mut m = Msg(&d, 1);
                match d.first() {
                    Some(b'w') => {
                        let (start, end, send) = (m.u64(), m.u64(), m.u64() as i64);
                        self.received = self.received.max(start).max(end);
                        let now = query::pgstat::now();
                        let recv = self.received;
                        c.repworkers.update(self.pid, |w| {
                            w.received_lsn = recv;
                            w.last_send_time = send;
                            w.last_receipt_time = now;
                        });
                        self.apply_message(&d[25..])
                            .map_err(|e| self.add_context(e))?;
                    }
                    Some(b'k') => {
                        let (end, send) = (m.u64(), m.u64() as i64);
                        reply |= m.u8() == 1;
                        self.received = self.received.max(end);
                        let now = query::pgstat::now();
                        let recv = self.received;
                        c.repworkers.update(self.pid, |w| {
                            w.received_lsn = recv;
                            w.last_send_time = send;
                            w.last_receipt_time = now;
                            w.latest_end_lsn = end;
                            w.latest_end_time = send;
                        });
                    }
                    // PrimaryStatusUpdate
                    Some(b's') => {
                        let r = &mut self.rdt;
                        r.remote_lsn = m.u64();
                        r.remote_oldestxid = m.u64();
                        r.remote_nextxid = m.u64();
                        r.reply_time = m.u64() as i64;
                        if r.remote_lsn == 0 {
                            return Err(errors::error!(
                                sqlstate::INTERNAL_ERROR,
                                "cannot get the latest WAL position from the publisher"
                            ));
                        }
                        status = true;
                        let (now, send) = (query::pgstat::now(), r.reply_time);
                        c.repworkers.update(self.pid, |w| {
                            w.last_send_time = send;
                            w.last_receipt_time = now;
                        });
                    }
                    _ => {}
                }
            }
            if conn.take_copy_done() {
                self.log("data stream from publisher has ended", vec![]);
                return Ok(Stop::Exit);
            }
            // ProcessParallelApplyMessages: a worker that ended early failed
            if let Some(&xid) =
                (self.pa.iter()).find_map(|(x, p)| p.thread.is_finished().then_some(x))
            {
                self.pa_finish(xid)?;
            }
            // send_feedback
            let flush = if self.in_xact.is_some() || !self.streams.is_empty() || !self.pa.is_empty()
            {
                self.applied
            } else {
                self.received
            };
            let pos = (self.received, flush);
            // a moved position is reported at most every 100ms: our
            // walsender reads replies only between batches, and a flood of
            // them could fill its socket while it waits to write to ours
            let since = last_feedback.elapsed();
            if reply
                || (pos != self.last_reported && since >= Duration::from_millis(100))
                || since > Duration::from_secs(10)
            {
                let mut m = vec![b'r'];
                for v in [pos.0, pos.1, pos.1, query::pgstat::now() as u64] {
                    m.extend(v.to_be_bytes());
                }
                m.push(0);
                if !conn.put_copy_data(&m) {
                    return Err(conn_lost(&conn));
                }
                self.last_reported = pos;
                last_feedback = Instant::now();
            }
            if let Some(s) = self.maybe_advance_nonremovable_xid(&mut conn, status, flush)? {
                return Ok(s);
            }
        }
    }

    /// `should_apply_changes_for_rel`. A table not READY has its state
    /// read again (`logicalrep_rel_open`): a REFRESH may have added it
    /// since [`Self::reread`] (which runs only between transactions).
    fn should_apply(&self, relid: Oid) -> R<bool> {
        if let Kind::Table(mine) = self.kind {
            return Ok(relid == mine);
        }
        let mut st = self.states.get(&relid).copied();
        if !matches!(st, Some((b'r', _))) {
            let cat = self.catalog()?;
            st = (cat.rows.subscription_rel.iter())
                .find(|r| r.srsubid == self.sub.oid && r.srrelid == relid)
                .map(|r| (r.srsubstate, r.srsublsn.unwrap_or(0) as u64));
        }
        Ok(match st {
            Some((b'r', _)) => true,
            Some((b's', lsn)) => self.in_xact.is_some_and(|f| lsn <= f),
            _ => false,
        })
    }

    /// `process_syncing_tables_for_apply`: SYNCDONE tables the stream
    /// passed are READY.
    ///
    /// The stream skipped such a table's transactions that committed
    /// before its sync point (the copy has them) without a local commit,
    /// so the origin may still be behind them: a restart from there (for
    /// two_phase, a parameter change, an error) would apply them again to
    /// the READY table. So the change to READY also moves the origin to
    /// where the stream is, which is what the feedback reports as flushed:
    /// every remote transaction committed before it was applied or
    /// skipped (one still streaming commits later, and is sent whole).
    fn mark_ready(&mut self) -> R<()> {
        let pos = self.received.max(self.applied);
        let done: Vec<(Oid, u64)> = (self.states.iter())
            .filter(|(_, (s, lsn))| *s == b's' && *lsn <= pos)
            .map(|(r, (_, l))| (*r, *l))
            .collect();
        let (subid, origin) = (self.sub.oid, self.origin);
        for (relid, lsn) in done {
            self.with_xact(|cat, x| {
                x.set_origin((origin, pos, 0));
                // the tablesync origin, if its worker left it
                let oname = format!("pg_{subid}_{relid}");
                query::exec::originfuncs::drop_by_name(cat, x, &oname, true, false)?;
                let n = cat.sub_rel_set(x, subid, relid, b'r', Some(lsn as i64))?;
                Ok(((), Some(n)))
            })?;
            self.states.insert(relid, (b'r', lsn));
        }
        Ok(())
    }

    /// `AllTablesyncsReady`: there are tables, all READY.
    fn all_ready(&self) -> bool {
        !self.states.is_empty() && self.states.values().all(|s| s.0 == b'r')
    }

    /// `LogicalRepSyncSequences`: the sequences in INIT state get the
    /// publisher's values, in batches of 100 per transaction
    /// (`copy_sequences`).
    fn run_seq(&mut self) -> R<Stop> {
        if !self.lock_subscription()? {
            return Ok(Stop::Exit);
        }
        if let Some(s) = self.reread()? {
            return Ok(s);
        }
        self.applying = true;
        let name = self.sub.subname.clone();
        self.log(
            "logical replication sequence synchronization worker for subscription \"%s\" has started",
            args![name.as_str()],
        );
        let cat = self.catalog()?;
        let seqs: Vec<SeqInfo> = (cat.rows.subscription_rel.iter())
            .filter(|r| r.srsubid == self.sub.oid && r.srsubstate == b'i')
            .filter_map(|r| {
                let c = cat.rel(r.srrelid).filter(|c| c.relkind == b'S')?;
                Some(SeqInfo {
                    relid: c.oid,
                    nsp: cat.namespace(c.relnamespace)?.nspname.clone(),
                    name: c.relname.clone(),
                    found: false,
                })
            })
            .collect();
        if !seqs.is_empty() {
            let app = format!(
                "pg_{}_sequence_sync_{}",
                self.sub.oid,
                self.shared.cluster().control.system_identifier
            );
            let mut conn = self.connect(&app)?;
            self.copy_sequences(&mut conn, seqs)?;
        }
        // FinishSyncWorker
        self.log(
            "logical replication sequence synchronization worker for subscription \"%s\" has finished",
            args![name.as_str()],
        );
        Ok(Stop::Exit)
    }

    /// `copy_sequences`: problems are warned about per kind, then fail the
    /// worker (`report_sequence_errors`).
    fn copy_sequences(&mut self, conn: &mut pgclient::Conn, mut seqs: Vec<SeqInfo>) -> R<()> {
        // mismatched, subscriber privileges, publisher privileges
        let mut bad: [Vec<usize>; 3] = Default::default();
        for base in (0..seqs.len()).step_by(100) {
            let end = (base + 100).min(seqs.len());
            let vals: Vec<String> = (base..end)
                .map(|i| {
                    let s = &seqs[i];
                    format!(
                        "({}, {}, {i})",
                        quote_literal(&s.nsp),
                        quote_literal(&s.name)
                    )
                })
                .collect();
            let sql = format!(
                "SELECT s.seqidx, has_sequence_privilege(c.oid, 'SELECT'),\n       ps.*, seq.seqtypid,\n       seq.seqstart, seq.seqincrement, seq.seqmin,\n       seq.seqmax, seq.seqcycle\nFROM ( VALUES {} ) AS s (schname, seqname, seqidx)\nJOIN pg_namespace n ON n.nspname = s.schname\nJOIN pg_class c ON c.relnamespace = n.oid AND c.relname = s.seqname\nJOIN pg_sequence seq ON seq.seqrelid = c.oid\nJOIN LATERAL pg_get_sequence_data(seq.seqrelid) AS ps ON true\n",
                vals.join(", ")
            );
            let r = query::walrcv::exec(conn, &sql).map_err(|e| {
                errors::error!(
                    sqlstate::CONNECTION_FAILURE,
                    "could not fetch sequence information from the publisher: %s",
                    e
                )
            })?;
            self.sql("BEGIN")?;
            if let Some(s) = self.reread()? {
                let _ = self.sql("ROLLBACK");
                return match s {
                    Stop::Exit => Ok(()),
                    _ => Err(errors::error!(
                        sqlstate::ADMIN_SHUTDOWN,
                        "terminating logical replication worker due to administrator command"
                    )),
                };
            }
            for row in 0..r.rows.len() {
                let v = |c: usize| r.value(row, c);
                let idx: usize = v(0).and_then(|x| x.parse().ok()).unwrap_or(usize::MAX);
                if idx < base || idx >= end {
                    return Err(errors::error!(
                        sqlstate::INTERNAL_ERROR,
                        "invalid sequence index %d received from the publisher",
                        idx as i32
                    ));
                }
                let res = self.copy_sequence(&mut seqs[idx], &v).map_err(|e| {
                    let s = &seqs[idx];
                    let m = errors::Msg {
                        id: "synchronizing sequence \"%s.%s\" for subscription \"%s\"",
                        args: args![s.nsp.as_str(), s.name.as_str(), self.sub.subname.as_str()],
                    };
                    let mut e = e;
                    e.context = Some(match e.context.take() {
                        Some(c) => errors::Msg {
                            id: "%s\n%s",
                            args: args![c, m],
                        },
                        None => m,
                    });
                    e
                })?;
                let s = &seqs[idx];
                match res {
                    CopySeq::Done => {}
                    CopySeq::Mismatch => bad[0].push(idx),
                    CopySeq::SubPerm => bad[1].push(idx),
                    CopySeq::PubPerm => bad[2].push(idx),
                    CopySeq::Skipped if s.found => self.log(
                        "skip synchronization of sequence \"%s.%s\" because it has been dropped concurrently",
                        args![s.nsp.as_str(), s.name.as_str()],
                    ),
                    CopySeq::Skipped => {}
                    CopySeq::NotSubscribed => self.log(
                        "skip synchronization of sequence \"%s.%s\" because it is no longer part of subscription \"%s\"",
                        args![s.nsp.as_str(), s.name.as_str(), self.sub.subname.as_str()],
                    ),
                }
            }
            self.sql("COMMIT")?;
        }
        let missing: Vec<usize> = (0..seqs.len()).filter(|&i| !seqs[i].found).collect();
        if bad.iter().all(Vec::is_empty) && missing.is_empty() {
            return Ok(());
        }
        let list = |l: &[usize]| {
            (l.iter())
                .map(|&i| format!("\"{}.{}\"", seqs[i].nsp, seqs[i].name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let warn = |one: &'static str, many: &'static str, l: &[usize]| {
            let mut a = args![list(l)];
            a.push(errors::Arg::Plural(many, l.len() as u64));
            PgError::new(
                errors::Severity::Warning,
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                one,
                a,
            )
        };
        if !bad[0].is_empty() {
            self.sess.log.log(&warn(
                "mismatched or renamed sequence on subscriber (%s)",
                "mismatched or renamed sequences on subscriber (%s)",
                &bad[0],
            ));
        }
        if !bad[1].is_empty() {
            let mut w = warn(
                "insufficient privileges on subscriber sequence (%s)",
                "insufficient privileges on subscriber sequences (%s)",
                &bad[1],
            );
            if self.sub.subrunasowner {
                w.hint = Some(errors::Msg::plural(
                    "Grant UPDATE on the sequence to the subscription owner on the subscriber.",
                    "Grant UPDATE on the sequences to the subscription owner on the subscriber.",
                    bad[1].len() as u64,
                    vec![],
                ));
            }
            self.sess.log.log(&w);
        }
        if !bad[2].is_empty() {
            let mut w = warn(
                "insufficient privileges on publisher sequence (%s)",
                "insufficient privileges on publisher sequences (%s)",
                &bad[2],
            );
            w.hint = Some(errors::Msg::plural(
                "Grant SELECT on the sequence to the role used for the replication connection on the publisher.",
                "Grant SELECT on the sequences to the role used for the replication connection on the publisher.",
                bad[2].len() as u64,
                vec![],
            ));
            self.sess.log.log(&w);
        }
        if !missing.is_empty() {
            self.sess.log.log(&warn(
                "missing sequence on publisher (%s)",
                "missing sequences on publisher (%s)",
                &missing,
            ));
        }
        Err(errors::error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "logical replication sequence synchronization failed for subscription \"%s\"",
            self.sub.subname.as_str()
        ))
    }

    /// `get_and_validate_seq_info` + `copy_sequence` of one row of the
    /// publisher's (`v`: its text values), in the batch's transaction.
    fn copy_sequence<'v>(
        &mut self,
        s: &mut SeqInfo,
        v: &dyn Fn(usize) -> Option<&'v str>,
    ) -> R<CopySeq> {
        // has_sequence_privilege is NULL for a sequence dropped meanwhile
        let Some(priv_) = v(1) else {
            return Ok(CopySeq::Skipped);
        };
        let Some(last) = v(2) else {
            if priv_ == "t" {
                return Ok(CopySeq::Skipped);
            }
            s.found = true;
            return Ok(CopySeq::PubPerm);
        };
        s.found = true;
        let n = |c: usize| v(c).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let lsn = v(4).map_or(0, parse_lsn);
        let cur = self.sess.xact.catalog()?.expect("a database session");
        let Some(rel) = cur.rel(s.relid).cloned() else {
            return Ok(CopySeq::Skipped);
        };
        let x = self.sess.xact.tx()?;
        let Some(f) = cur.sequence_form(x, s.relid)? else {
            return Err(errors::error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for sequence %u",
                s.relid
            ));
        };
        let nsp = cur.namespace(rel.relnamespace).map(|n| n.nspname.as_str());
        if f.seqtypid != n(5) as Oid
            || f.seqstart != n(6)
            || f.seqincrement != n(7)
            || f.seqmin != n(8)
            || f.seqmax != n(9)
            || f.seqcycle != (v(10) == Some("t"))
            || nsp != Some(s.nsp.as_str())
            || rel.relname != s.name
        {
            return Ok(CopySeq::Mismatch);
        }
        // copy_sequence: the subscription's lock keeps a REFRESH from
        // removing the sequence until this commits; the REFRESH SEQUENCES
        // holding it stops this worker (its SIGTERM)
        let subid = self.sub.oid;
        let (c, pid, flags) = (self.shared.cluster(), self.pid, self.sess.flags.clone());
        let stop = move || flags.terminate.load(Ordering::SeqCst) || c.repworkers.should_stop(pid);
        x.set_lock_wait(storage::lmgr::LockWait {
            cancel: Some(Rc::new(stop.clone())),
            ..Default::default()
        });
        if let Err(e) = x.lock_object(0, catalog::PG_SUBSCRIPTION, subid, ACCESS_SHARE, false) {
            return Err(match stop() {
                true => PgError::new(
                    errors::Severity::Fatal,
                    sqlstate::ADMIN_SHUTDOWN,
                    "terminating logical replication worker due to administrator command",
                    vec![],
                ),
                false => e,
            });
        }
        if !(self.catalog()?.rows.subscription_rel.iter())
            .any(|r| r.srsubid == subid && r.srrelid == s.relid)
        {
            return Ok(CopySeq::NotSubscribed);
        }
        // as the sequence's owner unless run_as_owner
        let owner = (!self.sub.subrunasowner).then_some(rel.relowner);
        let mut rows = Rows::new();
        let ps = vec![(26, Some(s.relid.to_string()))];
        let sql = "SELECT pg_catalog.has_sequence_privilege($1, 'UPDATE')".to_string();
        self.exec_rows(sql, ps, owner, Some(&mut rows))?;
        if rows.first().and_then(|r| r[0].as_deref()) != Some("t") {
            return Ok(CopySeq::SubPerm);
        }
        let called = if v(3) == Some("t") { "t" } else { "f" };
        let ps = vec![
            (2205, Some(s.relid.to_string())),
            (20, Some(last.to_string())),
            (16, Some(called.to_string())),
        ];
        let sql = "SELECT pg_catalog.setval($1, $2, $3)".to_string();
        self.exec_rows(sql, ps, owner, Some(&mut rows))?;
        let cur = self.sess.xact.catalog()?.expect("a database session");
        let x = self.sess.xact.tx()?;
        let n = cur.sub_rel_set(x, subid, s.relid, b'r', Some(lsn as i64))?;
        let base = self.sess.xact.catalog_base(&cur);
        self.sess.xact.set_catalog(base, Arc::new(n));
        Ok(CopySeq::Done)
    }

    /// `ProcessSyncingTablesForApply`: SYNCDONE tables the stream passed
    /// are READY ([`Self::mark_ready`]); a table whose tablesync worker
    /// waits (SYNCWAIT) is told to catch up to here (CATCHUP), and the
    /// apply worker waits until it is SYNCDONE; a table without a worker
    /// gets one.
    fn process_tables(&mut self) -> R<()> {
        self.mark_ready()?;
        let pos = self.received.max(self.applied);
        let (c, subid) = (self.shared.cluster(), self.sub.oid);
        let todo: Vec<Oid> = (self.states.iter())
            .filter(|(_, (s, _))| !matches!(s, b'r' | b's'))
            .map(|(r, _)| *r)
            .collect();
        for relid in todo {
            let st = c.repworkers.with_tablesync(subid, relid, |w| {
                let st = w.relstate;
                if st == SYNCWAIT {
                    w.relstate = CATCHUP;
                    w.relstate_lsn = w.relstate_lsn.max(pos);
                }
                st
            });
            match st {
                Some(SYNCWAIT) => self.wait_for_syncdone(relid)?,
                Some(_) => {}
                None => self.launch_sync(Kind::Table(relid)),
            }
        }
        Ok(())
    }

    /// `wait_for_table_state_change(relid, SYNCDONE)`: until the catalog
    /// says so, or the worker or the table is gone.
    fn wait_for_syncdone(&mut self, relid: Oid) -> R<()> {
        let (c, subid) = (self.shared.cluster(), self.sub.oid);
        let _w = (self.sess.wait).start(storage::wait_event::LOGICAL_SYNC_STATE_CHANGE);
        loop {
            if self.shared.shutting_down.load(Ordering::SeqCst)
                || self.sess.flags.terminate.load(Ordering::SeqCst)
                || c.repworkers.should_stop(self.pid)
            {
                return Ok(());
            }
            let cat = self.catalog()?;
            let st = (cat.rows.subscription_rel.iter())
                .find(|r| r.srsubid == subid && r.srrelid == relid)
                .map(|r| (r.srsubstate, r.srsublsn.unwrap_or(0) as u64));
            match st {
                None => return Ok(()),
                Some((b's', lsn)) => {
                    self.states.insert(relid, (b's', lsn));
                    return Ok(());
                }
                _ => {}
            }
            if c.repworkers.with_tablesync(subid, relid, |_| ()).is_none() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// `ProcessSequencesForSync`: a sequencesync worker when sequences
    /// wait and none runs.
    fn sync_sequences(&mut self) {
        if self.seq_done.swap(false, Ordering::SeqCst) {
            self.seq_start = None;
        }
        let workers = self.shared.cluster().repworkers.list();
        if self.pending_seqs && !(workers.iter()).any(|w| w.subid == self.sub.oid && w.seqsync) {
            self.launch_sync(Kind::Seq);
        }
    }

    /// `launch_sync_worker`: a tablesync or sequencesync worker thread, if
    /// a sync worker slot is free and that worker last started at least
    /// wal_retrieve_retry_interval ago (a sequencesync worker that
    /// finished may start again at once).
    fn launch_sync(&mut self, kind: Kind) {
        let g = self.shared.guc();
        let workers = self.shared.cluster().repworkers.list();
        let syncing = (workers.iter())
            .filter(|w| w.subid == self.sub.oid && w.leader_pid == 0 && (w.seqsync || w.relid != 0))
            .count();
        let retry = Duration::from_millis(g.int("wal_retrieve_retry_interval").max(1) as u64);
        let last = match kind {
            Kind::Seq => self.seq_start,
            Kind::Table(r) => self.table_starts.get(&r).copied(),
            Kind::Apply => return,
        };
        if syncing >= g.int("max_sync_workers_per_subscription").max(0) as usize
            || workers.len() >= g.int("max_logical_replication_workers").max(0) as usize
            || last.is_some_and(|t| t.elapsed() < retry)
        {
            return;
        }
        match kind {
            Kind::Table(r) => {
                self.table_starts.insert(r, Instant::now());
            }
            _ => self.seq_start = Some(Instant::now()),
        }
        let (shared, db, dbname, subid) = (
            self.shared.clone(),
            self.db,
            self.dbname.clone(),
            self.sub.oid,
        );
        let done = self.seq_done.clone();
        let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
        let name = match kind {
            Kind::Seq => "logical replication sequencesync worker",
            _ => "logical replication tablesync worker",
        };
        let _ = errors::stack::spawn_server_thread(
            name,
            || {},
            move || {
                let r = apply_worker(&shared, pid, (db, &dbname), subid, None, kind);
                if kind == Kind::Seq && r.is_ok() {
                    done.store(true, Ordering::SeqCst);
                }
            },
        );
    }

    /// `LogicalRepSyncTableStart`: the copy unless it is done
    /// (FINISHEDCOPY), then SYNCWAIT till the apply worker says how far to
    /// catch up (CATCHUP). The slot to stream from; `None` to just exit.
    fn table_sync_start(&mut self, relid: Oid) -> R<Option<String>> {
        let (c, subid, pid) = (self.shared.cluster(), self.sub.oid, self.pid);
        let cat = self.catalog()?;
        let state = (cat.rows.subscription_rel.iter())
            .find(|r| r.srsubid == subid && r.srrelid == relid)
            .map(|r| r.srsubstate);
        let relname = cat.rel(relid).map_or(String::new(), |r| r.relname.clone());
        self.log(
            "logical replication table synchronization worker for subscription \"%s\", table \"%s\" has started",
            args![self.sub.subname.as_str(), relname.as_str()],
        );
        let Some(state @ (b'i' | b'd' | b'f')) = state else {
            self.log_sync_finished(relid);
            return Ok(None);
        };
        c.repworkers.update(pid, |w| w.relstate = state);
        let slot = query::walrcv::tablesync_slot_name(subid, relid, c.control.system_identifier);
        let oname = format!("pg_{subid}_{relid}");
        if state != b'f' {
            self.table_copy(relid, &slot, &oname, state)?;
        }
        // replorigin_session_setup: the copy put the origin at the slot's
        // consistent point, the catch-up moves it on
        let origin = self.with_xact(|cat, x| {
            let id = query::exec::originfuncs::origin_by_name(cat, x, &oname, false)?;
            Ok((id.unwrap_or(0), None))
        })?;
        c.origins.acquire(origin, pid, 0)?;
        self.origin = origin;
        let start = c.origins.get(origin).map_or(0, |s| s.remote_lsn);
        c.repworkers.update(pid, |w| {
            w.relstate = SYNCWAIT;
            w.relstate_lsn = start;
        });
        // wait_for_worker_state_change(CATCHUP)
        let wait = self.sess.wait.clone();
        let _w = wait.start(storage::wait_event::LOGICAL_SYNC_STATE_CHANGE);
        loop {
            if self.shared.shutting_down.load(Ordering::SeqCst)
                || self.sess.flags.terminate.load(Ordering::SeqCst)
                || c.repworkers.should_stop(pid)
                || self.reread()?.is_some()
            {
                return Ok(None);
            }
            let st = (c.repworkers.list().iter())
                .find(|w| w.pid == pid)
                .map(|w| w.relstate);
            if st == Some(CATCHUP) {
                return Ok(Some(slot));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The copy of `LogicalRepSyncTableStart`: DATASYNC, then the rows as
    /// of the new slot's consistent point, committed as FINISHEDCOPY with
    /// the table's origin (`pg_<subid>_<relid>`) at that point.
    fn table_copy(&mut self, relid: Oid, slot: &str, oname: &str, state: u8) -> R<()> {
        let subid = self.sub.oid;
        let mut c2 = self.connect(slot)?;
        // a copy cut short left its slot
        if state == b'd' {
            let e = query::walrcv::drop_slot_at_pub(&mut c2, slot, true)?;
            self.sess.log.log(&e);
        }
        (self.shared.cluster().repworkers).update(self.pid, |w| w.relstate = b'd');
        self.with_xact(|cat, x| {
            let n = cat.sub_rel_set(x, subid, relid, b'd', None)?;
            if query::exec::originfuncs::origin_by_name(&n, x, oname, true)?.is_none() {
                query::exec::originfuncs::create(&n, x, oname)?;
            }
            Ok(((), Some(n)))
        })?;
        let cat = self.catalog()?;
        let Some(rel) = cat.rel(relid) else {
            return Ok(());
        };
        let nsp = cat
            .namespace(rel.relnamespace)
            .map_or(String::new(), |n| n.nspname.clone());
        let relname = rel.relname.clone();
        if let Err(e) =
            query::walrcv::exec(&mut c2, "BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ")
        {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                "table copy could not start transaction on publisher: %s",
                args![e],
            ));
        }
        let at = match query::walrcv::create_slot(
            &mut c2,
            slot,
            false,
            (false, self.sub.subfailover),
            "use",
        ) {
            Ok(l) => parse_lsn(&l),
            Err(e) => {
                return Err(PgError::new(
                    errors::Severity::Error,
                    sqlstate::PROTOCOL_VIOLATION,
                    "could not create replication slot \"%s\": %s",
                    args![slot, e],
                ));
            }
        };
        let t = query::walrcv::fetch_remote_table_info(
            &mut c2,
            &nsp,
            &relname,
            &self.sub.subpublications,
        )?;
        check_cols(
            &cat,
            relid,
            &nsp,
            &relname,
            t.cols.iter().map(String::as_str),
        )?;
        let cols: Vec<String> = t.cols.iter().map(|c| quote_ident(c)).collect();
        let cols = cols.join(", ");
        let collist = if cols.is_empty() {
            String::new()
        } else {
            format!(" ({cols})")
        };
        let remote = qualified(&nsp, &relname);
        // copy_table: binary when the subscription is
        let bin = if self.sub.subbinary {
            " WITH (FORMAT binary)"
        } else {
            ""
        };
        let copy = if t.relkind == b'r' && t.quals.is_empty() && !t.gencols {
            format!("COPY {remote}{collist} TO STDOUT{bin}")
        } else {
            let only = if t.relkind == b'r' { "ONLY " } else { "" };
            let mut q = format!("COPY (SELECT {cols} FROM {only}{remote}");
            for (i, f) in t.quals.iter().enumerate() {
                q.push_str(if i == 0 { " WHERE " } else { " OR " });
                q.push_str(f);
            }
            q.push_str(") TO STDOUT");
            q.push_str(bin);
            q
        };
        let r = c2.exec(&copy);
        if r.status != pgclient::Status::CopyOut {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                "could not start initial contents copy for table \"%s.%s\": %s",
                args![
                    nsp.as_str(),
                    relname.as_str(),
                    r.error_message().trim_end().to_string()
                ],
            ));
        }
        self.sql("BEGIN")?;
        // the copy runs as the table owner unless run_as_owner
        // (SwitchToUntrustedUser), which needs INSERT and no RLS
        let user = if self.sub.subrunasowner {
            self.sub.subowner
        } else {
            let owner = rel.relowner;
            if !cat.member_can_set_role(self.sub.subowner, owner) {
                let name = |r| cat.authid(r).map_or(String::new(), |a| a.rolname.clone());
                return Err(errors::error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "role \"%s\" cannot SET ROLE to \"%s\"",
                    name(self.sub.subowner),
                    name(owner)
                ));
            }
            let role = cat
                .authid(owner)
                .map_or(String::new(), |a| a.rolname.clone());
            self.sql(&format!("SET LOCAL ROLE {}", quote_ident(&role)))?;
            owner
        };
        check_rls(&cat, relid, user)?;
        self.sql_io(
            &format!(
                "COPY {}{collist} FROM STDIN{bin}",
                qualified(&nsp, &relname)
            ),
            Some(&mut c2),
        )?;
        while c2.get_result().is_some() {}
        if let Err(e) = query::walrcv::exec(&mut c2, "COMMIT") {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                "table copy could not finish transaction on publisher: %s",
                args![e],
            ));
        }
        {
            let cur = self.sess.xact.catalog()?.expect("a database session");
            let x = self.sess.xact.tx()?;
            let n = cur.sub_rel_set(x, subid, relid, b'f', None)?;
            let Some(id) = query::exec::originfuncs::origin_by_name(&cur, x, oname, true)? else {
                return Err(errors::error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "replication origin \"%s\" does not exist",
                    oname
                ));
            };
            x.set_origin((id, at, 0));
            let base = self.sess.xact.catalog_base(&cur);
            self.sess.xact.set_catalog(base, Arc::new(n));
        }
        self.sql("COMMIT")?;
        Ok(())
    }

    /// `ProcessSyncingTablesForSync`: caught up to where the apply worker
    /// said (CATCHUP), the table is SYNCDONE here.
    fn table_sync_done(&mut self, relid: Oid) -> R<bool> {
        let (c, pid, subid) = (self.shared.cluster(), self.pid, self.sub.oid);
        let pos = self.received.max(self.applied);
        let caught_up = (c.repworkers.list().iter())
            .find(|w| w.pid == pid)
            .is_some_and(|w| w.relstate == CATCHUP && pos >= w.relstate_lsn);
        if !caught_up {
            return Ok(false);
        }
        c.repworkers.update(pid, |w| {
            w.relstate = b's';
            w.relstate_lsn = pos;
        });
        self.with_xact(|cat, x| {
            let n = cat.sub_rel_set(x, subid, relid, b's', Some(pos as i64))?;
            Ok(((), Some(n)))
        })?;
        Ok(true)
    }

    /// The rest of `ProcessSyncingTablesForSync` once SYNCDONE (the stream
    /// ended): the slot and the origin go (`FinishSyncWorker`).
    fn table_sync_finish(&mut self, relid: Oid, slot: &str) -> R<()> {
        let mut conn = self.connect(slot)?;
        let e = query::walrcv::drop_slot_at_pub(&mut conn, slot, false)?;
        self.sess.log.log(&e);
        drop(conn);
        // replorigin_session_reset, then the origin (the apply worker drops
        // it too if this fails)
        self.shared.cluster().origins.release_all(self.pid);
        let oname = format!("pg_{}_{relid}", self.sub.oid);
        self.with_xact(|cat, x| {
            query::exec::originfuncs::drop_by_name(cat, x, &oname, true, false)?;
            Ok(((), None))
        })?;
        self.log_sync_finished(relid);
        Ok(())
    }

    /// `FinishSyncWorker` of a tablesync worker.
    fn log_sync_finished(&self, relid: Oid) {
        let rel = self
            .catalog()
            .ok()
            .and_then(|c| c.rel(relid).map(|r| r.relname.clone()));
        self.log(
            "logical replication table synchronization worker for subscription \"%s\", table \"%s\" has finished",
            args![self.sub.subname.as_str(), rel.unwrap_or_default()],
        );
    }

    /// `handle_streamed_transaction`: in a stream block, a change goes to
    /// its transaction's file. True if it did.
    fn spool(&mut self, d: &[u8]) -> R<bool> {
        let Some(top) = self.stream else {
            return Ok(false);
        };
        if !matches!(
            d.first(),
            Some(b'R' | b'Y' | b'I' | b'U' | b'D' | b'T' | b'M')
        ) {
            return Ok(d.first() == Some(&b'O'));
        }
        if self.pa.contains_key(&top) {
            self.pa_send(top, d)?;
            // the leader keeps the relation map too (cleanup_rel_sync_cache)
            return Ok(!matches!(d[0], b'R' | b'Y'));
        }
        let xid = Msg(d, 1).u32();
        let s = self.streams.get_mut(&top).ok_or_else(|| {
            errors::error!(
                sqlstate::PROTOCOL_VIOLATION,
                "invalid transaction ID in streamed replication transaction"
            )
        })?;
        if xid != top && !s.subxacts.iter().any(|x| x.0 == xid) {
            s.subxacts.push((xid, s.file.len()));
        }
        s.put(&[&d[..1], d.get(5..).unwrap_or(&[])])?;
        Ok(true)
    }

    /// Where spool files go.
    fn temp(&mut self) -> &Rc<storage::buffile::TempFiles> {
        self.temp.get_or_insert_with(|| {
            let smgr = self.shared.cluster().smgr.clone();
            storage::buffile::TempFiles::new(&smgr, self.pid, Box::new(|_, _, _| {}))
        })
    }

    /// A new spool file.
    fn spool_file(&mut self) -> R<Spool> {
        Ok(Spool {
            file: self.temp().create(storage::smgr::DEFAULT_TABLESPACE)?,
            subxacts: Vec::new(),
            cut: Vec::new(),
        })
    }

    /// `pa_allocate_worker` (`pa_can_start` first): a parallel apply worker
    /// for streamed transaction `xid`, if one may start.
    fn pa_allocate(&mut self, xid: u32) {
        let g = self.shared.guc();
        if self.sub.substream != b'p'
            || self.kind != Kind::Apply
            || self.sub.subskiplsn != 0
            || !self.all_ready()
            || self.pa.len() >= g.int("max_parallel_apply_workers_per_subscription").max(0) as usize
            || self.shared.cluster().repworkers.list().len()
                >= g.int("max_logical_replication_workers").max(0) as usize
            || self.shared.procs.lock().unwrap().is_empty()
        {
            return;
        }
        let (tx, rx) = mpsc::sync_channel(PA_QUEUE);
        let (flags, started) = (Arc::new(Flags::default()), Arc::new(AtomicBool::new(false)));
        let file = PaFile::default();
        let feed = Feed {
            leader: self.pid,
            rx,
            file: file.clone(),
            flags: flags.clone(),
            started: started.clone(),
            rels: self.rels.clone(),
            origin: self.origin,
        };
        let (shared, db, dbname, subid) = (
            self.shared.clone(),
            self.db,
            self.dbname.clone(),
            self.sub.oid,
        );
        let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
        if let Ok(thread) = errors::stack::spawn_server_thread(
            "logical replication parallel apply worker",
            || {},
            move || apply_worker(&shared, pid, (db, &dbname), subid, Some(feed), Kind::Apply),
        ) {
            let p = Pa {
                tx,
                thread,
                flags,
                started,
                stream_locked: false,
                spool: None,
                file,
            };
            self.pa.insert(xid, p);
        }
    }

    /// `pa_lock_stream` / `pa_lock_transaction` and their unlocks: a
    /// session lock on remote `xid`'s apply. A lock outside a transaction
    /// waits in one of its own.
    fn pa_lock(&mut self, xid: u32, kind: u16, mode: i32, take: bool) -> R<()> {
        let tag = (self.db, self.sub.oid, xid, kind);
        if !take {
            self.locks.unlock(tag, mode);
            return Ok(());
        }
        let own = self.sess.xact.tx().is_err();
        if own {
            self.sql("BEGIN")?;
        }
        let r = (self.locks).lock(self.sess.xact.tx()?, tag, mode, true);
        if own {
            let end = self.sql(if r.is_ok() { "COMMIT" } else { "ROLLBACK" });
            r?;
            end?;
            return Ok(());
        }
        r.map(drop)
    }

    /// The leader takes (`true`) or gives up the stream lock of `xid`'s
    /// worker, if it doesn't hold it already / holds it.
    fn pa_stream_lock(&mut self, xid: u32, take: bool) -> R<()> {
        match self.pa.get(&xid) {
            Some(p) if p.stream_locked != take => {}
            _ => return Ok(()),
        }
        self.pa_lock(xid, APPLY_STREAM, ACCESS_EXCLUSIVE, take)?;
        if let Some(p) = self.pa.get_mut(&xid) {
            p.stream_locked = take;
        }
        Ok(())
    }

    /// Whether `xid`'s worker gets the rest from a file.
    fn pa_serialized(&self, xid: u32) -> bool {
        self.pa.get(&xid).is_some_and(|p| p.spool.is_some())
    }

    /// `pa_send_data`, falling back to `pa_switch_to_partial_serialize`
    /// when the worker's channel stays full.
    fn pa_send(&mut self, xid: u32, d: &[u8]) -> R<()> {
        let immediate =
            (self.shared.guc()).enum_str("debug_logical_replication_streaming") == "immediate";
        let Some(p) = self.pa.get_mut(&xid) else {
            return Ok(());
        };
        if p.spool.is_none() {
            if !immediate {
                let (mut m, start) = (d.to_vec(), Instant::now());
                let w = self
                    .sess
                    .wait
                    .start(storage::wait_event::LOGICAL_APPLY_SEND_DATA);
                let sent = loop {
                    match p.tx.try_send(m) {
                        Ok(()) => break Some(true),
                        Err(mpsc::TrySendError::Full(back)) => m = back,
                        Err(mpsc::TrySendError::Disconnected(_)) => break Some(false),
                    }
                    if start.elapsed() >= Duration::from_secs(9) {
                        break None;
                    }
                    thread::sleep(Duration::from_millis(1));
                };
                drop(w);
                match sent {
                    Some(true) => return Ok(()),
                    // it failed: pa_finish says how
                    Some(false) => return self.pa_finish(xid),
                    None => {}
                }
            }
            self.log(
                "logical replication apply worker will serialize the remaining changes of remote transaction %u to a file",
                args![xid],
            );
            let on_close: storage::buffile::SharedOnClose = Arc::new(|_, _| {});
            let s = (self.temp()).create_shared(storage::smgr::DEFAULT_TABLESPACE, on_close)?;
            self.pa.get_mut(&xid).expect("worker").spool = Some(Arc::new(s));
            // the worker waits for the end of the transaction now
            self.pa_stream_lock(xid, true)?;
        }
        let p = self.pa.get_mut(&xid).expect("worker");
        p.spool.as_ref().expect("spool").append(d)
    }

    /// `pa_xact_finish`: hands the worker what was serialized and waits
    /// for it to end the transaction, which keeps the commit order.
    fn pa_finish(&mut self, xid: u32) -> R<()> {
        self.pa_stream_lock(xid, false)?;
        let Some(p) = self.pa.remove(&xid) else {
            return Ok(());
        };
        // FS_SERIALIZE_DONE: read once the channel is drained
        *p.file.lock().unwrap() = p.spool;
        drop(p.tx);
        // pa_wait_for_xact_finish: the worker's transaction lock, a wait
        // the deadlock detector sees
        let w = (self.sess.wait).start(storage::wait_event::LOGICAL_PARALLEL_APPLY_STATE_CHANGE);
        while !p.started.load(Ordering::SeqCst) && !p.thread.is_finished() {
            thread::sleep(Duration::from_millis(10));
        }
        drop(w);
        let locked = self.pa_lock(xid, APPLY_XACT, ACCESS_SHARE, true);
        if locked.is_ok() {
            self.pa_lock(xid, APPLY_XACT, ACCESS_SHARE, false)?;
        }
        if let Err(e) = locked {
            // the worker ends with the leader
            p.flags.terminate.store(true, Ordering::SeqCst);
            let _ = p.thread.join();
            return Err(e);
        }
        let w = (self.sess.wait).start(storage::wait_event::LOGICAL_PARALLEL_APPLY_STATE_CHANGE);
        let r = p.thread.join();
        drop(w);
        match r {
            Ok(Ok(Stop::Done)) => Ok(()),
            // ProcessParallelApplyMessage
            Ok(Err(e)) => {
                let me = errors::Msg::new("logical replication parallel apply worker");
                let ctx = match e.context.clone() {
                    Some(c) => errors::Msg {
                        id: "%s\n%s",
                        args: args![c, me],
                    },
                    None => me,
                };
                let mut e = errors::error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "logical replication parallel apply worker exited due to error"
                );
                e.context = Some(ctx);
                Err(e)
            }
            _ => Err(errors::error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "lost connection to the logical replication parallel apply worker"
            )),
        }
    }

    /// `LogicalParallelApplyLoop`: the leader's messages of one streamed
    /// transaction, till it is committed, prepared or rolled back.
    fn run_parallel(&mut self, f: &Feed) -> R<Stop> {
        if let Some(s) = self.reread()? {
            return Ok(s);
        }
        let c = self.shared.cluster();
        let mut next = None;
        loop {
            if self.shared.shutting_down.load(Ordering::SeqCst)
                || self.sess.flags.terminate.load(Ordering::SeqCst)
                || c.repworkers.should_stop(self.pid)
            {
                return Ok(Stop::Exit);
            }
            let d = match next.take() {
                Some(d) => d,
                None => {
                    let w =
                        (self.sess.wait).start(storage::wait_event::LOGICAL_PARALLEL_APPLY_MAIN);
                    let d = pa_recv(&f.rx, &f.file, true)?;
                    drop(w);
                    match d {
                        Next::Msg(d) => d,
                        Next::Empty => continue,
                        // the leader is gone
                        Next::Gone => return Ok(Stop::Exit),
                    }
                }
            };
            if self.pa_apply(&d).map_err(|e| self.add_context(e))? {
                let xid = self.pa_xid;
                self.pa_lock(xid, APPLY_XACT, ACCESS_EXCLUSIVE, false)?;
                return Ok(Stop::Done);
            }
            // pa_decr_and_wait_stream_block: no next block yet, so wait
            // for the leader's stream lock (a wait the deadlock detector
            // sees: the leader may be waiting for this transaction)
            if std::mem::take(&mut self.pa_block_end) {
                match pa_recv(&f.rx, &f.file, false)? {
                    Next::Msg(d) => next = Some(d),
                    Next::Empty => {
                        let xid = self.pa_xid;
                        self.pa_lock(xid, APPLY_STREAM, ACCESS_SHARE, true)?;
                        self.pa_lock(xid, APPLY_STREAM, ACCESS_SHARE, false)?;
                    }
                    Next::Gone => return Ok(Stop::Exit),
                }
            }
        }
    }

    fn debug(&self, msg: &'static str, a: Vec<errors::Arg>) {
        self.debug_at(errors::Severity::Debug1, msg, a)
    }

    fn debug_at(&self, sev: errors::Severity, msg: &'static str, a: Vec<errors::Arg>) {
        let e = PgError::new(sev, sqlstate::SUCCESSFUL_COMPLETION, msg, a);
        self.sess.log.log(&e);
    }

    /// A parallel apply worker's `apply_dispatch` (the TRANS_PARALLEL_APPLY
    /// cases); true once the transaction is over.
    fn pa_apply(&mut self, d: &[u8]) -> R<bool> {
        let mut m = Msg(d, 1);
        match d.first().copied().unwrap_or(0) {
            b'S' => {
                let (xid, first) = (m.u32(), m.u8() == 1);
                if first {
                    self.sql("BEGIN")?;
                    self.pa_xid = xid;
                    // held till the transaction ends: the leader waits on it
                    self.pa_lock(xid, APPLY_XACT, ACCESS_EXCLUSIVE, true)?;
                    self.pa_started.store(true, Ordering::SeqCst);
                }
                self.pa_changes = 0;
            }
            b'E' => {
                self.debug(
                    "applied %u changes in the streaming chunk",
                    args![self.pa_changes],
                );
                self.pa_block_end = true;
            }
            b'R' | b'Y' | b'I' | b'U' | b'D' | b'T' | b'M' => {
                // handle_streamed_transaction → pa_start_subtrans
                let xid = m.u32();
                self.ectx.xid = self.pa_xid;
                self.pa_changes += 1;
                if xid != self.pa_xid && !self.pa_subxacts.contains(&xid) {
                    let sp = pa_savepoint(self.sub.oid, xid);
                    self.debug(
                        "defining savepoint %s in logical replication parallel apply worker",
                        args![sp.as_str()],
                    );
                    self.sql(&format!("SAVEPOINT {sp}"))?;
                    self.pa_subxacts.push(xid);
                }
                let mut c = vec![d[0]];
                c.extend_from_slice(d.get(5..).unwrap_or(&[]));
                self.apply_message(&c)?;
            }
            b'A' => {
                // pa_stream_abort
                let (xid, sub) = (m.u32(), m.u32());
                if xid == sub {
                    self.sql("ROLLBACK")?;
                } else if let Some(i) = self.pa_subxacts.iter().position(|&x| x == sub) {
                    let sp = pa_savepoint(self.sub.oid, sub);
                    self.debug(
                        "rolling back to savepoint %s in logical replication parallel apply worker",
                        args![sp.as_str()],
                    );
                    self.sql(&format!("ROLLBACK TO SAVEPOINT {sp}"))?;
                    self.pa_subxacts.truncate(i);
                }
                self.pa_block_end = xid != sub;
                self.debug("finished processing the STREAM ABORT command", vec![]);
                return Ok(xid == sub);
            }
            b'c' => {
                let (_xid, _flags) = (m.u32(), m.u8());
                let (_commit, end, ts) = (m.u64(), m.u64(), m.u64() as i64);
                self.sess.xact.tx()?.set_origin((self.origin, end, ts));
                self.sql("COMMIT")?;
                self.debug("finished processing the STREAM COMMIT command", vec![]);
                return Ok(true);
            }
            b'p' => {
                let (_flags, _prepare_lsn, end) = (m.u8(), m.u64(), m.u64());
                let (ts, xid) = (m.u64() as i64, m.u32());
                self.prepare(xid, end, ts)?;
                self.debug("finished processing the STREAM PREPARE command", vec![]);
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    /// `apply_handle_stream_commit` → `apply_spooled_messages`: the
    /// spooled changes of `xid` as one transaction.
    fn apply_spooled(&mut self, xid: u32, commit: u64, end: u64, ts: i64) -> R<()> {
        self.replay_spooled(xid, commit)?;
        self.commit(commit, end, ts)
    }

    /// `apply_handle_commit_internal`: the open transaction committed with
    /// the origin at the remote commit's end.
    fn commit(&mut self, commit: u64, end: u64, ts: i64) -> R<()> {
        self.stop_skipping();
        self.clear_skip_lsn(commit)?;
        // replorigin_session_origin_lsn / _timestamp
        self.sess.xact.tx()?.set_origin((self.origin, end, ts));
        self.sql("COMMIT")?;
        self.applied_to(end);
        Ok(())
    }

    /// The spooled changes of `xid` in a transaction left open.
    fn replay_spooled(&mut self, xid: u32, commit: u64) -> R<()> {
        let Some(mut s) = self.streams.remove(&xid) else {
            return Err(errors::error!(
                sqlstate::PROTOCOL_VIOLATION,
                "invalid transaction ID in streamed replication transaction"
            ));
        };
        self.maybe_skip(commit);
        self.sql("BEGIN")?;
        self.in_xact = Some(commit);
        s.file.rewind()?;
        while let Some(m) = s.next()? {
            self.apply_message(&m)?;
        }
        Ok(())
    }

    /// The remote transaction ending at `end` is done here.
    fn applied_to(&mut self, end: u64) {
        self.in_xact = None;
        self.applied = end;
        self.received = self.received.max(end);
        // apply_handle_commit & co: pgstat_report_stat(false)
        self.report_stats(false);
    }

    /// `pgstat_report_stat`: this worker's table and function counts.
    fn report_stats(&mut self, force: bool) {
        (self.sess.query.stats.borrow_mut()).report(&self.shared.stats, force);
    }

    /// `apply_handle_prepare_internal`: the open transaction prepared as
    /// remote `xid`'s GID, the origin at the remote PREPARE.
    fn prepare(&mut self, xid: u32, end: u64, ts: i64) -> R<()> {
        self.sess.xact.tx()?.set_origin((self.origin, end, ts));
        let gid = twophase_gid(self.sub.oid, xid);
        self.sql(&format!("PREPARE TRANSACTION {}", quote_literal(&gid)))?;
        self.applied_to(end);
        Ok(())
    }

    /// `apply_handle_commit_prepared` / `apply_handle_rollback_prepared`:
    /// FinishPreparedTransaction in a transaction carrying the origin.
    fn finish_prepared(&mut self, xid: u32, commit: bool, end: u64, ts: i64) -> R<()> {
        let gid = twophase_gid(self.sub.oid, xid);
        // a rollback of what never got prepared here (before two_phase
        // was on) is skipped (LookupGXact)
        let c = self.shared.cluster();
        if commit || c.prepared_xacts().iter().any(|p| p.gid == gid) {
            self.sql("BEGIN")?;
            self.sess.xact.tx()?.set_origin((self.origin, end, ts));
            let (user, su) = (self.sub.subowner, self.sess.superuser);
            (self.sess.xact).finish_prepared(&gid, commit, user, su, &self.sess.guc)?;
            self.clear_skip_lsn(end)?;
            self.sql("COMMIT")?;
        }
        self.applied_to(end);
        Ok(())
    }

    /// `apply_dispatch`: the message type shows in an error's context till
    /// the message is done.
    fn apply_message(&mut self, d: &[u8]) -> R<()> {
        let saved = self.ectx.command;
        self.ectx.command = d.first().copied().unwrap_or(0);
        self.dispatch(d)?;
        self.ectx.command = saved;
        Ok(())
    }

    fn dispatch(&mut self, d: &[u8]) -> R<()> {
        if self.spool(d)? {
            return Ok(());
        }
        // a streamed relation (kept by the leader too) is past its xid
        let in_stream = self.stream.is_some() && matches!(d.first(), Some(b'R' | b'Y'));
        let mut m = Msg(d, if in_stream { 5 } else { 1 });
        match d.first().copied().unwrap_or(0) {
            b'S' => {
                // apply_handle_stream_start
                let (xid, first) = (m.u32(), m.u8() == 1);
                self.set_xact(xid, 0);
                if first {
                    self.pa_allocate(xid);
                }
                self.stream = Some(xid);
                if self.pa.contains_key(&xid) {
                    self.pa_send(xid, d)?;
                    // the worker may go on (Locking Considerations atop
                    // applyparallelworker.c)
                    if !self.pa_serialized(xid) {
                        self.pa_stream_lock(xid, false)?;
                    }
                } else if first || !self.streams.contains_key(&xid) {
                    let s = self.spool_file()?;
                    self.streams.insert(xid, s);
                }
            }
            b'E' => {
                if let Some(xid) = self.stream.take() {
                    // held till the next block: the worker waits for it
                    self.pa_stream_lock(xid, true)?;
                    self.pa_send(xid, d)?;
                }
                self.reset_xact();
            }
            b'A' => {
                // apply_handle_stream_abort: a subtransaction's changes
                // (and its later siblings', nested in it) are cut off
                let (xid, sub) = (m.u32(), m.u32());
                self.set_xact(sub, 0);
                if self.pa.contains_key(&xid) {
                    if xid != sub && !self.pa_serialized(xid) {
                        // let the worker by, to wait again after the abort
                        self.pa_stream_lock(xid, false)?;
                        self.pa_stream_lock(xid, true)?;
                    }
                    self.pa_send(xid, d)?;
                    if xid == sub {
                        self.pa_finish(xid)?;
                    }
                    return Ok(());
                }
                if xid == sub {
                    self.streams.remove(&xid);
                } else if let Some(s) = self.streams.get_mut(&xid)
                    && let Some(i) = s.subxacts.iter().position(|x| x.0 == sub)
                {
                    let start = s.subxacts[i].1;
                    s.cut.retain(|c| c.0 < start);
                    s.cut.push((start, s.file.len()));
                    s.subxacts.truncate(i);
                }
                self.debug("finished processing the STREAM ABORT command", vec![]);
                self.reset_xact();
            }
            b'c' => {
                let (xid, _flags) = (m.u32(), m.u8());
                let (commit, end, ts) = (m.u64(), m.u64(), m.u64() as i64);
                self.set_xact(xid, commit);
                if self.pa.contains_key(&xid) {
                    self.pa_send(xid, d)?;
                    self.pa_finish(xid)?;
                    self.applied_to(end);
                    self.reset_xact();
                    return Ok(());
                }
                self.apply_spooled(xid, commit, end, ts)?;
                self.debug("finished processing the STREAM COMMIT command", vec![]);
                self.reset_xact();
            }
            b'b' => {
                // apply_handle_begin_prepare
                let (prepare_lsn, _end, _ts, xid) = (m.u64(), m.u64(), m.u64(), m.u32());
                self.set_xact(xid, prepare_lsn);
                self.maybe_skip(prepare_lsn);
                self.sql("BEGIN")?;
                self.in_xact = Some(prepare_lsn);
            }
            b'P' | b'p' => {
                // apply_handle_prepare / apply_handle_stream_prepare
                let (_flags, prepare_lsn, end) = (m.u8(), m.u64(), m.u64());
                let (ts, xid) = (m.u64() as i64, m.u32());
                if d[0] == b'p' {
                    self.set_xact(xid, prepare_lsn);
                }
                if d[0] == b'p' && self.pa.contains_key(&xid) {
                    self.pa_send(xid, d)?;
                    self.pa_finish(xid)?;
                    self.applied_to(end);
                    self.reset_xact();
                    return Ok(());
                }
                if d[0] == b'p' {
                    self.replay_spooled(xid, prepare_lsn)?;
                }
                self.prepare(xid, end, ts)?;
                // the empty transaction a skipped one leaves is prepared too
                self.stop_skipping();
                self.clear_skip_lsn(prepare_lsn)?;
                if d[0] == b'p' {
                    self.debug("finished processing the STREAM PREPARE command", vec![]);
                }
                self.reset_xact();
            }
            b'K' => {
                let (_flags, commit, end) = (m.u8(), m.u64(), m.u64());
                let (ts, xid) = (m.u64() as i64, m.u32());
                self.set_xact(xid, commit);
                self.finish_prepared(xid, true, end, ts)?;
                self.reset_xact();
            }
            b'r' => {
                let (_flags, _prepare_end, end) = (m.u8(), m.u64(), m.u64());
                let (_prepare_time, ts, xid) = (m.u64(), m.u64() as i64, m.u32());
                self.set_xact(xid, end);
                self.finish_prepared(xid, false, end, ts)?;
                self.reset_xact();
            }
            b'B' => {
                let (final_lsn, _ts, xid) = (m.u64(), m.u64(), m.u32());
                self.set_xact(xid, final_lsn);
                self.maybe_skip(final_lsn);
                self.sql("BEGIN")?;
                self.in_xact = Some(final_lsn);
            }
            b'C' => {
                let (_flags, commit, end, ts) = (m.u8(), m.u64(), m.u64(), m.u64() as i64);
                self.commit(commit, end, ts)?;
                self.reset_xact();
            }
            b'R' => {
                let relid = m.u32();
                let (mut nsp, mut name) = (m.cstr(), m.cstr());
                // INJECTION_POINT("logical-replication-relation-received"):
                // the module's logicalrep_relation_redirect renames the relation
                let c = self.shared.cluster();
                if let Some((f, d)) = c
                    .injection_points()
                    .callback("logical-replication-relation-received", 0)
                    && f == "logicalrep_relation_redirect"
                {
                    let t = String::from_utf8_lossy(&d).into_owned();
                    let Some((n, r)) = t.split_once('.') else {
                        return Err(errors::error!(
                            sqlstate::INTERNAL_ERROR,
                            "malformed target relation \"%s\"",
                            t
                        ));
                    };
                    (nsp, name) = (n.to_string(), r.to_string());
                }
                let replident = m.u8();
                let natts = m.u16();
                let cols = (0..natts)
                    .map(|_| {
                        let flags = m.u8();
                        let n = m.cstr();
                        let _ = (m.u32(), m.u32());
                        (n, flags & 1 != 0)
                    })
                    .collect::<Vec<_>>();
                let cat = self.catalog()?;
                let local = local_target(&cat, &nsp, &name);
                let types = col_types(&cat, local, &cols);
                self.rels.insert(
                    relid,
                    RemoteRel {
                        nsp,
                        name,
                        cols,
                        replident,
                        local,
                        types,
                    },
                );
            }
            b'I' => {
                let relid = m.u32();
                m.u8();
                let new = self.vals(relid, m.tuple())?;
                self.insert(relid, &new)?;
            }
            b'U' => {
                let relid = m.u32();
                let mut kind = m.u8();
                let mut old = None;
                if matches!(kind, b'K' | b'O') {
                    old = Some(self.vals(relid, m.tuple())?);
                    kind = m.u8();
                }
                let _ = kind;
                let new = self.vals(relid, m.tuple())?;
                self.update(relid, old.as_deref(), &new)?;
            }
            b'D' => {
                let relid = m.u32();
                m.u8();
                let old = self.vals(relid, m.tuple())?;
                self.delete(relid, &old)?;
            }
            b'T' => {
                let n = m.u32();
                let flags = m.u8();
                let ids: Vec<u32> = (0..n).map(|_| m.u32()).collect();
                self.truncate(&ids, flags & 2 != 0)?;
            }
            // Origin, Type, Message
            _ => {}
        }
        Ok(())
    }

    /// Who a change to `r` runs as: its owner, unless the subscription
    /// runs as its own owner (`run_as_owner`).
    fn run_as(&self, r: &RemoteRel) -> Option<Oid> {
        let cat = self.seen.as_ref()?;
        (!self.sub.subrunasowner)
            .then(|| r.local.and_then(|l| cat.rel(l.0)).map(|c| c.relowner))
            .flatten()
    }

    /// `slot_store_data`: a tuple's values as text, binary ones through
    /// the local column type's receive function (none while skipping).
    fn vals(&mut self, relid: u32, t: Vec<Raw>) -> R<Vec<Val>> {
        let types = (self.rels.get(&relid)).map_or(Vec::new(), |r| r.types.clone());
        let mut out = Vec::with_capacity(t.len());
        for (i, v) in t.into_iter().enumerate() {
            out.push(match v {
                Some(Some((b, true))) => {
                    let typ = types.get(i).copied().unwrap_or(0);
                    if typ == 0 || self.skip != 0 {
                        Some(None)
                    } else {
                        let col = i as i32 + 1;
                        let f = |ctx: &query::QueryCtx| query::binary_to_text(ctx, typ, &b, col);
                        Some(Some(self.sess.with_query_ctx(f)?))
                    }
                }
                Some(Some((b, false))) => Some(Some(String::from_utf8_lossy(&b).into_owned())),
                Some(None) => Some(None),
                None => None,
            });
        }
        Ok(out)
    }

    /// The relation a change is for, if it is applied (`None`: skip).
    fn target(&self, relid: u32) -> R<Option<&RemoteRel>> {
        let Some(r) = self.rels.get(&relid) else {
            return Err(errors::error!(
                sqlstate::PROTOCOL_VIOLATION,
                "no relation map entry for remote relation ID %u",
                relid
            ));
        };
        let Some((local, _)) = r.local else {
            return Err(errors::error!(
                sqlstate::UNDEFINED_TABLE,
                "logical replication target relation \"%s.%s\" does not exist",
                r.nsp.as_str(),
                r.name.as_str()
            ));
        };
        check_target_rel(&*self.catalog()?, local, &r.nsp, &r.name)?;
        if self.skip != 0 || !self.should_apply(local)? {
            return Ok(None);
        }
        let cat = self.catalog()?;
        check_cols(
            &cat,
            local,
            &r.nsp,
            &r.name,
            r.cols.iter().map(|c| c.0.as_str()),
        )?;
        check_rls(&cat, local, self.run_as(r).unwrap_or(self.sub.subowner))?;
        self.scans.choose(&cat, r, local);
        Ok(Some(r))
    }

    fn insert(&mut self, relid: u32, new: &[Val]) -> R<()> {
        let Some(r) = self.target(relid)? else {
            return Ok(());
        };
        let (mut cols, mut ps) = (Vec::new(), Params::new());
        for (((n, _), v), &t) in r.cols.iter().zip(new).zip(&r.types) {
            if let Some(v) = v {
                cols.push(quote_ident(n));
                ps.push((t, v.clone()));
            }
        }
        let sql = if cols.is_empty() {
            format!("INSERT INTO {} DEFAULT VALUES", qualified(&r.nsp, &r.name))
        } else {
            let vals: Vec<String> = (1..=ps.len()).map(|i| format!("${i}")).collect();
            format!(
                "INSERT INTO {} ({}) OVERRIDING SYSTEM VALUE VALUES ({})",
                qualified(&r.nsp, &r.name),
                cols.join(", "),
                vals.join(", ")
            )
        };
        let owner = self.run_as(r);
        let (local, remote) = (r.local, r.clone());
        self.ectx.rel = Some((r.nsp.clone(), r.name.clone()));
        match self.exec(sql, ps, owner) {
            // CheckAndReportConflict, once the insert failed
            Err(e) if e.code == sqlstate::UNIQUE_VIOLATION => {
                let local = local.map_or(0, |l| l.0);
                return Err(self
                    .unique_conflict(local, &remote, new, None)?
                    .unwrap_or(e));
            }
            r => r?,
        };
        self.ectx.rel = None;
        Ok(())
    }

    /// `CT_INSERT_EXISTS` / `CT_UPDATE_EXISTS` (the update of the row found
    /// by `search`) / `CT_MULTIPLE_UNIQUE_CONFLICTS`: the local rows the
    /// remote row `new` collides with in `local`'s unique indexes, looked
    /// up after the failed change's transaction is rolled back.
    fn unique_conflict(
        &mut self,
        local: Oid,
        r: &RemoteRel,
        new: &[Val],
        search: Option<&[Val]>,
    ) -> R<Option<PgError>> {
        self.sql("ROLLBACK")?;
        let cat = self.catalog()?;
        let Some(rel) = cat.rel(local) else {
            return Ok(None);
        };
        let nsp = cat
            .namespace(rel.relnamespace)
            .map_or(String::new(), |n| n.nspname.clone());
        let (relname, kind) = (rel.relname.clone(), rel.relkind);
        let q = qualified(&nsp, &relname);
        let cols: Vec<(String, i16)> = (cat.columns(local).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| (a.attname.clone(), a.attnum))
            .collect();
        let track = self.sess.guc.bool("track_commit_timestamp");
        let mut found = Vec::new();
        let idxs: Vec<catalog::PgIndex> = (cat.indexes_of(local))
            .filter(|i| {
                i.indisunique && i.indimmediate && i.indexprs.is_none() && i.indpred.is_none()
            })
            .cloned()
            .collect();
        for idx in idxs {
            let keys = &idx.indkey[..(idx.indnkeyatts as usize).min(idx.indkey.len())];
            let (mut conds, mut ps, mut key_pos) = (Vec::new(), Params::new(), Vec::new());
            for &k in keys {
                let Some(a) = cat.attribute(local, k) else {
                    break;
                };
                let v = (r.cols.iter().position(|c| c.0 == a.attname))
                    .and_then(|i| new.get(i).cloned().flatten());
                match v {
                    Some(Some(v)) => {
                        ps.push((a.atttypid, Some(v)));
                        conds.push(format!("t.{} = ${}", quote_ident(&a.attname), ps.len()));
                    }
                    Some(None) if idx.indnullsnotdistinct => {
                        conds.push(format!("t.{} IS NULL", quote_ident(&a.attname)));
                    }
                    _ => break,
                }
                key_pos.push(cols.iter().position(|c| c.1 == k).unwrap_or(0));
            }
            if conds.len() != keys.len() {
                continue;
            }
            // not the row being updated
            if let Some(t) = search {
                conds.push(format!("NOT ({})", key_cond(r, t, &mut ps)));
            }
            let list: Vec<String> = cols
                .iter()
                .map(|c| format!("t.{}", quote_ident(&c.0)))
                .collect();
            let only = if kind == b'p' { "" } else { "ONLY " };
            let sql = if track {
                format!(
                    "SELECT t.xmin, c.timestamp, c.roident, (SELECT o.roname FROM pg_catalog.pg_replication_origin o WHERE o.roident = c.roident), t.tableoid, {} FROM {only}{q} t, pg_catalog.pg_xact_commit_timestamp_origin(t.xmin) c WHERE {} LIMIT 1",
                    list.join(", "),
                    conds.join(" AND ")
                )
            } else {
                format!(
                    "SELECT t.xmin, NULL, NULL, NULL, t.tableoid, {} FROM {only}{q} t WHERE {} LIMIT 1",
                    list.join(", "),
                    conds.join(" AND ")
                )
            };
            let mut rows = Rows::new();
            self.sql("BEGIN")?;
            let got = self.exec_rows(sql, ps, None, Some(&mut rows));
            self.sql("ROLLBACK")?;
            got?;
            if let Some(row) = rows.pop() {
                // a partitioned table's conflict is its leaf's, in the
                // leaf's index (attached to `idx`)
                let leaf: Oid = row[4]
                    .as_deref()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(local);
                let index = (cat.indexes_of(leaf))
                    .find(|li| {
                        li.indexrelid == idx.indexrelid
                            || cat
                                .partition_ancestors(li.indexrelid)
                                .contains(&idx.indexrelid)
                    })
                    .map_or(idx.indexrelid, |li| li.indexrelid);
                let iname = cat.rel(index).map_or(String::new(), |c| c.relname.clone());
                found.push((iname, keys.to_vec(), key_pos, row, leaf));
            }
        }
        let Some(&(.., leaf)) = found.first() else {
            return Ok(None);
        };
        let (nsp, relname) = match cat.rel(leaf) {
            Some(c) => (
                cat.namespace(c.relnamespace)
                    .map_or(nsp, |n| n.nspname.clone()),
                c.relname.clone(),
            ),
            None => (nsp, relname),
        };
        let mut change = render(
            "remote row %s",
            args![slot_desc(
                new.iter().filter_map(|v| v.as_ref()).map(|v| v.as_deref())
            )],
        );
        if let Some(t) = search {
            change = format!("{change}, {}", search_desc(&cat, r, t));
        }
        let mut detail = render("Could not apply remote change: %s.\n", args![change]);
        for (n, (iname, keys, key_pos, row, _)) in found.iter().enumerate() {
            if n > 0 {
                detail.push('\n');
            }
            let vals = &row[5..];
            let knames: Vec<String> = (keys.iter())
                .filter_map(|&k| cat.attribute(local, k).map(|a| quote_ident(&a.attname)))
                .collect();
            let kvals: Vec<String> = (key_pos.iter())
                .map(|&i| {
                    vals.get(i)
                        .cloned()
                        .flatten()
                        .unwrap_or_else(|| "null".into())
                })
                .collect();
            let key = render(
                "key %s",
                args![format!("({})=({})", knames.join(", "), kvals.join(", "))],
            );
            let lrow = render(
                "local row %s",
                args![slot_desc(vals.iter().map(|v| v.as_deref()))],
            );
            let tuple = format!("{key}, {lrow}");
            let xmin: u32 = row[0].as_deref().and_then(|x| x.parse().ok()).unwrap_or(0);
            let origin: u32 = row[2].as_deref().and_then(|x| x.parse().ok()).unwrap_or(0);
            detail.push_str(&match (&row[1], origin, &row[3]) {
                (None, ..) => render(
                    "Key already exists in unique index \"%s\", modified in transaction %u: %s.",
                    args![iname.as_str(), xmin, tuple],
                ),
                (Some(ts), 0, _) => render(
                    "Key already exists in unique index \"%s\", modified locally in transaction %u at %s: %s.",
                    args![iname.as_str(), xmin, ts.as_str(), tuple],
                ),
                (Some(ts), _, Some(o)) => render(
                    "Key already exists in unique index \"%s\", modified by origin \"%s\" in transaction %u at %s: %s.",
                    args![iname.as_str(), o.as_str(), xmin, ts.as_str(), tuple],
                ),
                (Some(ts), _, None) => render(
                    "Key already exists in unique index \"%s\", modified by a non-existent origin in transaction %u at %s: %s.",
                    args![iname.as_str(), xmin, ts.as_str(), tuple],
                ),
            });
        }
        let kind = match (found.len(), search) {
            (2.., _) => "multiple_unique_conflicts",
            (_, None) => "insert_exists",
            (_, Some(_)) => "update_exists",
        };
        self.count_conflict(kind);
        Ok(Some(
            PgError::new(
                errors::Severity::Error,
                sqlstate::UNIQUE_VIOLATION,
                "conflict detected on relation \"%s.%s\": conflict=%s",
                args![nsp, relname, kind],
            )
            .detail("%s", args![detail]),
        ))
    }

    fn update(&mut self, relid: u32, old: Option<&[Val]>, new: &[Val]) -> R<()> {
        let Some(r) = self.target(relid)?.cloned() else {
            return Ok(());
        };
        let r = &r;
        let mut ps = Params::new();
        let mut sets = Vec::new();
        for (((n, _), v), &t) in r.cols.iter().zip(new).zip(&r.types) {
            if let Some(v) = v {
                ps.push((t, v.clone()));
                sets.push(format!("{} = ${}", quote_ident(n), ps.len()));
            }
        }
        let search = old.unwrap_or(new);
        let cond = key_cond(r, search, &mut ps);
        let target = format!("{}{}", only(r), qualified(&r.nsp, &r.name));
        let sql = format!("UPDATE {target} SET {} WHERE {cond}", sets.join(", "));
        let owner = self.run_as(r);
        self.ectx.rel = Some((r.nsp.clone(), r.name.clone()));
        let track = self.sess.guc.bool("track_commit_timestamp");
        let mut view = None;
        if track {
            let (v, s, u) = view.insert(self.leaf(r, search, new));
            let at = format!("{}{}", only(v), qualified(&v.nsp, &v.name));
            if let Some((what, row)) = self.origin_differs(v, &at, &cond, &ps, owner)? {
                let ident = search_desc(&*self.catalog()?, v, s);
                let remote = render("remote row %s", args![row_desc(u)]);
                let tuple = format!("{}, {remote}, {ident}", render("local row %s", args![row]));
                let detail = match what {
                    Modified::Locally(xmin, ts) => render(
                        "Updating the row that was modified locally in transaction %u at %s: %s.",
                        args![xmin, ts, tuple],
                    ),
                    Modified::By(o, xmin, ts) => render(
                        "Updating the row that was modified by a different origin \"%s\" in transaction %u at %s: %s.",
                        args![o, xmin, ts, tuple],
                    ),
                    Modified::Gone(xmin, ts) => render(
                        "Updating the row that was modified by a non-existent origin in transaction %u at %s: %s.",
                        args![xmin, ts, tuple],
                    ),
                };
                self.conflict(v, "update_origin_differs", detail);
            }
        }
        let n = match self.exec(sql, ps, owner) {
            Err(e) if e.code == sqlstate::UNIQUE_VIOLATION => {
                let local = r.local.map_or(0, |l| l.0);
                return Err(self
                    .unique_conflict(local, r, new, Some(search))?
                    .unwrap_or(e));
            }
            n => n?,
        };
        if n == 0 {
            let (v, s, u) = match view {
                Some(v) => v,
                None => self.leaf(r, search, new),
            };
            let ident = search_desc(&*self.catalog()?, &v, &s);
            let remote = render("remote row %s", args![row_desc(&u)]);
            let tuple = format!("{remote}, {ident}");
            match self.find_deleted(&v, &s, owner)? {
                Some(deleted) => {
                    let mut detail =
                        render("Could not find the row to be updated: %s.\n", args![tuple]);
                    detail.push_str(&deleted);
                    self.conflict(&v, "update_deleted", detail);
                }
                None => {
                    let detail = render("Could not find the row to be updated: %s.", args![tuple]);
                    self.conflict(&v, "update_missing", detail);
                }
            }
        }
        self.ectx.rel = None;
        Ok(())
    }

    fn delete(&mut self, relid: u32, old: &[Val]) -> R<()> {
        let Some(r) = self.target(relid)?.cloned() else {
            return Ok(());
        };
        let r = &r;
        let mut ps = Params::new();
        let cond = key_cond(r, old, &mut ps);
        let target = format!("{}{}", only(r), qualified(&r.nsp, &r.name));
        let sql = format!("DELETE FROM {target} WHERE {cond}");
        let owner = self.run_as(r);
        self.ectx.rel = Some((r.nsp.clone(), r.name.clone()));
        let track = self.sess.guc.bool("track_commit_timestamp");
        let mut view = None;
        if track {
            let (v, s, _) = view.insert(self.leaf(r, old, old));
            let at = format!("{}{}", only(v), qualified(&v.nsp, &v.name));
            if let Some((what, row)) = self.origin_differs(v, &at, &cond, &ps, owner)? {
                let ident = search_desc(&*self.catalog()?, v, s);
                let tuple = format!("{}, {ident}", render("local row %s", args![row]));
                let detail = match what {
                    Modified::Locally(xmin, ts) => render(
                        "Deleting the row that was modified locally in transaction %u at %s: %s.",
                        args![xmin, ts, tuple],
                    ),
                    Modified::By(o, xmin, ts) => render(
                        "Deleting the row that was modified by a different origin \"%s\" in transaction %u at %s: %s.",
                        args![o, xmin, ts, tuple],
                    ),
                    Modified::Gone(xmin, ts) => render(
                        "Deleting the row that was modified by a non-existent origin in transaction %u at %s: %s.",
                        args![xmin, ts, tuple],
                    ),
                };
                self.conflict(v, "delete_origin_differs", detail);
            }
        }
        if self.exec(sql, ps, owner)? == 0 {
            let (v, s, _) = match view {
                Some(v) => v,
                None => self.leaf(r, old, old),
            };
            let ident = search_desc(&*self.catalog()?, &v, &s);
            let detail = render("Could not find the row to be deleted: %s.", args![ident]);
            self.conflict(&v, "delete_missing", detail);
        }
        self.ectx.rel = None;
        Ok(())
    }

    /// The relation a conflict of the change searching `t` (new row `u`)
    /// is reported on, and `t`, `u` in its columns: for a partitioned
    /// target the leaf the search row routes to (worker.c
    /// apply_handle_tuple_routing's ExecFindPartition), else `r` itself.
    fn leaf(&mut self, r: &RemoteRel, t: &[Val], u: &[Val]) -> (RemoteRel, Vec<Val>, Vec<Val>) {
        let same = || (r.clone(), t.to_vec(), u.to_vec());
        let Some((root, b'p')) = r.local else {
            return same();
        };
        let row: Vec<(&str, &str)> = (r.cols.iter().zip(t))
            .filter_map(|((n, _), v)| Some((n.as_str(), v.as_ref()?.as_deref()?)))
            .collect();
        let leaf = self
            .sess
            .with_query_ctx(|ctx| query::find_partition(ctx, root, &row));
        let (Ok(leaf), Ok(cat)) = (leaf, self.catalog()) else {
            return same();
        };
        let Some(c) = cat.rel(leaf) else {
            return same();
        };
        let cols: Vec<_> = cat
            .columns(leaf)
            .iter()
            .filter(|a| !a.attisdropped)
            .collect();
        let pick = |vals: &[Val]| -> Vec<Val> {
            (cols.iter())
                .map(|a| match r.cols.iter().position(|c| c.0 == a.attname) {
                    Some(i) => vals.get(i).cloned().unwrap_or(Some(None)),
                    None => Some(None),
                })
                .collect()
        };
        let key = |n: &str| r.cols.iter().any(|c| c.1 && c.0 == n);
        let v = RemoteRel {
            nsp: (cat.namespace(c.relnamespace)).map_or(String::new(), |n| n.nspname.clone()),
            name: c.relname.clone(),
            cols: cols
                .iter()
                .map(|a| (a.attname.clone(), key(&a.attname)))
                .collect(),
            replident: r.replident,
            local: Some((leaf, c.relkind)),
            types: cols.iter().map(|a| a.atttypid).collect(),
        };
        (v, pick(t), pick(u))
    }

    /// `GetTupleTransactionInfo` of the local row an update or delete finds
    /// (`FindReplTupleInLocalRel`), when its last change came from another
    /// origin than this subscription's: who changed it, and the row.
    // ponytail: a SELECT before the change, only with track_commit_timestamp
    fn origin_differs(
        &mut self,
        r: &RemoteRel,
        target: &str,
        cond: &str,
        ps: &Params,
        owner: Option<Oid>,
    ) -> R<Option<(Modified, String)>> {
        if !self.sess.guc.bool("track_commit_timestamp") {
            return Ok(None);
        }
        let Some((local, _)) = r.local else {
            return Ok(None);
        };
        let cat = self.catalog()?;
        let cols: Vec<String> = (cat.columns(local).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| quote_ident(&a.attname))
            .collect();
        let sql = format!(
            "SELECT xmin, (pg_catalog.pg_xact_commit_timestamp_origin(xmin)).timestamp, (pg_catalog.pg_xact_commit_timestamp_origin(xmin)).roident, {} FROM {target} WHERE {cond} LIMIT 1",
            cols.join(", ")
        );
        let mut rows = Rows::new();
        self.exec_rows(sql, ps.clone(), owner, Some(&mut rows))?;
        let Some(row) = rows.pop() else {
            return Ok(None);
        };
        let num = |i: usize| -> u32 { row[i].as_deref().and_then(|v| v.parse().ok()).unwrap_or(0) };
        let (xmin, origin) = (num(0), num(2));
        let Some(ts) = row[1].clone() else {
            return Ok(None);
        };
        if origin == self.origin as u32 {
            return Ok(None);
        }
        let what = if origin == 0 {
            Modified::Locally(xmin, ts)
        } else {
            let names = cat.replication_origins(self.sess.xact.tx()?)?;
            match names.into_iter().find(|o| o.0 == origin) {
                Some((_, n)) => Modified::By(n, xmin, ts),
                None => Modified::Gone(xmin, ts),
            }
        };
        Ok(Some((
            what,
            slot_desc(row[3..].iter().map(|v| v.as_deref())),
        )))
    }

    /// `FindDeletedTupleInLocalRel`: whether the row the update searched
    /// (`s`, in `r`'s columns) was deleted recently (since the leader apply
    /// worker's `oldest_nonremovable_xid`) by a transaction of another
    /// origin than this subscription's, and the DETAIL line saying who.
    // ponytail: always a sequential scan (stock uses the RI index when it
    // predates oldest_nonremovable_xid); candidates are compared in SQL
    fn find_deleted(&mut self, r: &RemoteRel, s: &[Val], owner: Option<Oid>) -> R<Option<String>> {
        if !self.sub.subretaindeadtuples || !self.sess.guc.bool("track_commit_timestamp") {
            return Ok(None);
        }
        let Some((local, _)) = r.local else {
            return Ok(None);
        };
        let oldest = if self.kind == Kind::Apply && !self.parallel {
            self.nonremovable
        } else {
            let ws = self.shared.cluster().repworkers.list();
            let leader = ws.iter().find(|w| {
                w.subid == self.sub.oid && w.relid == 0 && !w.seqsync && w.leader_pid == 0
            });
            match leader {
                Some(w) => w.oldest_nonremovable_xid,
                None => {
                    return Err(errors::error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "could not detect conflict as the leader apply worker has exited"
                    ));
                }
            }
        };
        if oldest == 0 {
            return Ok(None);
        }
        let found = self
            .sess
            .with_query_ctx(|ctx| query::recently_deleted(ctx, local, oldest))?;
        let mut ps = Params::new();
        let cond = match_cond(r, s, &mut ps);
        let cat = self.catalog()?;
        let cols: Vec<_> = (cat.columns(local).iter())
            .filter(|a| !a.attisdropped)
            .map(|a| (quote_ident(&a.attname), a.atttypid))
            .collect();
        if cols.is_empty() {
            return Ok(None);
        }
        let names: Vec<&str> = cols.iter().map(|c| c.0.as_str()).collect();
        let vals: Vec<String> = (0..cols.len())
            .map(|i| format!("${}", ps.len() + 1 + i))
            .collect();
        let sql = format!(
            "SELECT 1 FROM (VALUES ({})) t({}) WHERE {cond}",
            vals.join(", "),
            names.join(", ")
        );
        for d in found {
            let mut p = ps.clone();
            p.extend(cols.iter().map(|c| c.1).zip(d.row));
            let mut rows = Rows::new();
            self.exec_rows(sql.clone(), p, owner, Some(&mut rows))?;
            if rows.is_empty() {
                continue;
            }
            // the newest matching deletion decides
            if d.origin == self.origin {
                return Ok(None);
            }
            return Ok(Some(if d.origin == 0 {
                render(
                    "The row to be updated was deleted locally in transaction %u at %s.",
                    args![d.xmax, d.ts],
                )
            } else {
                let names = cat.replication_origins(self.sess.xact.tx()?)?;
                match names.into_iter().find(|o| o.0 == u32::from(d.origin)) {
                    Some((_, n)) => render(
                        "The row to be updated was deleted by a different origin \"%s\" in transaction %u at %s.",
                        args![n, d.xmax, d.ts],
                    ),
                    None => render(
                        "The row to be updated was deleted by a non-existent origin in transaction %u at %s.",
                        args![d.xmax, d.ts],
                    ),
                }
            }));
        }
        Ok(None)
    }

    /// `ReportApplyConflict` at LOG.
    fn conflict(&self, r: &RemoteRel, kind: &str, detail: String) {
        self.count_conflict(kind);
        let (nsp, name) = (r.nsp.as_str(), r.name.as_str());
        let e = PgError::new(
            errors::Severity::Log,
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "conflict detected on relation \"%s.%s\": conflict=%s",
            args![nsp, name, kind],
        )
        .detail("%s", args![detail]);
        self.sess.log.log(&e);
    }

    /// `pgstat_report_subscription_conflict`.
    fn count_conflict(&self, kind: &str) {
        if let Some(i) = query::pgstat::CONFLICT_TYPES
            .iter()
            .position(|k| *k == kind)
        {
            self.shared.stats.count_sub(self.sub.oid, 3 + i);
        }
    }

    fn truncate(&mut self, ids: &[u32], restart: bool) -> R<()> {
        let mut names = Vec::new();
        for id in ids {
            if let Some(r) = self.target(*id)? {
                names.push(format!("{}{}", only(r), qualified(&r.nsp, &r.name)));
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        let mut sql = format!("TRUNCATE {}", names.join(", "));
        if restart {
            sql.push_str(" RESTART IDENTITY");
        }
        self.sql(&sql).map(drop)
    }
}

/// `RetainDeadTuplesPhase` (worker.c): how the apply worker of a
/// subscription with `retain_dead_tuples` moves its
/// `oldest_nonremovable_xid` on. Take the oldest transaction running here
/// as candidate, ask the publisher for its status (WAL inserted so far,
/// oldest transaction in its commit critical section), ask again until
/// the transactions committing at the first answer are done, wait until
/// everything up to that WAL position is applied and flushed here, then
/// publish the candidate (the launcher moves the slot's xmin). When that
/// takes longer than `max_retention_duration`, retention stops (the xid
/// becomes 0) until a round is quick enough again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RdtPhase {
    #[default]
    GetCandidateXid,
    RequestPublisherStatus,
    WaitForPublisherStatus,
    WaitForLocalFlush,
    StopConflictInfoRetention,
    ResumeConflictInfoRetention,
}

/// `RetainDeadTuplesData`; xids from the publisher are full (epoch) ones,
/// times in µs, intervals in ms.
#[derive(Default)]
struct Rdt {
    phase: RdtPhase,
    remote_lsn: u64,
    remote_oldestxid: u64,
    remote_nextxid: u64,
    reply_time: i64,
    remote_wait_for: u64,
    candidate_xid: u32,
    table_sync_wait_time: i64,
    candidate_xid_time: i64,
    xid_advance_interval: i64,
}

impl Rdt {
    /// `reset_retention_data_fields`: all but the timing of the next round.
    fn reset(&mut self) {
        *self = Rdt {
            candidate_xid_time: self.candidate_xid_time,
            xid_advance_interval: self.xid_advance_interval,
            ..Rdt::default()
        };
    }
}

/// `MIN_XID_ADVANCE_INTERVAL`, `MAX_XID_ADVANCE_INTERVAL` (ms).
const MIN_XID_ADVANCE_INTERVAL: i64 = 100;
const MAX_XID_ADVANCE_INTERVAL: i64 = 180_000;

impl Apply<'_> {
    /// `maybe_advance_nonremovable_xid` (with `process_rdt_phase_transition`)
    /// in the leader apply worker; `status`: a publisher status message just
    /// came, `flushed`: how far the remote WAL is applied and flushed here.
    /// `Some`: the worker restarts (retention resumed).
    // matches src/backend/replication/logical/worker.c maybe_advance_nonremovable_xid
    fn maybe_advance_nonremovable_xid(
        &mut self,
        conn: &mut pgclient::Conn,
        mut status: bool,
        flushed: u64,
    ) -> R<Option<Stop>> {
        if self.kind != Kind::Apply || self.parallel || !self.sub.subretaindeadtuples {
            return Ok(None);
        }
        loop {
            let now = query::pgstat::now();
            let r = &mut self.rdt;
            match r.phase {
                RdtPhase::GetCandidateXid => {
                    // at most once per xid_advance_interval
                    if now - r.candidate_xid_time < r.xid_advance_interval * 1000 {
                        return Ok(None);
                    }
                    r.candidate_xid_time = now;
                    // only dead rows of our database matter
                    let c = self.shared.cluster();
                    let oldest = c.oldest_active_xid(Some(self.db), false);
                    let found = oldest != self.nonremovable;
                    self.adjust_xid_advance_interval(found);
                    if !found {
                        return Ok(None);
                    }
                    self.rdt.candidate_xid = oldest;
                    self.rdt.phase = RdtPhase::RequestPublisherStatus;
                }
                RdtPhase::RequestPublisherStatus => {
                    r.phase = RdtPhase::WaitForPublisherStatus;
                    let mut m = vec![b'p'];
                    m.extend(now.to_be_bytes());
                    self.debug_at(
                        errors::Severity::Debug2,
                        "sending publisher status request message",
                        vec![],
                    );
                    if !conn.put_copy_data(&m) {
                        return Err(conn_lost(conn));
                    }
                    return Ok(None);
                }
                RdtPhase::WaitForPublisherStatus => {
                    if !std::mem::take(&mut status) {
                        return Ok(None);
                    }
                    if self.should_stop_conflict_info_retention(now) {
                        self.rdt.phase = RdtPhase::StopConflictInfoRetention;
                        continue;
                    }
                    let r = &mut self.rdt;
                    if r.remote_wait_for == 0 {
                        r.remote_wait_for = r.remote_nextxid;
                    }
                    // the transactions committing at the first answer are
                    // done: what they wrote is before the next answer's LSN
                    r.phase = if r.remote_wait_for <= r.remote_oldestxid {
                        RdtPhase::WaitForLocalFlush
                    } else {
                        RdtPhase::RequestPublisherStatus
                    };
                }
                RdtPhase::WaitForLocalFlush => {
                    if r.reply_time <= r.candidate_xid_time {
                        return Err(errors::error!(
                            sqlstate::INTERNAL_ERROR,
                            "oldest_nonremovable_xid transaction ID could be advanced prematurely"
                        )
                        .detail(
                            "The clock on the publisher is behind that of the subscriber.",
                            vec![],
                        ));
                    }
                    // not while tables sync: their workers apply too
                    if !self.states.is_empty() && !self.all_ready() {
                        let r = &mut self.rdt;
                        r.table_sync_wait_time = (now - r.candidate_xid_time) / 1000;
                        return Ok(None);
                    }
                    if self.should_stop_conflict_info_retention(now) {
                        self.rdt.phase = RdtPhase::StopConflictInfoRetention;
                        continue;
                    }
                    let r = &mut self.rdt;
                    if flushed < r.remote_lsn {
                        return Ok(None);
                    }
                    // quick enough: retention stopped before may resume
                    if !self.sub.subretentionactive {
                        r.phase = RdtPhase::ResumeConflictInfoRetention;
                        continue;
                    }
                    let (lsn, x) = (r.remote_lsn, r.candidate_xid);
                    self.set_nonremovable(x);
                    self.debug_at(
                        errors::Severity::Debug2,
                        "confirmed flush up to remote lsn %X/%08X: new oldest_nonremovable_xid %u",
                        args![(lsn >> 32) as u32, lsn as u32, x],
                    );
                    self.rdt.reset();
                }
                RdtPhase::StopConflictInfoRetention => {
                    if self.sub.subretentionactive {
                        if !self.update_retention_status(false)? {
                            return Ok(None);
                        }
                        self.set_nonremovable(0);
                        let name = self.sub.subname.clone();
                        self.sess.log.log(
                            &PgError::new(
                                errors::Severity::Log,
                                sqlstate::SUCCESSFUL_COMPLETION,
                                "logical replication worker for subscription \"%s\" has stopped retaining the information for detecting conflicts",
                                args![name.as_str()],
                            )
                            .detail(
                                "Retention is stopped because the apply process has not caught up with the publisher within the configured max_retention_duration.",
                                vec![],
                            ),
                        );
                    }
                    self.rdt.reset();
                    return Ok(None);
                }
                RdtPhase::ResumeConflictInfoRetention => {
                    if !self.update_retention_status(true)? {
                        return Ok(None);
                    }
                    let name = self.sub.subname.clone();
                    self.sess.log.log(
                        &PgError::new(
                            errors::Severity::Log,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "logical replication worker for subscription \"%s\" will resume retaining the information for detecting conflicts",
                            args![name.as_str()],
                        )
                        .detail(
                            if self.sub.submaxretention != 0 {
                                "Retention is re-enabled because the apply process has caught up with the publisher within the configured max_retention_duration."
                            } else {
                                "Retention is re-enabled because max_retention_duration has been set to unlimited."
                            },
                            vec![],
                        ),
                    );
                    // the launcher sets oldest_nonremovable_xid at the start
                    return Ok(Some(Stop::Restart));
                }
            }
        }
    }

    /// Publish `oldest_nonremovable_xid` and wake the launcher.
    fn set_nonremovable(&mut self, x: u32) {
        self.nonremovable = x;
        let c = self.shared.cluster();
        c.repworkers
            .update(self.pid, |w| w.oldest_nonremovable_xid = x);
        c.repworkers.wake_launcher();
    }

    /// `should_stop_conflict_info_retention`: this round took longer than
    /// `max_retention_duration` (time waiting for table syncs left out).
    fn should_stop_conflict_info_retention(&self, now: i64) -> bool {
        let max = self.sub.submaxretention as i64;
        max != 0
            && now - self.rdt.candidate_xid_time >= (max + self.rdt.table_sync_wait_time) * 1000
    }

    /// `update_retention_status`: `subretentionactive` in a transaction of
    /// its own, not while one is open (it could roll back).
    fn update_retention_status(&mut self, active: bool) -> R<bool> {
        if self.in_xact.is_some() || self.sess.xact.in_block() {
            return Ok(false);
        }
        let subid = self.sub.oid;
        self.with_xact(|cat, x| {
            let n = cat.sub_update(x, subid, |e| e.bool("subretentionactive", active))?;
            Ok(((), Some(n)))
        })?;
        self.shared.cluster().repworkers.wake_launcher();
        self.sub.subretentionactive = active;
        Ok(true)
    }

    /// `adjust_xid_advance_interval`: doubled while nothing new happens or
    /// retention is stopped, else the minimum; within max_retention_duration.
    fn adjust_xid_advance_interval(&mut self, new_xid_found: bool) {
        let active = self.sub.subretentionactive;
        let status_interval = self.sess.guc.int("wal_receiver_status_interval") as i64;
        let r = &mut self.rdt;
        r.xid_advance_interval = if r.xid_advance_interval != 0 && !new_xid_found {
            let max = if status_interval != 0 {
                status_interval * 1000
            } else {
                MAX_XID_ADVANCE_INTERVAL
            };
            (r.xid_advance_interval * 2).min(max)
        } else if r.xid_advance_interval != 0 && !active {
            (r.xid_advance_interval * 2).min(MAX_XID_ADVANCE_INTERVAL)
        } else {
            MIN_XID_ADVANCE_INTERVAL
        };
        let max = self.sub.submaxretention as i64;
        if active && max > 0 {
            r.xid_advance_interval = r.xid_advance_interval.min(max);
        }
    }
}

/// `LogicalRepSequenceInfo`: a sequence to synchronize; `found` once
/// the publisher returned it.
struct SeqInfo {
    relid: Oid,
    nsp: String,
    name: String,
    found: bool,
}

/// `CopySeqResult`.
enum CopySeq {
    Done,
    Mismatch,
    SubPerm,
    PubPerm,
    Skipped,
    NotSubscribed,
}

/// `SUBREL_STATE_SYNCWAIT` / `_CATCHUP`: tablesync states only in the
/// workers' shared entries.
const SYNCWAIT: u8 = b'w';
const CATCHUP: u8 = b'c';

/// `LOGICALREP_TWOPHASE_STATE_PENDING` / `_ENABLED`.
const TWOPHASE_PENDING: u8 = b'p';
const TWOPHASE_ENABLED: u8 = b'e';

/// `TwoPhaseTransactionGid`.
fn twophase_gid(subid: Oid, xid: u32) -> String {
    format!("pg_gid_{subid}_{xid}")
}

fn conn_lost(c: &pgclient::Conn) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::CONNECTION_FAILURE,
        "could not receive data from WAL stream: %s",
        args![c.error_message().trim_end().to_string()],
    )
}

fn parse_lsn(s: &str) -> u64 {
    let (hi, lo) = s.split_once('/').unwrap_or(("0", "0"));
    (u64::from_str_radix(hi, 16).unwrap_or(0) << 32) | u64::from_str_radix(lo, 16).unwrap_or(0)
}

/// `logicalrep_rel_open`'s lookup of the local table.
fn local_target(cat: &CatalogSnapshot, nsp: &str, name: &str) -> Option<(Oid, u8)> {
    let n = cat.namespace_by_name(nsp)?;
    let r = cat.rel_by_name(name, n.oid)?;
    Some((r.oid, r.relkind))
}

// matches src/backend/executor/execReplication.c CheckSubscriptionTargetRel
// (the relkind match with the remote one is checked elsewhere)
fn check_target_rel(cat: &CatalogSnapshot, relid: Oid, nsp: &str, name: &str) -> R<()> {
    let Some(rel) = cat.rel(relid) else {
        return Ok(());
    };
    let detail = match rel.relkind {
        b'r' | b'p' | b'S' if relid >= 12000 && rel.relpersistence != b't' => return Ok(()),
        b'r' | b'p' | b'S' if relid < 12000 => "This operation is not supported for system tables.",
        b'r' | b'p' | b'S' => "This operation is not supported for temporary tables.",
        b'i' => "This operation is not supported for indexes.",
        b't' => "This operation is not supported for TOAST tables.",
        b'v' => "This operation is not supported for views.",
        b'm' => "This operation is not supported for materialized views.",
        b'c' => "This operation is not supported for composite types.",
        b'f' => "This operation is not supported for foreign tables.",
        b'I' => "This operation is not supported for partitioned indexes.",
        _ => "This operation is not supported for this relation kind.",
    };
    Err(errors::error!(
        sqlstate::WRONG_OBJECT_TYPE,
        "cannot use relation \"%s.%s\" as logical replication target",
        nsp,
        name
    )
    .detail(detail, vec![]))
}

/// The local columns' types (0 where there is none).
fn col_types(cat: &CatalogSnapshot, local: Option<(Oid, u8)>, cols: &[(String, bool)]) -> Vec<Oid> {
    (cols.iter())
        .map(|(n, _)| (local.and_then(|l| cat.attribute_by_name(l.0, n))).map_or(0, |a| a.atttypid))
        .collect()
}

/// `logicalrep_report_missing_or_gen_attrs`: every replicated column
/// must be a plain column of the local table.
fn check_cols<'a>(
    cat: &CatalogSnapshot,
    relid: Oid,
    nsp: &str,
    rel: &str,
    cols: impl Iterator<Item = &'a str>,
) -> R<()> {
    let (mut missing, mut generated) = (Vec::new(), Vec::new());
    for c in cols {
        match cat.attribute_by_name(relid, c) {
            None => missing.push(format!("\"{c}\"")),
            Some(a) if a.attgenerated != 0 => generated.push(format!("\"{c}\"")),
            _ => {}
        }
    }
    let (msg, list) = match (missing.len(), generated.len()) {
        (1, _) => (
            "logical replication target relation \"%s.%s\" is missing replicated column: %s",
            missing,
        ),
        (2.., _) => (
            "logical replication target relation \"%s.%s\" is missing replicated columns: %s",
            missing,
        ),
        (_, 1) => (
            "logical replication target relation \"%s.%s\" has incompatible generated column: %s",
            generated,
        ),
        (_, 2..) => (
            "logical replication target relation \"%s.%s\" has incompatible generated columns: %s",
            generated,
        ),
        _ => return Ok(()),
    };
    Err(PgError::new(
        errors::Severity::Error,
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        msg,
        args![nsp, rel, list.join(", ")],
    ))
}

/// A plain table's changes don't go to its inheritance children.
fn only(r: &RemoteRel) -> &'static str {
    if r.local.is_some_and(|l| l.1 == b'p') {
        ""
    } else {
        "ONLY "
    }
}

/// TargetPrivilegesCheck's: no RLS policies are applied here, so a table
/// whose policies apply to `user` (check_enable_rls == RLS_ENABLED) is an
/// error.
fn check_rls(cat: &CatalogSnapshot, relid: Oid, user: Oid) -> R<()> {
    let Some(rel) = cat.rel(relid).filter(|c| c.relrowsecurity) else {
        return Ok(());
    };
    let bypass = (cat.authid(user)).is_some_and(|a| a.rolsuper || a.rolbypassrls);
    if bypass || (cat.has_privs_of_role(user, rel.relowner) && !rel.relforcerowsecurity) {
        return Ok(());
    }
    let name = cat
        .authid(user)
        .map_or(String::new(), |a| a.rolname.clone());
    Err(errors::error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "user \"%s\" cannot replicate into relation with row-level security enabled: \"%s\"",
        name,
        rel.relname.as_str()
    ))
}

/// How the apply's statements scan each target table (relation.c
/// FindLogicalRepLocalIndex): `Some(index)` only by that index, `None` only
/// sequentially, like RelationFindReplTupleByIndex / RelationFindReplTupleSeq.
/// A planner hook, so the cached change statements are planned that way.
#[derive(Default)]
struct ReplScans(std::cell::RefCell<HashMap<Oid, Option<Oid>>>);

impl ReplScans {
    /// The choice for target `r` (local table `local`), a partitioned
    /// table's for each partition (never the parent's own).
    fn choose(&self, cat: &CatalogSnapshot, r: &RemoteRel, local: Oid) {
        let mut m = self.0.borrow_mut();
        for rel in cat.find_all_inheritors(local) {
            if cat.rel(rel).is_some_and(|c| c.relkind != b'p') {
                m.insert(rel, local_index(cat, r, rel));
            }
        }
    }
}

impl ext::hooks::Planning for ReplScans {
    fn base_rel(&self, level: &ext::hooks::QueryLevel, rti: usize) -> ext::hooks::RelStrategy {
        use ext::hooks::pgs;
        let mut st = ext::hooks::RelStrategy::default();
        let Some(rte) = level.rte(rti) else {
            return st;
        };
        let Some(&idx) = self.0.borrow().get(&rte.relid) else {
            return st;
        };
        // TID scans stay for the `ctid = (SELECT ...)` around a search
        let scan = if idx.is_some() {
            pgs::INDEXSCAN
        } else {
            pgs::SEQSCAN
        };
        st.pgs_mask = (pgs::ALL & !pgs::SCAN_ANY) | pgs::TIDSCAN | scan;
        st.disabled_indexes = (rte.indexes.iter())
            .filter(|i| Some(i.oid) != idx)
            .map(|i| i.oid)
            .collect();
        st
    }
}

/// relation.c `FindLogicalRepLocalIndex` for table `rel` (the target or
/// one of its partitions): the replica identity index or primary key
/// (GetRelationIdentityOrPK), else with REPLICA IDENTITY FULL on the
/// publisher the first usable index (FindUsableIndexForReplicaIdentityFull).
fn local_index(cat: &CatalogSnapshot, r: &RemoteRel, rel: Oid) -> Option<Oid> {
    let mut idxs: Vec<_> = cat.indexes_of(rel).collect();
    idxs.sort_by_key(|i| i.indexrelid);
    let ident = cat.rel(rel).map_or(b'd', |c| c.relreplident);
    if let Some(i) = (idxs.iter())
        .find(|i| ident == b'i' && i.indisreplident)
        .or_else(|| idxs.iter().find(|i| i.indisprimary && i.indimmediate))
    {
        return Some(i.indexrelid);
    }
    if r.replident != b'f' {
        return None;
    }
    // IsIndexUsableForReplicaIdentityFull: valid, not partial, btree or
    // hash (an equality strategy and amgettuple), the leftmost key a
    // column the publisher sends
    // ponytail: other AMs with an equality strategy (gist + btree_gist) not considered
    idxs.iter()
        .find(|i| {
            let am = cat.rel_am(i.indexrelid);
            i.indisvalid
                && i.indpred.is_none()
                && (am == 403 || am == storage::hash::HASH_AM_OID)
                && i.indkey.first().is_some_and(|&k| {
                    k > 0
                        && cat
                            .attribute(rel, k)
                            .is_some_and(|a| r.cols.iter().any(|c| c.0 == a.attname))
                })
        })
        .map(|i| i.indexrelid)
}

/// The search condition on the replica identity columns (their values
/// appended to `ps`).
fn key_cond(r: &RemoteRel, t: &[Val], ps: &mut Params) -> String {
    let cond = match_cond(r, t, ps);
    // without a key, duplicates are possible: one row only, as
    // RelationFindReplTupleSeq finds
    if r.replident == b'f' && only(r) == "ONLY " {
        let q = qualified(&r.nsp, &r.name);
        return format!("ctid = (SELECT ctid FROM ONLY {q} WHERE {cond} LIMIT 1)");
    }
    cond
}

/// [`key_cond`] matching every row with the key (`tuples_equal`).
fn match_cond(r: &RemoteRel, t: &[Val], ps: &mut Params) -> String {
    let mut conds = Vec::new();
    for (((n, key), v), &ty) in r.cols.iter().zip(t).zip(&r.types) {
        let Some(v) = v.as_ref().filter(|_| *key) else {
            continue;
        };
        conds.push(match v {
            Some(v) => {
                ps.push((ty, Some(v.clone())));
                format!("{} = ${}", quote_ident(n), ps.len())
            }
            None => format!("{} IS NULL", quote_ident(n)),
        });
    }
    if conds.is_empty() {
        conds.push("false".into());
    }
    conds.join(" AND ")
}

/// A message `id` with `args`, translated.
fn render(id: &'static str, args: Vec<errors::Arg>) -> String {
    errors::Msg { id, args }.render()
}

/// Who last changed a local row with a commit timestamp: (origin name,)
/// xmin, commit time.
enum Modified {
    Locally(u32, String),
    By(String, u32, String),
    Gone(u32, String),
}

/// `ExecBuildSlotValueDescription`: `(v1, v2, ...)`, NULL as `null`, each
/// value cut at 64 bytes.
fn slot_desc<'a>(vals: impl Iterator<Item = Option<&'a str>>) -> String {
    let v: Vec<String> = vals
        .map(|v| match v {
            None => "null".into(),
            Some(v) if v.len() > 64 => {
                let mut end = 64;
                while !v.is_char_boundary(end) {
                    end -= 1;
                }
                format!("{}...", &v[..end])
            }
            Some(v) => v.into(),
        })
        .collect();
    format!("({})", v.join(", "))
}

/// `get_tuple_desc`'s search_desc: the searched row `t` by the local
/// table's replica identity index or primary key
/// (`GetRelationIdentityOrPK`), else whole.
fn search_desc(cat: &CatalogSnapshot, r: &RemoteRel, t: &[Val]) -> String {
    let Some((local, _)) = r.local else {
        return String::new();
    };
    let val = |name: &str| -> Option<&str> {
        let i = r.cols.iter().position(|c| c.0 == name)?;
        t.get(i)?.as_ref()?.as_deref()
    };
    let ident = cat.rel(local).map_or(b'd', |c| c.relreplident);
    let mut idxs = cat.indexes_of(local);
    // GetRelationIdentityOrPK: a deferrable primary key is no identity
    let pk = |i: &&catalog::PgIndex| i.indisprimary && i.indimmediate;
    let idx = match ident {
        b'i' => idxs.find(|i| i.indisreplident),
        b'd' => idxs.find(pk),
        _ => None,
    }
    .or_else(|| cat.indexes_of(local).find(pk));
    match idx {
        Some(i) => {
            let keys = &i.indkey[..(i.indnkeyatts as usize).min(i.indkey.len())];
            let (mut names, mut vals) = (Vec::new(), Vec::new());
            for &k in keys {
                let Some(a) = cat.attribute(local, k) else {
                    continue;
                };
                names.push(quote_ident(&a.attname));
                vals.push(val(&a.attname).unwrap_or("null").to_string());
            }
            let d = format!("({})=({})", names.join(", "), vals.join(", "));
            render("replica identity %s", args![d])
        }
        None => {
            let d = slot_desc(
                (cat.columns(local).iter())
                    .filter(|a| !a.attisdropped)
                    .map(|a| val(&a.attname)),
            );
            render("replica identity full %s", args![d])
        }
    }
}

/// `remote row (...)` of a conflict's detail.
fn row_desc(t: &[Val]) -> String {
    let v: Vec<String> = (t.iter())
        .filter_map(|v| {
            v.as_ref()
                .map(|v| v.clone().unwrap_or_else(|| "null".into()))
        })
        .collect();
    format!("({})", v.join(", "))
}
