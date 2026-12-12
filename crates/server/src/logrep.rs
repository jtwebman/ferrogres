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
//! Table synchronization runs in the apply worker between remote
//! transactions: a temporary slot made with `SNAPSHOT 'use'` gives the
//! COPY's snapshot and its consistent point `X`; the table goes to
//! SYNCDONE (`s`) at `X`, the stream applies its changes from
//! transactions committed at or after `X`, and it becomes READY (`r`)
//! once the stream got past `X`.
//!
//! Big transactions come streamed while in progress (`streaming = on`, and
//! `parallel` asks for `on` too): each block's changes are spooled to a
//! temporary file per transaction (`base/pgsql_tmp`, like stock's
//! `stream_write_change` to a fileset), a rolled-back subtransaction's
//! part is skipped, and the file is applied as one transaction at its
//! stream commit (`apply_spooled_messages`).
//!
//! With `two_phase` (enabled once every table is READY), a remote PREPARE
//! is prepared here as `pg_gid_<subid>_<xid>` and finished by COMMIT /
//! ROLLBACK PREPARED, each carrying the origin.
//!
//! ponytail: no parallel apply, text values only (`binary` is not
//! requested), sync runs inline instead of in tablesync workers, rows are
//! found by the
//! publisher's replica identity columns (not the local index), commits are
//! synchronous (so the flush position reported is the applied one), the
//! launcher polls every database's catalogs each second, and only
//! update_missing / delete_missing conflicts are reported as such.

use crate::session::{Registered, Session, encoding_name, panic_error};
use crate::{Flags, Handle, Shared};
use catalog::{CatalogSnapshot, PgSubscription};
use errors::{PgError, args, sqlstate};
use query::walrcv::{qualified, quote_ident, quote_literal};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use storage::Oid;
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

/// `ApplyLauncherMain`.
pub fn launcher(shared: Arc<Shared>) {
    let starts: Arc<Mutex<Starts>> = Default::default();
    loop {
        for _ in 0..10 {
            if shared.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            thread::sleep(Duration::from_millis(100));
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
        for d in scat.rows.database.iter().filter(|d| d.datallowconn) {
            let Ok(cat) = shared.catalogs().get(d.oid, &d.datname) else {
                continue;
            };
            for s in cat.rows.subscription.iter() {
                if !s.subenabled || s.subslotname.is_none() {
                    continue;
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
                        let restart_now = apply_worker(&shared, pid, db, &dbname, subid);
                        let mut st = starts.lock().unwrap();
                        st.running.remove(&subid);
                        if restart_now {
                            st.last.remove(&subid);
                        }
                    },
                );
            }
        }
    }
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
    fn tuple(&mut self) -> Vec<Val> {
        let n = self.u16();
        (0..n)
            .map(|_| match self.u8() {
                b'n' => Some(None),
                b'u' => None,
                _ => {
                    let len = self.u32() as usize;
                    let v = self.0.get(self.1..self.1 + len).unwrap_or(&[]);
                    self.1 += len;
                    Some(Some(String::from_utf8_lossy(v).into_owned()))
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
}

/// A statement's parameters: (type, text value or NULL).
type Params = Vec<(Oid, Option<String>)>;

/// A streamed transaction's changes so far (worker.c's changes file and
/// `subxact_data`): messages without their xid, `[len u32][type][body]`.
struct Spool {
    file: storage::buffile::BufFile,
    /// Subtransactions by where their first change starts.
    subxacts: Vec<(u32, u64)>,
    /// Parts of rolled-back subtransactions: (start, end).
    cut: Vec<(u64, u64)>,
}

/// What makes an apply worker stop.
enum Stop {
    /// It is to be started again at once (parameter change).
    Restart,
    Exit,
}

/// `ApplyWorkerMain`; true: restart it without waiting.
fn apply_worker(shared: &Arc<Shared>, pid: i32, db: Oid, dbname: &str, subid: Oid) -> bool {
    let flags = Arc::new(Flags::default());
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
        return false;
    }
    let report = |e: PgError| shared.logger.log_as("logical replication apply worker", &e);
    let Some(proc) = shared.procs.lock().unwrap().pop_front() else {
        return false;
    };
    let _proc = crate::session::ProcSlot(shared, proc);
    let cat = match shared.catalogs().get(db, dbname) {
        Ok(c) => c,
        Err(e) => {
            report(e);
            return false;
        }
    };
    let Some(sub) = cat.subscription_by_oid(subid).cloned() else {
        return false;
    };
    let Some(role) = cat.authid(sub.subowner) else {
        return false;
    };
    let (user, superuser) = (role.rolname.clone(), role.rolsuper);
    let g = &shared.guc();
    let opts: Vec<(String, String)> = [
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
    let mut guc = (**g).clone();
    let encoding = (cat.database(db)).map_or(6, |d| d.encoding);
    if let Err(e) = guc.start_backend(&user, true, &opts, encoding_name(encoding)) {
        report(e);
        return false;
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
        c.backend = "logical replication apply worker";
        c.pid = pid;
    });
    let now = query::pgstat::now();
    shared.stats.set_backend(pid, |b| {
        b.aux = "logical replication apply worker";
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
        db,
        ..Default::default()
    };
    if !c.repworkers.start(w) {
        return false;
    }
    let conninfo = sub.subconninfo.clone().unwrap_or_default();
    let mut a = Apply {
        shared,
        sess,
        out: Vec::new(),
        pid,
        db,
        dbname: dbname.to_string(),
        sub,
        conninfo,
        origin: 0,
        rels: HashMap::new(),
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
    };
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.run()))
        .unwrap_or_else(|p| Err(panic_error(&*p)));
    let restart = match r {
        Ok(Stop::Restart) => true,
        Ok(Stop::Exit) => false,
        Err(e) => {
            a.sess.error(&mut a.out, e);
            false
        }
    };
    a.sess.end_session();
    // what DROP SUBSCRIPTION waits for: the origin is free then
    c.origins.release_all(pid);
    c.repworkers.finish(pid);
    restart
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
    fn exec(&mut self, sql: String, params: Params) -> R<u64> {
        let (types, vals): (Vec<Oid>, Vec<Option<String>>) = params.into_iter().unzip();
        let key = (sql, types);
        if !self.plans.contains_key(&key) {
            // ponytail: shapes (NULL keys, unchanged TOAST) of dropped or
            // altered tables pile up; drop them all now and then
            if self.plans.len() >= 256 {
                self.plans.clear();
            }
            let raw = self.sess.parse(&key.0)?.pop().expect("one statement");
            let ent = query::preparecmds::PreparedStmt::new(
                key.0.as_str().into(),
                Some(Rc::new(raw)),
                key.1.clone(),
                None,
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
                let (tag, notices) = query::execute_params(&p, ctx, &params, &mut |_, _| Ok(()))?;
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

    fn set_state(&mut self, relid: Oid, state: u8, lsn: Option<u64>) -> R<()> {
        let subid = self.sub.oid;
        self.with_xact(|cat, x| {
            let n = cat.sub_rel_set(x, subid, relid, state, lsn.map(|l| l as i64))?;
            Ok(((), Some(n)))
        })?;
        self.states.insert(relid, (state, lsn.unwrap_or(0)));
        Ok(())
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
        self.states = (cat.rows.subscription_rel.iter())
            .filter(|r| r.srsubid == self.sub.oid)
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

    fn connect(&self, appname: &str) -> R<pgclient::Conn> {
        let must_use_password =
            self.sub.subpasswordrequired && !self.catalog()?.is_superuser(self.sub.subowner);
        match query::walrcv::connect(&self.conninfo, appname, must_use_password)? {
            Ok(c) => Ok(c),
            Err(msg) => Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                "apply worker for subscription \"%s\" could not connect to the publisher: %s",
                args![self.sub.subname.as_str(), msg],
            )),
        }
    }

    fn run(&mut self) -> R<Stop> {
        if let Some(s) = self.reread()? {
            return Ok(s);
        }
        let name = self.sub.subname.clone();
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
        let c = self.shared.cluster();
        c.origins.acquire(origin, self.pid, 0)?;
        self.origin = origin;
        let start = c.origins.get(origin).map_or(0, |s| s.remote_lsn);
        self.log(
            "logical replication apply worker for subscription \"%s\" has started",
            args![name.as_str()],
        );
        let mut conn = self.connect(&name)?;
        self.sync_tables()?;
        // run_apply_worker: two_phase stays PENDING till every table is
        // READY
        if self.sub.subtwophasestate == TWOPHASE_PENDING && self.all_ready() {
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
            "START_REPLICATION SLOT {} LOGICAL {:X}/{:08X} (proto_version '4', {}{}origin {}, publication_names {})",
            quote_ident(&slot),
            start >> 32,
            start as u32,
            if self.sub.substream != b'f' {
                "streaming 'on', "
            } else {
                ""
            },
            if self.sub.subtwophasestate == TWOPHASE_ENABLED {
                "two_phase 'on', "
            } else {
                ""
            },
            quote_literal(&origin_opt),
            quote_literal(&pubs.join(","))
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
        self.received = start;
        self.applied = start;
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
                self.sync_tables()?;
                self.mark_ready()?;
                if self.sub.subtwophasestate == TWOPHASE_PENDING && self.all_ready() {
                    self.log(
                        "logical replication apply worker for subscription \"%s\" will restart so that two_phase can be enabled",
                        args![name.as_str()],
                    );
                    return Ok(Stop::Restart);
                }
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
                        self.apply_message(&d[25..])?;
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
                    _ => {}
                }
            }
            if conn.take_copy_done() {
                self.log("data stream from publisher has ended", vec![]);
                return Ok(Stop::Exit);
            }
            // send_feedback
            let flush = if self.in_xact.is_some() || !self.streams.is_empty() {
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
        }
    }

    /// `should_apply_changes_for_rel`.
    fn should_apply(&self, relid: Oid) -> bool {
        match self.states.get(&relid) {
            Some((b'r', _)) => true,
            Some((b's', lsn)) => self.in_xact.is_some_and(|f| *lsn <= f),
            _ => false,
        }
    }

    /// `process_syncing_tables_for_apply`: SYNCDONE tables the stream
    /// passed are READY.
    fn mark_ready(&mut self) -> R<()> {
        let pos = self.received.max(self.applied);
        let done: Vec<(Oid, u64)> = (self.states.iter())
            .filter(|(_, (s, lsn))| *s == b's' && *lsn <= pos)
            .map(|(r, (_, l))| (*r, *l))
            .collect();
        for (relid, lsn) in done {
            self.set_state(relid, b'r', Some(lsn))?;
        }
        Ok(())
    }

    /// `AllTablesyncsReady`: there are tables, all READY.
    fn all_ready(&self) -> bool {
        !self.states.is_empty() && self.states.values().all(|s| s.0 == b'r')
    }

    /// The initial copy of every table still to be synchronized.
    fn sync_tables(&mut self) -> R<()> {
        let todo: Vec<Oid> = (self.states.iter())
            .filter(|(_, (s, _))| matches!(s, b'i' | b'd'))
            .map(|(r, _)| *r)
            .collect();
        for relid in todo {
            self.sync_table(relid)?;
        }
        Ok(())
    }

    /// `LogicalRepSyncTableStart` + `copy_table`.
    fn sync_table(&mut self, relid: Oid) -> R<()> {
        let cat = self.catalog()?;
        let Some(rel) = cat.rel(relid) else {
            return Ok(());
        };
        let nsp = cat
            .namespace(rel.relnamespace)
            .map_or(String::new(), |n| n.nspname.clone());
        let relname = rel.relname.clone();
        let subname = self.sub.subname.clone();
        self.log(
            "logical replication table synchronization worker for subscription \"%s\", table \"%s\" has started",
            args![subname.as_str(), relname.as_str()],
        );
        if self.states.get(&relid).is_some_and(|s| s.0 == b'i') {
            self.set_state(relid, b'd', None)?;
        }
        let slot = format!(
            "pg_{}_sync_{}_{}",
            self.sub.oid,
            relid,
            self.shared.cluster().control.system_identifier
        );
        let mut c2 = match query::walrcv::connect(&self.conninfo, &slot, false)? {
            Ok(c) => c,
            Err(msg) => {
                return Err(PgError::new(
                    errors::Severity::Error,
                    sqlstate::CONNECTION_FAILURE,
                    "table synchronization worker for subscription \"%s\" could not connect to the publisher: %s",
                    args![subname.as_str(), msg],
                ));
            }
        };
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
        let at = match query::walrcv::create_slot(&mut c2, &slot, true, (false, false), "use") {
            Ok(l) => parse_lsn(&l),
            Err(e) => {
                return Err(PgError::new(
                    errors::Severity::Error,
                    sqlstate::PROTOCOL_VIOLATION,
                    "could not create replication slot \"%s\": %s",
                    args![slot.as_str(), e],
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
        let copy = if t.relkind == b'r' && t.quals.is_empty() && !t.gencols {
            format!("COPY {remote}{collist} TO STDOUT")
        } else {
            let only = if t.relkind == b'r' { "ONLY " } else { "" };
            let mut q = format!("COPY (SELECT {cols} FROM {only}{remote}");
            for (i, f) in t.quals.iter().enumerate() {
                q.push_str(if i == 0 { " WHERE " } else { " OR " });
                q.push_str(f);
            }
            q.push_str(") TO STDOUT");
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
        self.sql_io(
            &format!("COPY {}{collist} FROM STDIN", qualified(&nsp, &relname)),
            Some(&mut c2),
        )?;
        while c2.get_result().is_some() {}
        {
            let cur = self.sess.xact.catalog()?.expect("a database session");
            let n = cur.sub_rel_set(
                self.sess.xact.tx()?,
                self.sub.oid,
                relid,
                b's',
                Some(at as i64),
            )?;
            let base = self.sess.xact.catalog_base(&cur);
            self.sess.xact.set_catalog(base, Arc::new(n));
        }
        self.sql("COMMIT")?;
        self.states.insert(relid, (b's', at));
        if let Err(e) = query::walrcv::exec(&mut c2, "COMMIT") {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::CONNECTION_FAILURE,
                "table copy could not finish transaction on publisher: %s",
                args![e],
            ));
        }
        self.log(
            "logical replication table synchronization worker for subscription \"%s\", table \"%s\" has finished",
            args![subname.as_str(), relname.as_str()],
        );
        Ok(())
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
        let body = d.get(5..).unwrap_or(&[]);
        s.file.write(&(body.len() as u32 + 1).to_le_bytes())?;
        s.file.write(&d[..1])?;
        s.file.write(body)?;
        Ok(true)
    }

    /// `apply_handle_stream_commit` → `apply_spooled_messages`: the
    /// spooled changes of `xid` as one transaction.
    fn apply_spooled(&mut self, xid: u32, commit: u64, end: u64, ts: i64) -> R<()> {
        self.replay_spooled(xid, commit)?;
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
        self.sql("BEGIN")?;
        self.in_xact = Some(commit);
        s.file.rewind()?;
        let mut len = [0u8; 4];
        loop {
            let at = s.file.tell();
            if let Some(&(_, e)) = s.cut.iter().find(|c| c.0 == at) {
                s.file.seek(e);
                continue;
            }
            if !s.file.read(&mut len)? {
                break;
            }
            let mut m = vec![0u8; u32::from_le_bytes(len) as usize];
            if !s.file.read(&mut m)? {
                break;
            }
            self.apply_message(&m)?;
        }
        Ok(())
    }

    /// The remote transaction ending at `end` is done here.
    fn applied_to(&mut self, end: u64) {
        self.in_xact = None;
        self.applied = end;
        self.received = self.received.max(end);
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
            self.sql("COMMIT")?;
        }
        self.applied_to(end);
        Ok(())
    }

    /// `apply_dispatch`.
    fn apply_message(&mut self, d: &[u8]) -> R<()> {
        if self.spool(d)? {
            return Ok(());
        }
        let mut m = Msg(d, 1);
        match d.first().copied().unwrap_or(0) {
            b'S' => {
                // apply_handle_stream_start
                let (xid, first) = (m.u32(), m.u8() == 1);
                if first || !self.streams.contains_key(&xid) {
                    let temp = self.temp.get_or_insert_with(|| {
                        let root = self.shared.cluster().smgr.root().to_path_buf();
                        storage::buffile::TempFiles::new(root, self.pid, Box::new(|_, _, _| {}))
                    });
                    let file = temp.create(storage::smgr::DEFAULT_TABLESPACE)?;
                    let s = Spool {
                        file,
                        subxacts: Vec::new(),
                        cut: Vec::new(),
                    };
                    self.streams.insert(xid, s);
                }
                self.stream = Some(xid);
            }
            b'E' => self.stream = None,
            b'A' => {
                // apply_handle_stream_abort: a subtransaction's changes
                // (and its later siblings', nested in it) are cut off
                let (xid, sub) = (m.u32(), m.u32());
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
            }
            b'c' => {
                let (xid, _flags) = (m.u32(), m.u8());
                let (commit, end, ts) = (m.u64(), m.u64(), m.u64() as i64);
                self.apply_spooled(xid, commit, end, ts)?;
            }
            b'b' => {
                // apply_handle_begin_prepare
                let prepare_lsn = m.u64();
                self.sql("BEGIN")?;
                self.in_xact = Some(prepare_lsn);
            }
            b'P' | b'p' => {
                // apply_handle_prepare / apply_handle_stream_prepare
                let (_flags, prepare_lsn, end) = (m.u8(), m.u64(), m.u64());
                let (ts, xid) = (m.u64() as i64, m.u32());
                if d[0] == b'p' {
                    self.replay_spooled(xid, prepare_lsn)?;
                }
                self.prepare(xid, end, ts)?;
            }
            b'K' => {
                let (_flags, _commit, end) = (m.u8(), m.u64(), m.u64());
                let (ts, xid) = (m.u64() as i64, m.u32());
                self.finish_prepared(xid, true, end, ts)?;
            }
            b'r' => {
                let (_flags, _prepare_end, end) = (m.u8(), m.u64(), m.u64());
                let (_prepare_time, ts, xid) = (m.u64(), m.u64() as i64, m.u32());
                self.finish_prepared(xid, false, end, ts)?;
            }
            b'B' => {
                let final_lsn = m.u64();
                self.sql("BEGIN")?;
                self.in_xact = Some(final_lsn);
            }
            b'C' => {
                let (_flags, _commit, end, ts) = (m.u8(), m.u64(), m.u64(), m.u64() as i64);
                // replorigin_session_origin_lsn / _timestamp
                self.sess.xact.tx()?.set_origin((self.origin, end, ts));
                self.sql("COMMIT")?;
                self.in_xact = None;
                self.applied = end;
                self.received = self.received.max(end);
            }
            b'R' => {
                let relid = m.u32();
                let (nsp, name) = (m.cstr(), m.cstr());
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
                let new = m.tuple();
                self.insert(relid, &new)?;
            }
            b'U' => {
                let relid = m.u32();
                let mut kind = m.u8();
                let mut old = None;
                if matches!(kind, b'K' | b'O') {
                    old = Some(m.tuple());
                    kind = m.u8();
                }
                let _ = kind;
                let new = m.tuple();
                self.update(relid, old.as_deref(), &new)?;
            }
            b'D' => {
                let relid = m.u32();
                m.u8();
                let old = m.tuple();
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
        if !self.should_apply(local) {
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
        self.exec(sql, ps).map(drop)
    }

    fn update(&mut self, relid: u32, old: Option<&[Val]>, new: &[Val]) -> R<()> {
        let Some(r) = self.target(relid)? else {
            return Ok(());
        };
        let mut ps = Params::new();
        let mut sets = Vec::new();
        for (((n, _), v), &t) in r.cols.iter().zip(new).zip(&r.types) {
            if let Some(v) = v {
                ps.push((t, v.clone()));
                sets.push(format!("{} = ${}", quote_ident(n), ps.len()));
            }
        }
        let (cond, ident) = key_cond(r, old.unwrap_or(new), &mut ps);
        let target = format!("{}{}", only(r), qualified(&r.nsp, &r.name));
        let (qual, remote) = (format!("{}.{}", r.nsp, r.name), row_desc(new));
        let sql = format!("UPDATE {target} SET {} WHERE {cond}", sets.join(", "));
        if self.exec(sql, ps)? == 0 {
            let detail = if remote.is_empty() {
                format!("Could not find the row to be updated: {ident}.")
            } else {
                format!("Could not find the row to be updated: remote row {remote}, {ident}.")
            };
            self.conflict(&qual, "update_missing", detail);
        }
        Ok(())
    }

    fn delete(&mut self, relid: u32, old: &[Val]) -> R<()> {
        let Some(r) = self.target(relid)? else {
            return Ok(());
        };
        let mut ps = Params::new();
        let (cond, ident) = key_cond(r, old, &mut ps);
        let qual = format!("{}.{}", r.nsp, r.name);
        let sql = format!(
            "DELETE FROM {}{} WHERE {cond}",
            only(r),
            qualified(&r.nsp, &r.name)
        );
        if self.exec(sql, ps)? == 0 {
            self.conflict(
                &qual,
                "delete_missing",
                format!("Could not find the row to be deleted: {ident}."),
            );
        }
        Ok(())
    }

    /// `ReportApplyConflict` at LOG.
    fn conflict(&self, rel: &str, kind: &str, detail: String) {
        let (nsp, name) = rel.split_once('.').unwrap_or(("", rel));
        let e = PgError::new(
            errors::Severity::Log,
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "conflict detected on relation \"%s.%s\": conflict=%s",
            args![nsp, name, kind],
        )
        .detail("%s", args![detail]);
        self.sess.log.log(&e);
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

/// The search condition on the replica identity columns (their values
/// appended to `ps`), and how the conflict detail shows it.
fn key_cond(r: &RemoteRel, t: &[Val], ps: &mut Params) -> (String, String) {
    let (mut conds, mut names, mut vals) = (Vec::new(), Vec::new(), Vec::new());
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
        names.push(n.clone());
        vals.push(v.clone().unwrap_or_else(|| "null".into()));
    }
    if conds.is_empty() {
        conds.push("false".into());
    }
    let ident = if r.replident == b'f' {
        format!("replica identity full ({})", vals.join(", "))
    } else {
        format!(
            "replica identity ({})=({})",
            names.join(", "),
            vals.join(", ")
        )
    };
    let cond = conds.join(" AND ");
    // without a key, duplicates are possible: one row only, as
    // RelationFindReplTupleSeq finds
    if r.replident == b'f' && only(r) == "ONLY " {
        let q = qualified(&r.nsp, &r.name);
        return (
            format!("ctid = (SELECT ctid FROM ONLY {q} WHERE {cond} LIMIT 1)"),
            ident,
        );
    }
    (cond, ident)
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
