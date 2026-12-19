//! `ferrogres`: the server binary. Listens on TCP and Unix sockets and runs
//! one thread per connection (upstream forks a backend per connection from
//! `src/backend/postmaster/postmaster.c`).
//!
//! Usage: `ferrogres -D datadir [-p port] [-k socketdir] [-h addresses]
//! [-c name=value | --name=value]...`

#[cfg(feature = "alloc")]
#[global_allocator]
static GLOBAL: alloc::Alloc = alloc::Alloc;

mod auth;
mod autovacuum;
mod basebackup;
mod bootstrap;
mod classical;
mod cli;
mod clientenc;
mod dbcommands;
mod elog;
mod logrep;
mod peer;
mod pgarch;
mod repl_gram;
mod rusage;
mod session;
mod signals;
mod single;
mod slotsync;
mod sockopt;
mod stmtlog;
mod tcop;
mod timer;
mod tls;
#[cfg(feature = "tls")]
mod tls_key;
mod walreceiver;
mod walsender;
mod xact;

use catalog::CatalogSnapshot;
use errors::{PgError, Severity, report, sqlstate};
use guc::{Action, Context, Guc, Source};
use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpListener, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::{Duration, Instant};
use storage::{Cluster, Oid};

/// Flags other threads set on a session.
#[derive(Default)]
pub struct Flags {
    /// A cancel request matched this session's key.
    pub cancel: AtomicBool,
    /// Shutdown: end the session with a FATAL.
    pub terminate: AtomicBool,
    /// `statement_timeout` expired (and set `cancel`).
    pub timeout: AtomicBool,
    /// When the armed `statement_timeout` expires: a wait that sees it
    /// pass raises the timeout itself instead of racing the timer thread
    /// (stock's SIGALRM handler runs the moment it is due).
    pub stmt_deadline: std::sync::Mutex<Option<std::time::Instant>>,
    /// `transaction_timeout` expired (and set `cancel`): end the session.
    pub xact_timeout: AtomicBool,
    /// Recovery conflicts (and set `cancel`): hot standby replay needs
    /// rows its snapshot may see removed, a lock it holds ...; a bit per
    /// `storage::standby::CONFLICT_*` (`pendingRecoveryConflicts`).
    pub conflict: std::sync::atomic::AtomicU32,
    /// `client_connection_check_interval` found the client gone (and set
    /// `cancel`): end the session.
    pub client_gone: AtomicBool,
    /// The session's buffer accounting, which knows the buffer pins it
    /// holds (hot standby's buffer pin conflicts).
    pub io: std::sync::OnceLock<Arc<storage::bufmgr::SessionIo>>,
}

impl Flags {
    /// The statement timeout handler (timeout.c): flag it and cancel.
    /// Once per arming: the timer thread and a polling wait can both get
    /// here, and a second firing would cancel what the handler resumed.
    pub fn fire_timeout(&self) {
        if self.stmt_deadline.lock().unwrap().take().is_none() {
            return;
        }
        self.timeout.store(true, Ordering::SeqCst);
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// A live session as other threads see it.
pub struct Handle {
    pub key: Vec<u8>,
    pub flags: Arc<Flags>,
    /// Unblocks the session's pending read (shuts down the read half).
    pub wake: Box<dyn Fn() + Send + Sync>,
    /// Shuts down both halves of the client socket, so a write blocked on a
    /// client that doesn't read returns (our SIGKILL, [`end_sessions`]).
    pub kill: Box<dyn Fn() + Send + Sync>,
    /// The database it is connected to (`PGPROC.databaseId`).
    pub db: Oid,
    /// The login role, and whether it is a superuser.
    pub user: String,
    pub superuser: bool,
    /// An autovacuum worker: DROP DATABASE ends it rather than failing.
    pub autovacuum: bool,
}

/// State shared by all connections.
pub struct Shared {
    /// The server log (elog.c, syslogger.c).
    pub logger: Arc<elog::Logger>,
    /// Settings after the command line and config files, replaced by a
    /// reload ([`Shared::guc`]); each session starts from a clone.
    guc: RwLock<Arc<Guc>>,
    /// Bumped after each config reload (SIGHUP): a session that sees it
    /// move rereads the files at its next command (ConfigReloadPending).
    pub reloads: AtomicU64,
    pub sessions: Mutex<HashMap<i32, Handle>>,
    /// Session ids double as the "process id" in BackendKeyData. Above
    /// any real pid (Linux pid_max <= 2^22, macOS 99998): a test that
    /// `kill`s pg_backend_pid() (TAP recovery/022) must not hit some
    /// other process.
    pub next_pid: AtomicI32,
    /// The data folder and each database's committed catalog snapshot
    /// ([`Shared::catalogs`]); a crash restart replaces them.
    db: RwLock<Arc<Catalogs>>,
    /// A PANIC stopped the WAL and the crash restart hasn't finished
    /// (postmaster.c `FatalError`): new connections are refused.
    pub crashed: AtomicBool,
    /// Free proc numbers (`ProcGlobal->freeProcs`: taken from the front,
    /// given back at the end), which name temp namespaces `pg_temp_N`.
    pub procs: Mutex<std::collections::VecDeque<u32>>,
    /// Connection threads alive (pmchild.c's B_BACKEND slots in use).
    pub children: std::sync::atomic::AtomicUsize,
    /// Held by a checkpoint; `true` once shut down (no more checkpoints).
    pub checkpointing: Mutex<bool>,
    /// Held by an archiver pass (the thread's, or shutdown's last one).
    pub archiving: Mutex<()>,
    /// A shutdown began: new connections are refused.
    pub shutting_down: AtomicBool,
    /// The startup thread's exit code once it asked the postmaster to end:
    /// 3 at a recovery target with `recovery_target_action = shutdown`, 1
    /// after a failure (0: none).
    pub startup_exit: std::sync::atomic::AtomicU8,
    /// An immediate shutdown (SIGQUIT) is under way: sessions tell their
    /// client (postgres.c quickdie's PMQUIT_FOR_STOP) and end.
    pub quit: AtomicBool,
    /// LISTEN/NOTIFY inboxes.
    pub hub: Arc<query::NotifyHub>,
    /// Extensions' state shared by all sessions (their shared memory).
    pub ext_shared: query::ExtShared,
    /// The cumulative statistics and `pg_stat_activity`.
    pub stats: Arc<query::pgstat::StatsHub>,
    /// The running autovacuum workers (`AutoVacuumShmem->av_runningWorkers`).
    pub autovac: Mutex<Vec<autovacuum::Worker>>,
    /// The extension libraries linked into this build ([`libraries`]).
    pub libraries: Arc<ext::Libraries>,
    /// Every session's statement and transaction timeouts.
    pub timer: Arc<timer::Timer>,
    /// pg_hba.conf and pg_ident.conf as last loaded (hba.c
    /// `parsed_hba_lines`, `parsed_ident_lines`); a reload replaces them.
    hba: RwLock<Arc<Vec<query::hba::HbaLine>>>,
    ident: RwLock<Arc<Vec<query::hba::IdentLine>>>,
    /// SCRAM's mock salt for unknown roles hashes this (upstream keeps a
    /// `mock_authentication_nonce` in pg_control).
    // ponytail: random per start, so a mock salt changes across restarts.
    pub mock_nonce: [u8; 32],
    /// Started with `-b` by pg_upgrade (`IsBinaryUpgrade`): superusers only,
    /// no autovacuum or logical replication launcher.
    pub binary_upgrade: bool,
    /// The TLS configuration (`SSL_context`), `None` with `ssl` off; a
    /// reload replaces it.
    tls: RwLock<Option<Arc<tls::Config>>>,
}

impl Shared {
    /// The postmaster's settings (as of the last reload).
    pub fn guc(&self) -> Arc<Guc> {
        self.guc.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Each database's committed catalog snapshot, and the cluster.
    pub fn catalogs(&self) -> Arc<Catalogs> {
        self.db.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The opened data folder (upstream's shared memory).
    pub fn cluster(&self) -> Arc<Cluster> {
        self.catalogs().cluster.clone()
    }

    /// The loaded pg_hba.conf lines.
    pub fn hba(&self) -> Arc<Vec<query::hba::HbaLine>> {
        self.hba.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The loaded TLS configuration (`LoadedSSL`).
    pub fn tls(&self) -> Option<Arc<tls::Config>> {
        self.tls.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The loaded pg_ident.conf lines.
    pub fn ident(&self) -> Arc<Vec<query::hba::IdentLine>> {
        self.ident.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// `load_hba` and `load_ident`, their messages logged.
fn load_auth_files(
    g: &Guc,
    log: &dyn Fn(&PgError),
) -> (
    Option<Vec<query::hba::HbaLine>>,
    Option<Vec<query::hba::IdentLine>>,
) {
    let mut msgs = Vec::new();
    let hba = query::hba::load_hba(
        g.str("hba_file"),
        g.bool("ssl"),
        g.str("oauth_validator_libraries"),
        &mut msgs,
    );
    let ident = query::hba::load_ident(g.str("ident_file"), &mut msgs);
    msgs.iter().for_each(log);
    (hba, ident)
}

/// The latest committed catalog snapshot of each database, loaded on first
/// connect and replaced when a transaction that did DDL commits.
pub struct Catalogs {
    cluster: Arc<Cluster>,
    /// The extension libraries every snapshot gets ([`Shared::libraries`]).
    libraries: Arc<ext::Libraries>,
    map: RwLock<storage::FastMap<Oid, Arc<CatalogSnapshot>>>,
    /// Bumped, under `map`'s lock, by every change of the catalogs on
    /// disk that `map` takes up: a snapshot loaded without the lock is
    /// published only if this didn't move meanwhile.
    generation: AtomicU64,
    /// Held by whoever changes the catalogs `map` holds (commits, in-place
    /// updates), before `map`'s lock.
    committing: Mutex<()>,
}

/// A session's last [`Catalogs::get_cached`] and the generation it was
/// read at.
#[derive(Default)]
pub struct CatalogCache(std::cell::RefCell<Option<(u64, Arc<CatalogSnapshot>)>>);

impl Catalogs {
    /// The catalog snapshot of database `db`, loaded on first use.
    pub fn get(&self, db: Oid, name: &str) -> Result<Arc<CatalogSnapshot>, PgError> {
        self.get_or_load(Some(db), name)
    }

    /// [`Self::get`] as `cache` last saw it, while no catalog change was
    /// published since: no shared lock (sessions ask per statement and
    /// per relation lock, AcceptInvalidationMessages).
    pub fn get_cached(
        &self,
        cache: &CatalogCache,
        db: Oid,
        name: &str,
    ) -> Result<Arc<CatalogSnapshot>, PgError> {
        // (each change bumps the generation first, under the map's lock)
        let generation = self.generation.load(Ordering::Acquire);
        if let Some((g, c)) = &*cache.0.borrow()
            && *g == generation
        {
            return Ok(c.clone());
        }
        let c = self.get(db, name)?;
        *cache.0.borrow_mut() = Some((generation, c.clone()));
        Ok(c)
    }

    /// [`Self::get_cached`] if it isn't `current`.
    pub fn get_cached_if_changed(
        &self,
        cache: &CatalogCache,
        db: Oid,
        name: &str,
        current: &Arc<CatalogSnapshot>,
    ) -> Result<Option<Arc<CatalogSnapshot>>, PgError> {
        let generation = self.generation.load(Ordering::Acquire);
        if let Some((g, c)) = &*cache.0.borrow()
            && *g == generation
        {
            return Ok((!Arc::ptr_eq(c, current)).then(|| c.clone()));
        }
        let c = self.get_cached(cache, db, name)?;
        Ok((!Arc::ptr_eq(&c, current)).then_some(c))
    }

    /// The shared catalogs (pg_authid, pg_database, pg_db_role_setting)
    /// as of the last commit that changed them, for connection startup:
    /// any loaded snapshot has them, else template1's is loaded.
    pub fn shared(&self) -> Result<Arc<CatalogSnapshot>, PgError> {
        self.get_or_load(None, "template1")
    }

    /// Database `key`'s snapshot (any one if `None`), else database
    /// `name`'s loaded. The load (a few hundred ms) runs without the lock;
    /// if catalogs changed meanwhile, it runs again under the lock.
    // ponytail: one retry under the lock; per-database generations if
    // first connections during heavy DDL ever stall.
    fn get_or_load(&self, key: Option<Oid>, name: &str) -> Result<Arc<CatalogSnapshot>, PgError> {
        let pick = |m: &storage::FastMap<Oid, Arc<CatalogSnapshot>>| match key {
            Some(k) => m.get(&k).cloned(),
            None => m.values().next().cloned(),
        };
        let start = {
            let m = self.map.read().unwrap();
            if let Some(c) = pick(&m) {
                return Ok(c);
            }
            self.generation.load(Ordering::Relaxed)
        };
        let load = || CatalogSnapshot::load_with(&self.cluster, name, self.libraries.clone());
        let c = Arc::new(load()?);
        let mut m = self.map.write().unwrap();
        if let Some(c) = pick(&m) {
            return Ok(c);
        }
        let c = match self.generation.load(Ordering::Relaxed) == start {
            true => c,
            false => Arc::new(load()?),
        };
        m.insert(key.unwrap_or(c.db.oid), c.clone());
        Ok(c)
    }

    /// Every database's catalogs reload on next use (a prepared
    /// transaction's DDL committed).
    pub fn invalidate_all(&self) {
        let _one = self.committing.lock().unwrap();
        let mut m = self.map.write().unwrap();
        self.generation.fetch_add(1, Ordering::Release);
        m.clear();
    }

    /// In-place updates of `rows` in database `db` show in every loaded
    /// snapshot at once, committed or not (`CatalogSnapshot::reread_inplace`).
    /// Returns `db`'s snapshot before and after, if it changed.
    pub fn inplace(
        &self,
        db: Oid,
        rows: &[(Oid, Oid)],
    ) -> Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)> {
        let _one = self.committing.lock().unwrap();
        let mut m = self.map.write().unwrap();
        self.generation.fetch_add(1, Ordering::Release);
        let mut out = None;
        let mut failed = Vec::new();
        for (&d, cur) in m.iter_mut() {
            match cur.reread_inplace(&self.cluster, None, db, rows) {
                Ok(Some(new)) => {
                    let new = Arc::new(new);
                    if d == db {
                        out = Some((cur.clone(), new.clone()));
                    }
                    *cur = new;
                }
                Ok(None) => {}
                Err(_) => failed.push(d),
            }
        }
        for d in failed {
            m.remove(&d);
        }
        out
    }

    /// Commit `tx` and make its catalog changes what new statements see.
    /// `ddl`: database `db`'s catalogs changed from `base` to `ours`; if
    /// someone else's DDL committed since `base`, ours doesn't have it, so
    /// the catalogs we changed are reread from disk (which has both) into
    /// the current snapshot (`CatalogSnapshot::merge`).
    /// `shared`: shared catalogs changed, which every snapshot holds, so
    /// each rereads them (`CatalogSnapshot::reread_shared`): before the
    /// commit, as `tx` sees them, so that the map's lock is held only
    /// across the commit's end. A snapshot replaced meanwhile rereads
    /// after it instead.
    /// The commit is durable and, if synchronous, replicated before any
    /// lock here is taken (`RecordTransactionCommit`'s `SyncRepWaitForLSN`
    /// precedes `ProcArrayEndTransaction`): a commit waiting for its
    /// standbys stalls no one else, and is still running for them. Then
    /// one committer at a time (`committing`) leaves the running set and
    /// publishes, under the map's lock, so a session whose lock wait the
    /// commit ends doesn't take up the catalogs from before it.
    // ponytail: no catalog locks, so concurrent DDL on the same names can
    // conflict (stock blocks on the unique indexes; P2-4/P2-5).
    pub fn commit(
        &self,
        tx: storage::Transaction,
        db: Oid,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
        shared: bool,
    ) -> Result<(), PgError> {
        self.commit_as(&tx, || tx.commit_ref(), db, ddl, shared)
    }

    /// [`Catalogs::commit`] with the commit done by `commit` on `tx`
    /// (which stays, as COMMIT in a procedure restarts it).
    pub fn commit_as(
        &self,
        tx: &storage::Transaction,
        commit: impl FnOnce() -> storage::Result<()>,
        db: Oid,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
        shared: bool,
    ) -> Result<(), PgError> {
        let wake = tx.take_launcher_wakeup();
        self.commit_published(tx, commit, db, ddl, shared)?;
        // AtEOXact_ApplyLauncher: the launcher reads the published catalogs
        if wake {
            self.cluster.repworkers.wake_launcher();
        }
        Ok(())
    }

    fn commit_published(
        &self,
        tx: &storage::Transaction,
        commit: impl FnOnce() -> storage::Result<()>,
        db: Oid,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
        shared: bool,
    ) -> Result<(), PgError> {
        let next = match shared {
            true => self.reread_shared(tx, db, &ddl),
            false => HashMap::new(),
        };
        tx.hold_visibility();
        if let Err(e) = commit() {
            tx.end_held()?;
            return Err(e);
        }
        let _one = self.committing.lock().unwrap();
        let end = || tx.end_held();
        if !shared {
            self.publish(end, db, ddl)?;
            drop(_one);
            return tx.eoxact_inval_point();
        }
        let c = &self.cluster;
        let mut m = self.map.write().unwrap();
        self.generation.fetch_add(1, Ordering::Release);
        end()?;
        // The rest (loaded or replaced meanwhile, failed, or this
        // database's after someone else's DDL) rereads now, as committed.
        m.retain(|&d, cur| {
            if let Some((from, new)) = next.get(&d)
                && Arc::ptr_eq(cur, from)
            {
                *cur = new.clone();
                return true;
            }
            let changed = (ddl.as_ref())
                .filter(|_| d == db)
                .map(|(b, o)| (&**b, &**o));
            match cur.reread_shared(c, None, changed) {
                Ok(Some(new)) => {
                    *cur = Arc::new(new);
                    true
                }
                Ok(None) | Err(_) => false,
            }
        });
        // all current now: files removed before don't concern them
        m.values().for_each(|s| s.rows.class_pin.advance(c));
        Ok(())
    }

    /// Each loaded snapshot's shared catalogs as `tx` sees them, by the
    /// snapshot they replace.
    fn reread_shared(
        &self,
        tx: &storage::Transaction,
        db: Oid,
        ddl: &Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
    ) -> HashMap<Oid, (Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)> {
        let _one = self.committing.lock().unwrap();
        let have: Vec<_> = (self.map.read().unwrap().iter())
            .map(|(&d, s)| (d, s.clone()))
            .collect();
        let mut next = HashMap::new();
        for (d, cur) in have {
            let from = match ddl {
                Some((base, ours)) if d == db => match Arc::ptr_eq(&cur, base) {
                    true => ours,
                    false => continue,
                },
                _ => &cur,
            };
            if let Ok(Some(new)) = from.reread_shared(&self.cluster, Some(tx), None) {
                next.insert(d, (cur, Arc::new(new)));
            }
        }
        next
    }

    /// `commit`, then database `db`'s changes published (`committing` held).
    fn publish(
        &self,
        commit: impl FnOnce() -> storage::Result<()>,
        db: Oid,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
    ) -> Result<(), PgError> {
        let mut m = self.map.write().unwrap();
        self.generation.fetch_add(1, Ordering::Release);
        commit()?;
        if let Some((base, ours)) = ddl {
            match m.get(&db) {
                Some(cur) if Arc::ptr_eq(cur, &base) => {
                    m.insert(db, ours);
                }
                // Reread only the catalogs we changed: a full reload here
                // stalled every session after each concurrent DDL commit.
                Some(cur) => match cur.merge(&self.cluster, &base, &ours) {
                    Ok(new) => {
                        m.insert(db, Arc::new(new));
                    }
                    Err(_) => {
                        m.remove(&db);
                    }
                },
                None => {}
            }
            // current now: files removed before don't concern it
            (m.get(&db)).inspect(|s| s.rows.class_pin.advance(&self.cluster));
        }
        Ok(())
    }
}

/// Procedural COMMIT/ROLLBACK: ends the session's transaction in place.
pub struct EndHook {
    pub timer: Arc<timer::Timer>,
    pub hub: Arc<query::NotifyHub>,
    pub pid: i32,
    pub flags: Arc<Flags>,
    /// The session's armed `transaction_timeout` (shared with its Session).
    pub key: std::rc::Rc<std::cell::Cell<Option<timer::Key>>>,
    pub catalogs: Arc<Catalogs>,
    pub db: Oid,
    pub dbname: String,
    /// The last [`Self::committed`] ([`Catalogs::get_cached`]).
    pub last: CatalogCache,
}

impl query::XactEnd for EndHook {
    fn end(
        &self,
        x: &storage::Transaction,
        commit: bool,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
        start_time: i64,
    ) -> Result<Arc<CatalogSnapshot>, PgError> {
        if commit {
            let shared = x.shared_catalogs_changed();
            self.catalogs
                .commit_as(x, || x.restart(true, start_time), self.db, ddl, shared)?;
        } else {
            x.restart(false, start_time)?;
        }
        self.catalogs.get(self.db, &self.dbname)
    }

    fn committed(&self) -> Result<Arc<CatalogSnapshot>, PgError> {
        self.catalogs.get_cached(&self.last, self.db, &self.dbname)
    }

    fn poll_timeout(&self) {
        let due = *self.flags.stmt_deadline.lock().unwrap();
        if due.is_some_and(|d| d <= std::time::Instant::now()) {
            self.flags.fire_timeout();
        }
    }

    fn cancel_caught(&self) -> bool {
        let f = &self.flags;
        let ends_session = [&f.terminate, &f.xact_timeout, &f.client_gone];
        if ends_session.iter().any(|b| b.load(Ordering::SeqCst)) {
            return false;
        }
        f.cancel.store(false, Ordering::SeqCst);
        f.timeout.swap(false, Ordering::SeqCst)
    }

    // StartTransaction -> enable_timeout_after(TRANSACTION_TIMEOUT)
    fn started(&self, ms: i32) {
        if let Some(k) = self.key.take() {
            self.timer.cancel(k);
        }
        if ms > 0 {
            self.key.set(Some(arm_xact_timeout(
                &self.timer,
                &self.flags,
                &self.hub,
                self.pid,
                ms,
            )));
        }
    }
}

fn main() {
    let logger = Arc::new(elog::Logger::default());
    let args: Vec<String> = std::env::args().skip(1).collect();
    // main.c: standard options, before anything else
    if let Some(code) = cli::early(&args) {
        std::process::exit(code);
    }
    let fail = |e: PgError| {
        let mut e = e;
        e.severity = e.severity.max(Severity::Fatal);
        elog::Log::new(logger.clone(), "postmaster").log(&e);
        logger.flush();
        std::process::exit(1);
    };
    if args.first().is_some_and(|a| a == "--check") {
        cli::check(&args[1..]).unwrap_or_else(fail);
        return;
    }
    // postmaster.c: -C name anywhere in the arguments
    if let Some(i) = args
        .iter()
        .position(|a| a.starts_with("-C"))
        .filter(|_| args[0] != "--single")
    {
        let mut rest = args.clone();
        let var = rest.remove(i);
        let var = match &var[2..] {
            "" if i < rest.len() => rest.remove(i),
            v => v.to_string(),
        };
        cli::print_config(rest, &var).unwrap_or_else(fail);
        return;
    }
    // postgres.c main: the modes picked by the first argument
    if args.first().is_some_and(|a| a == "--boot") {
        let libraries = Arc::new(ext::Libraries::new(libraries()));
        if let Err(e) = bootstrap::main(&args[1..], libraries) {
            let mut e = e;
            e.severity = e.severity.max(Severity::Fatal);
            elog::Log::new(logger.clone(), "postmaster").log(&e);
            logger.flush();
            std::process::exit(1);
        }
        logger.flush();
        return;
    }
    // postgres.c main: --single is a standalone backend
    let single =
        (args.first().is_some_and(|a| a == "--single")).then(|| single::Opts::parse(&args[1..]));
    let args = match &single {
        Some(o) => o.server_args.clone(),
        None => args,
    };
    if let Err(e) = start(&logger, args, single) {
        elog::Log::new(logger.clone(), "postmaster").log(&e);
        logger.flush();
        std::process::exit(1);
    }
    logger.flush();
}

fn start(
    logger: &Arc<elog::Logger>,
    args: Vec<String>,
    single: Option<single::Opts>,
) -> Result<(), PgError> {
    let plog = elog::Log::new(logger.clone(), "postmaster");
    let log = |e: &PgError| plog.log(e);
    // Before any thread exists, so every thread inherits the blocked mask.
    use signals::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2};
    let signals = signals::Signals::block(&[SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGUSR1, SIGUSR2])
        .map_err(|e| {
            report!(
                Fatal,
                sqlstate::SUCCESSFUL_COMPLETION,
                "could not set up signal handlers: %s",
                e.to_string()
            )
        })?;
    let (data_dir, mut guc, binary_upgrade) = parse_args(args.into_iter())?;
    if let Some(d) = types::datetime::TzDb::find_share_dir() {
        guc.set_share_dir(d);
    }
    guc.select_config_files(&data_dir, "ferrogres")?;
    for m in guc.take_messages() {
        log(&m);
    }
    let fatal = |mut e: PgError| {
        e.severity = Severity::Fatal;
        e
    };
    // Config items only here (fail before recovery); the catalogs after it.
    classical::check(&guc, None, log)?;
    if pgarch::mode(&guc) != storage::xlogarchive::ARCHIVE_MODE_OFF
        && guc.enum_str("wal_level") == "minimal"
    {
        return Err(report!(
            Fatal,
            sqlstate::SUCCESSFUL_COMPLETION,
            "WAL archival cannot be enabled when \"wal_level\" is \"minimal\""
        ));
    }
    // the recovery_target* assign hooks' error, at any start
    walreceiver::recovery_targets(&guc)?;
    // secure_initialize(true): FATAL if it doesn't load
    let tls = tls::load(&guc, true)?;
    let (hba, ident) = match single {
        // a standalone backend has no client authentication
        Some(_) => (Some(single::trust()), None),
        None => load_auth_files(&guc, &log),
    };
    // postmaster.c: no way to connect without the hba file
    let Some(hba) = hba else {
        return Err(report!(
            Fatal,
            sqlstate::SUCCESSFUL_COMPLETION,
            "could not load %s",
            guc.str("hba_file")
        ));
    };
    // Before anything reads or writes the folder (postmaster.c
    // CreateDataDirLockFile after checkDataDir).
    // checkDataDir: files get the folder's group access, never other's
    if let Ok(m) = std::fs::metadata(&data_dir) {
        let group = m.permissions().mode() & 0o040 != 0;
        signals::set_umask(if group { 0o027 } else { 0o077 });
    }
    let lock = LockFile::create(&data_dir, &guc)?;
    // SysLogger_Start, after the lock file: the log goes to the collector's files
    logger.init(&guc, &data_dir)?;
    // postmaster.c PostmasterMain: "Remove old temporary files."
    storage::buffile::remove_temp_files(std::path::Path::new(&data_dir));
    let libraries = Arc::new(ext::Libraries::new(libraries()));
    // process_shared_preload_libraries: the postmaster defines the libraries'
    // parameters, so postmaster-context ones keep their startup value across
    // reloads (sessions clone this copy) and a reload logs the restart notice.
    for lib in guc::split_guc_list(guc.str("shared_preload_libraries"), b',').unwrap_or_default() {
        if query::funccmds::library_loadable(&libraries, &lib) {
            query::modules::load(&libraries, &mut guc, &lib);
        }
    }
    // xlog.c StartupXLOG: statistics survive only a clean shutdown
    let didcrash = {
        use storage::control::{ControlFile, DbState};
        let c = ControlFile::read(&storage::Smgr::new(&data_dir));
        c.is_ok_and(|c| !matches!(c.state, DbState::Shutdowned | DbState::ShutdownedInRecovery))
    };
    let catalogs = startup(&data_dir, &guc, &libraries, &log).map_err(fatal)?;
    classical::check(&guc, Some(&*catalogs.shared().map_err(fatal)?), log)?;
    test_faults(&catalogs.cluster);
    runtime_gucs(&mut guc, &data_dir, &catalogs.cluster.control);
    let port = guc.int("port") as u16;
    let procs = (0..guc.int("max_connections").max(1) as u32).collect();
    let shared = Arc::new(Shared {
        guc: RwLock::new(Arc::new(guc)),
        logger: logger.clone(),
        reloads: AtomicU64::new(0),
        sessions: Mutex::new(HashMap::new()),
        next_pid: AtomicI32::new((1 << 22) + std::process::id() as i32),
        procs: Mutex::new(procs),
        children: Default::default(),
        db: RwLock::new(catalogs),
        crashed: AtomicBool::new(false),
        checkpointing: Mutex::new(false),
        archiving: Mutex::new(()),
        shutting_down: AtomicBool::new(false),
        startup_exit: Default::default(),
        quit: AtomicBool::new(false),
        hub: Arc::new(query::NotifyHub::default()),
        ext_shared: Default::default(),
        stats: Arc::new(query::pgstat::StatsHub::default()),
        autovac: Mutex::new(Vec::new()),
        libraries,
        timer: timer::Timer::start(),
        hba: RwLock::new(Arc::new(hba)),
        ident: RwLock::new(Arc::new(ident.unwrap_or_default())),
        mock_nonce: {
            let mut n = [0; 32];
            let _ = types::uuid::strong_random(&mut n);
            n
        },
        binary_upgrade,
        tls: RwLock::new(tls),
    });
    let now = std::time::SystemTime::now();
    query::pgstat::StatsHub::set_time(&shared.stats.conf_load, now);
    query::pgstat::StatsHub::set_time(&shared.stats.postmaster_start, std::time::SystemTime::now());
    // pgstat_restore_stats: the file a clean shutdown left (none after a crash)
    {
        let slots = shared.cluster().slots.list();
        let exists = |n: &str| slots.iter().any(|s| s.name() == n);
        if let Some(e) = shared
            .stats
            .read_file(std::path::Path::new(&data_dir), didcrash, exists)
        {
            log(&e);
        }
    }
    slot_hooks(&shared);
    // shmem_startup_hook of the preloaded libraries
    if server_hooks(&shared, true, &log).is_err() {
        return Err(report!(
            Fatal,
            sqlstate::SUCCESSFUL_COMPLETION,
            "startup failed in a preloaded library"
        ));
    }
    {
        let shared = shared.clone();
        spawn_session(move || checkpointer(&shared));
    }
    {
        let shared = shared.clone();
        spawn_session(move || walwriter(&shared));
    }
    if let Some(o) = single {
        shared.cluster().set_standalone();
        return single::run(shared, lock, o);
    }
    // postmaster.c / launcher.c ApplyLauncherRegister: neither in binary upgrade mode
    if !binary_upgrade {
        let (a, l) = (shared.clone(), shared.clone());
        spawn_session(move || autovacuum::launcher(a));
        spawn_session(move || logrep::launcher(l));
    }
    // the startup process of a standby / archive recovery
    if shared.cluster().in_recovery() {
        let (s, l) = (shared.clone(), shared.clone());
        spawn_session(move || walreceiver::startup(s));
        spawn_session(move || slotsync::launcher(l));
    }
    // postmaster.c PgArchStartupAllowed (no standby: archive_mode on or always)
    let mode = pgarch::mode(&shared.guc());
    if mode == storage::xlogarchive::ARCHIVE_MODE_ALWAYS
        || mode != storage::xlogarchive::ARCHIVE_MODE_OFF && !shared.cluster().in_recovery()
    {
        let (shared, dir) = (shared.clone(), data_dir.clone());
        spawn_session(move || pgarch::archiver(shared, &dir));
    }

    let mut threads = Vec::new();
    for addr in list(shared.guc().str("listen_addresses")) {
        // "*" means every IPv4 and IPv6 address.
        let hosts = if addr == "*" {
            vec!["0.0.0.0", "::"]
        } else {
            vec![addr]
        };
        for h in hosts {
            let Ok(addrs) = (h, port).to_socket_addrs() else {
                eprintln!("WARNING:  could not translate host name \"{h}\"");
                continue;
            };
            for a in addrs {
                let fam = if a.is_ipv4() { "IPv4" } else { "IPv6" };
                match TcpListener::bind(a) {
                    Ok(l) => {
                        log(&report!(
                            Log,
                            sqlstate::SUCCESSFUL_COMPLETION,
                            "listening on %s address \"%s\", port %d",
                            fam,
                            a.ip().to_string(),
                            port
                        ));
                        let shared = shared.clone();
                        threads.extend(errors::stack::spawn_server_thread(
                            "accept",
                            || {},
                            move || accept_tcp(l, shared),
                        ));
                    }
                    // ponytail: %m messages go out unformatted until the errors crate renders %m.
                    Err(e) => eprintln!("LOG:  could not bind {fam} address \"{}\": {e}", a.ip()),
                }
            }
        }
    }
    let mut socket_files = Vec::new();
    let guc = shared.guc();
    let dirs: Vec<&str> = list(guc.str("unix_socket_directories")).collect();
    for &dir in &dirs {
        let path = Path::new(dir).join(format!(".s.PGSQL.{port}"));
        let l = match bind_unix(&path) {
            Ok(l) => l,
            Err(e) => {
                eprintln!(
                    "LOG:  could not bind Unix address \"{}\": {e}",
                    path.display()
                );
                log(&report!(
                    Warning,
                    sqlstate::WARNING,
                    "could not create Unix-domain socket in directory \"%s\"",
                    dir
                ));
                continue;
            }
        };
        if let Err(e) = setup_af_unix(&path, &guc) {
            log(&e);
            drop(l);
            let _ = std::fs::remove_file(&path);
            log(&report!(
                Warning,
                sqlstate::WARNING,
                "could not create Unix-domain socket in directory \"%s\"",
                dir
            ));
            continue;
        }
        log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "listening on Unix socket \"%s\"",
            path.display().to_string()
        ));
        socket_files.push(path);
        let shared = shared.clone();
        threads.extend(errors::stack::spawn_server_thread(
            "accept",
            || {},
            move || accept_unix(l, shared),
        ));
    }
    if socket_files.is_empty() && !dirs.is_empty() {
        return Err(report!(
            Fatal,
            sqlstate::SUCCESSFUL_COMPLETION,
            "could not create any Unix-domain sockets"
        ));
    }
    if threads.is_empty() {
        return Err(report!(
            Fatal,
            sqlstate::SUCCESSFUL_COMPLETION,
            "no socket created for listening"
        ));
    }

    write_opts_file(&data_dir, &log);
    pm_status(&shared, &lock);
    // (a standby's startup thread says when it takes connections)
    if !shared.cluster().in_recovery() {
        log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "database system is ready to accept connections"
        ));
    }
    // postmaster.c process_pm_shutdown_request: SIGTERM smart, SIGINT
    // fast, SIGQUIT immediate; a later, more immediate one wins.
    let mut smart = false;
    loop {
        match signals.wait() {
            Ok(SIGUSR2) => {
                let restarted = crash_restart(&shared, &data_dir, &lock);
                slot_hooks(&shared);
                if !restarted {
                    for f in &socket_files {
                        let _ = std::fs::remove_file(f);
                    }
                    drop(lock);
                    shared.logger.flush();
                    std::process::exit(1);
                }
            }
            Ok(SIGHUP) => reload(&shared),
            // pg_ctl logrotate / pg_ctl promote leave a file behind
            Ok(SIGUSR1) => {
                // PMSIGNAL_BEGIN_HOT_STANDBY
                pm_status(&shared, &lock);
                // CheckLogrotateSignal
                if std::fs::remove_file(data_dir.join("logrotate")).is_ok() {
                    shared.logger.rotate();
                }
                // CheckPromoteSignal: the startup thread looks for the file
                let c = shared.cluster();
                if c.in_recovery() && data_dir.join(storage::standby::PROMOTE_SIGNAL).exists() {
                    c.recovery.promote.store(true, Ordering::SeqCst);
                    c.recovery.wake();
                }
            }
            Ok(SIGTERM) if !smart => {
                smart = true;
                log_msg(&shared, "received smart shutdown request");
                lock.set_status("stopping");
                // connsAllowed = false
                shared.shutting_down.store(true, Ordering::SeqCst);
                let shared = shared.clone();
                // Waits for the clients to leave, then SIGTERMs us again.
                // ponytail: polls; a condvar on `sessions` if it matters.
                thread::spawn(move || {
                    while clients(&shared) > 0 {
                        thread::sleep(Duration::from_millis(100));
                    }
                    signals::raise(SIGTERM);
                });
            }
            Ok(SIGTERM) => {
                if clients(&shared) == 0 {
                    break shutdown(&shared, &socket_files, lock, false);
                }
            }
            Ok(SIGQUIT) => immediate_shutdown(&shared, &socket_files, lock),
            // SIGINT, or the startup thread's end: shutdown at its recovery
            // target (exit code 3), failure (1: the postmaster exits)
            Ok(_) => match shared.startup_exit.load(Ordering::SeqCst) {
                1 => {
                    for f in &socket_files {
                        let _ = std::fs::remove_file(f);
                    }
                    drop(lock);
                    shared.logger.flush();
                    std::process::exit(1);
                }
                3 => break shutdown(&shared, &socket_files, lock, false),
                _ => break shutdown(&shared, &socket_files, lock, true),
            },
            Err(_) => break,
        }
    }
    Ok(())
}

/// The lock file's status once the sockets are up: `ready` (pg_ctl -w
/// returns), but in recovery only once hot standby takes connections
/// (the startup thread's SIGUSR1), or `standby` without hot standby.
// matches src/backend/postmaster/postmaster.c PM_STATUS_READY, PM_STATUS_STANDBY
fn pm_status(shared: &Shared, lock: &LockFile) {
    let c = shared.cluster();
    if !c.in_recovery() {
        lock.set_status("ready   ");
    } else if !shared.guc().bool("hot_standby") {
        lock.set_status("standby ");
    } else if c.recovery.consistent.load(Ordering::SeqCst) {
        lock.set_status("ready   ");
    }
}

/// postmaster.c CreateOptsFile: `postmaster.opts`, the program and its
/// arguments, which `pg_ctl restart` starts the server with again.
fn write_opts_file(data_dir: &Path, log: &dyn Fn(&PgError)) {
    const NAME: &str = "postmaster.opts";
    let exe =
        std::env::current_exe().map_or_else(|_| "ferrogres".into(), |p| p.display().to_string());
    let line: String = std::env::args()
        .skip(1)
        .map(|a| format!(" \"{a}\""))
        .collect();
    if let Err(e) = std::fs::write(data_dir.join(NAME), format!("{exe}{line}\n")) {
        let (code, m) = storage::smgr::file_error(&e);
        log(&PgError::new(
            Severity::Log,
            code,
            "could not write file \"%s\": %m",
            errors::args![NAME, m],
        ));
    }
}

pub(crate) fn log_msg(shared: &Shared, m: &'static str) {
    shared.logger.log_as(
        "postmaster",
        &PgError::new(Severity::Log, sqlstate::SUCCESSFUL_COMPLETION, m, vec![]),
    );
}

/// Client sessions still connected (autovacuum workers don't count).
fn clients(shared: &Shared) -> usize {
    // CountChildren(B_BACKEND): database walsenders don't count
    let walsnds: Vec<i32> = (shared.cluster().walsnds.list().iter())
        .map(|w| w.pid)
        .collect();
    let s = shared.sessions.lock().unwrap();
    (s.iter())
        .filter(|(pid, h)| !h.autovacuum && !walsnds.contains(pid))
        .count()
}

/// postmaster.c process_pm_reload_request: reread the config files (the
/// postmaster's copy logs what changed and what needs a restart); each
/// session rereads them at its next command.
fn reload(shared: &Shared) {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);

    log_msg(shared, "received SIGHUP, reloading configuration files");
    let mut g = (*shared.guc()).clone();
    let _ = g.process_config_file(Context::Sighup);
    shared.logger.reload(&g);
    shared.cluster().reload_wal_settings(wal_settings(&g));
    shared.cluster().set_io_workers(io_workers(&g));
    (shared.cluster().syncrep).set_config(walsender::sync_rep_config(&g));
    standby_slots_setting(shared, &g);
    for m in g.take_messages() {
        log(&m);
    }
    // hba lines refused without ferrogres.allow_classical_crypto keep
    // the old file, like a parse error does
    let (hba, ident) = load_auth_files(&g, &log);
    let hba = hba.filter(|h| {
        let items = auth::classical_hba_items(h);
        if items.is_empty() || g.bool("ferrogres.allow_classical_crypto") {
            return true;
        }
        log(&classical::refused(items, Severity::Log));
        false
    });
    match hba {
        Some(h) => *shared.hba.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(h),
        None => log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s was not reloaded",
            g.str("hba_file")
        )),
    }
    match ident {
        Some(i) => *shared.ident.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(i),
        None => log(&report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s was not reloaded",
            g.str("ident_file")
        )),
    }
    // SSL: classical settings refused without the flag, like hba lines;
    // a failed load keeps the old configuration
    let items: Vec<String> = tls::classical_items(&g).into_iter().map(|i| i.1).collect();
    let loaded = if !items.is_empty() && !g.bool("ferrogres.allow_classical_crypto") {
        Err(classical::refused(items, Severity::Log))
    } else {
        tls::load(&g, false)
    };
    match loaded {
        Ok(t) => *shared.tls.write().unwrap_or_else(|e| e.into_inner()) = t,
        Err(mut e) => {
            e.severity = Severity::Log;
            log(&e);
            // be_tls_init: the ssl_sni setting no longer matches the one in use
            if let Some(t) = shared.tls().filter(|t| t.sni != g.bool("ssl_sni")) {
                log(&PgError::new(
                    Severity::Warning,
                    sqlstate::CONFIG_FILE_ERROR,
                    if t.sni {
                        "SSL configuration not reloaded, SNI remains on"
                    } else {
                        "SSL configuration not reloaded, SNI remains off"
                    },
                    vec![],
                )
                .detail(
                    "The SSL configuration failed to reload; the previous configuration and SNI state will remain active.",
                    vec![],
                ));
            }
            log_msg(shared, "SSL configuration was not reloaded");
        }
    }
    *shared.guc.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(g);
    query::pgstat::StatsHub::set_time(&shared.stats.conf_load, std::time::SystemTime::now());
    shared.reloads.fetch_add(1, Ordering::SeqCst);
}

/// Immediate shutdown (SIGQUIT): no checkpoint, the next start runs crash
/// recovery. Sessions just end with the process.
fn immediate_shutdown(shared: &Shared, socket_files: &[PathBuf], lock: LockFile) -> ! {
    log_msg(shared, "received immediate shutdown request");
    lock.set_status("stopping");
    shared.shutting_down.store(true, Ordering::SeqCst);
    // Nothing reaches the disk from here on (as after a PANIC).
    shared.cluster().smgr.stop();
    shared.quit.store(true, Ordering::SeqCst);
    end_sessions(shared, true);
    for f in socket_files {
        let _ = std::fs::remove_file(f);
    }
    log_msg(shared, "database system is shut down");
    drop(lock);
    shared.logger.flush();
    std::process::exit(0);
}

/// The extension libraries linked into this build, by Cargo feature. An
/// extension crate on the public API (crates/ext) is added here the same
/// way contrib is: an optional dependency, a feature, one line.
fn libraries() -> Vec<ext::Library> {
    let lists: &[&[ext::Library]] = &[
        &[plpgsql::LIBRARY],
        #[cfg(feature = "contrib")]
        contrib::LIBRARIES,
    ];
    lists.concat()
}

/// The WAL settings (xlog.c's GUC variables) as of `guc`; a reload applies
/// the SIGHUP ones (`Cluster::reload_wal_settings`).
fn wal_settings(guc: &Guc) -> storage::xlog::WalSettings {
    storage::xlog::WalSettings {
        max_wal_size_mb: guc.int("max_wal_size") as u64,
        min_wal_size_mb: guc.int("min_wal_size") as u64,
        wal_keep_size_mb: guc.int("wal_keep_size") as u64,
        max_slot_wal_keep_size_mb: guc.int("max_slot_wal_keep_size") as i64,
        idle_slot_timeout_secs: guc.int("idle_replication_slot_timeout") as u32,
        completion_target: guc.real("checkpoint_completion_target"),
        recycle: guc.bool("wal_recycle"),
        archive_mode: pgarch::mode(guc),
        sync_method: storage::xlog::wal_sync_method(guc.enum_str("wal_sync_method")),
    }
}

/// I/O worker threads for read streams: `io_max_workers`, none for
/// `io_method=sync` (storage's `aio` module).
fn io_workers(guc: &Guc) -> usize {
    match guc.enum_str("io_method") {
        "sync" => 0,
        _ => guc.int("io_max_workers").max(1) as usize,
    }
}

/// `StartupXLOG` (crash recovery if needed) on `data_dir` and the state the
/// server keeps of it: the cluster and template1's catalogs.
fn startup(
    data_dir: &Path,
    guc: &Guc,
    libraries: &Arc<ext::Libraries>,
    log: &dyn Fn(&PgError),
) -> Result<Arc<Catalogs>, PgError> {
    let wal = wal_settings(guc);
    let nbuffers = guc.int("shared_buffers").max(16) as usize;
    log_interrupted(data_dir, guc, log);
    let recovery = walreceiver::signal_file(data_dir);
    storage::backup::read_backup_label(&storage::Smgr::new(data_dir), &mut |m| log(&m))?;
    // xlog.c StartupXLOG: DeleteAllExportedSnapshotFiles
    query::snapmgr::delete_all(&storage::Smgr::new(data_dir));
    let cluster = Arc::new(match recovery {
        Some(standby) => Cluster::open_recovery(data_dir, wal, nbuffers, standby)?,
        None => Cluster::startup(data_dir, wal, nbuffers, &mut |m| log(&m))?,
    });
    let wal_level = match guc.enum_str("wal_level") {
        "minimal" => 0,
        "replica" => 1,
        _ => 2,
    };
    // slot.c RestoreSlotFromDisk: slots need wal_level replica
    if wal_level == 0
        && let Some(s) = cluster.slots.list().first()
    {
        let m = match s.database() {
            0 => "physical replication slot \"%s\" exists, but \"wal_level\" < \"replica\"",
            _ => "logical replication slot \"%s\" exists, but \"wal_level\" < \"replica\"",
        };
        let e = PgError::new(
            Severity::Fatal,
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            m,
            errors::args![s.name()],
        );
        return Err(e.hint("Change \"wal_level\" to be \"replica\" or higher.", vec![]));
    }
    cluster.startup_logical_decoding(wal_level);
    cluster.set_max_locks_per_transaction(guc.int("max_locks_per_transaction"));
    cluster.set_io_workers(io_workers(guc));
    cluster.set_wal_log_hints(guc.bool("wal_log_hints"));
    cluster.syncrep.set_config(walsender::sync_rep_config(guc));
    // ponytail: the fd cache is per process, not per session; set after
    // recovery, which runs with the default
    cluster
        .smgr
        .set_max_files(guc.int("max_files_per_process") as usize);
    cluster.set_max_prepared_xacts(guc.int("max_prepared_transactions"))?;
    if recovery.is_none() {
        cluster.set_track_commit_timestamp(guc.bool("track_commit_timestamp"))?;
        cluster.report_parameters([
            wal_level,
            guc.bool("wal_log_hints") as u32,
            guc.int("max_connections") as u32,
            guc.int("max_worker_processes") as u32,
            guc.int("max_wal_senders") as u32,
            guc.int("max_prepared_transactions") as u32,
            guc.int("max_locks_per_transaction") as u32,
            guc.bool("track_commit_timestamp") as u32,
        ])?;
        cluster.end_of_startup_logical_status(&mut |m| log(&m))?;
        // matches xlog.c StartupXLOG: the control file says DB_IN_PRODUCTION from
        // the end of startup, not from the first WAL write
        cluster.insert_lsn()?;
    }
    let load = |name: &str| CatalogSnapshot::load_with(&cluster, name, libraries.clone());
    let template1 = Arc::new(load("template1")?);
    // restored prepared transactions' SIREAD locks name relations by OID
    for db in cluster.restored_predicate_dbs() {
        let Some(name) = template1.database(db).map(|d| d.datname.clone()) else {
            continue;
        };
        let cat = load(&name)?;
        let by_oid: HashMap<Oid, Oid> = (cat.rows.class.iter())
            .filter(|r| r.relfilenode != 0)
            .map(|r| (r.oid, r.relfilenode))
            .collect();
        cluster.map_restored_predicate_locks(db, &|o| by_oid.get(&o).copied());
    }
    Ok(Arc::new(Catalogs {
        cluster,
        libraries: libraries.clone(),
        map: RwLock::new(storage::FastMap::from_iter([(template1.db.oid, template1)])),
        generation: AtomicU64::new(0),
        committing: Mutex::new(()),
    }))
}

/// StartupXLOG's report of a control file that isn't marked shut down
/// (xlog.c, `switch (ControlFile->state)`): when the server was last up, in
/// `log_timezone`. Recovery's own message follows.
fn log_interrupted(data_dir: &Path, guc: &Guc, log: &dyn Fn(&PgError)) {
    use storage::control::{ControlFile, DbState};
    let Ok(c) = ControlFile::read(&storage::Smgr::new(data_dir)) else {
        return; // recovery reports it
    };
    // xlog.c str_time
    let time = || {
        let tz = (guc.tzdb()).and_then(|d| d.tzset(guc.str("log_timezone")));
        let tm = tz
            .and_then(|z| z.localtime(c.time))
            .or_else(|| types::datetime::tz::gmtime(c.time));
        let Some(t) = tm else { return String::new() };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
            t.year + 1900,
            t.mon + 1,
            t.mday,
            t.hour,
            t.min,
            t.sec,
            t.zone.unwrap_or_default()
        )
    };
    let msg = match c.state {
        DbState::Shutdowning => "database system shutdown was interrupted; last known up at %s",
        DbState::InProduction => "database system was interrupted; last known up at %s",
        _ => return,
    };
    log(&PgError::new(
        Severity::Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        msg,
        vec![time().into()],
    ));
}

/// Tests' fault injection (only with the `injection-points` feature: release
/// binaries read no `FERROGRES_TEST_*`): `FERROGRES_TEST_FAIL_FSYNC=<file>` (relative to
/// the data folder) makes the first fsync of that file fail with EIO
/// ([`storage::Smgr::fail_once`]). Not a setting: only tests set it.
fn test_faults(c: &Cluster) {
    // `FERROGRES_TEST_INJECT=name=action,...` (storage::injection)
    #[cfg(feature = "injection-points")]
    if let Ok(v) = std::env::var("FERROGRES_TEST_INJECT") {
        for (n, a) in v.split(',').filter_map(|p| p.split_once('=')) {
            c.injection_attach(n, a);
        }
    }
    #[cfg(feature = "injection-points")]
    if let Ok(path) = std::env::var("FERROGRES_TEST_FAIL_FSYNC") {
        c.smgr.fail_once(&path, true);
    }
    test_disk_full(c);
}

/// `FERROGRES_TEST_DISK_FULL=<file>`: while that file exists the disk
/// is full ([`storage::Smgr::disk_full_while`]). Applies once startup
/// (and its recovery) is done, again after a crash restart.
fn test_disk_full(c: &Cluster) {
    #[cfg(not(feature = "injection-points"))]
    let _ = c;
    #[cfg(feature = "injection-points")]
    if let Some(p) = std::env::var_os("FERROGRES_TEST_DISK_FULL") {
        c.smgr.disk_full_while(p.into());
    }
}

/// The postmaster's crash cycle (postmaster.c HandleChildCrash, then
/// PostmasterStateMachine from PM_WAIT_BACKENDS to a new startup): a PANIC
/// stopped the WAL, so end every session, drop the cluster without a
/// checkpoint, run crash recovery on the folder and accept connections
/// again. `false`: the server must exit (restart_after_crash off, a session
/// recovery failed).
fn crash_restart(shared: &Shared, data_dir: &Path, lock: &LockFile) -> bool {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);

    let msg = |m: &'static str| {
        log(&PgError::new(
            Severity::Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            m,
            vec![],
        ))
    };
    msg("terminating any other active server processes");
    let old = shared.cluster();
    old.walsnds
        .stop
        .store(walsender::STOP_NOW, Ordering::SeqCst);
    old.wal_wakeup().wake();
    if !end_sessions(shared, true) {
        return false;
    }
    if !shared.guc().bool("restart_after_crash") {
        msg("shutting down because \"restart_after_crash\" is off");
        return false;
    }
    msg("all server processes terminated; reinitializing");
    if shared.guc().bool("remove_temp_files_after_crash") {
        storage::buffile::remove_temp_files(data_dir);
    }
    // Stock reinitializes shared memory: no statistics (xlog.c StartupXLOG
    // calls pgstat_discard_stats after a crash), no NOTIFY queue or
    // listeners, no extension shared state.
    shared.stats.discard_all();
    shared.hub.reset();
    shared
        .ext_shared
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let new = match startup(data_dir, &shared.guc(), &shared.libraries, &log) {
        Ok(c) => c,
        Err(mut e) => {
            e.severity = Severity::Log;
            log(&e);
            msg("shutting down due to startup process failure");
            return false;
        }
    };
    drop(old);
    test_disk_full(&new.cluster);
    *shared.db.write().unwrap_or_else(|e| e.into_inner()) = new;
    shared.crashed.store(false, Ordering::SeqCst);
    lock.set_status("ready   ");
    msg("database system is ready to accept connections");
    true
}

/// A PANIC: refuse new connections and have the main thread run
/// [`crash_restart`] (once).
///
/// `proc`/`pid`: who PANICked. Stock's PANIC abort()s the process, so the
/// postmaster logs LogChildExit's "terminated by signal 6: Aborted" for it.
pub fn crash(shared: &Shared, proc: &str, pid: i32) {
    crash_by(shared, proc, pid, 6)
}

/// [`crash`] as if `proc`/`pid` died of signal `signo` (3, 6 or 9).
pub fn crash_by(shared: &Shared, proc: &str, pid: i32, signo: i32) {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);

    // Nothing the crashed cluster holds reaches the disk from here on: no
    // commit after a PANIC, no old page written over a replayed one.
    shared.cluster().smgr.stop();
    if !shared.crashed.swap(true, Ordering::SeqCst) {
        // pgstat_get_crashed_backend_activity: its last query, idle or not
        let running = (shared.stats.backends().into_iter())
            .find(|(p, b)| *p == pid && !b.query.is_empty())
            .map(|(_, b)| b.query);
        let mut e = report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s (PID %d) was terminated by signal %d: %s",
            proc,
            pid,
            signo,
            // glibc's strsignal
            match signo {
                3 => "Quit",
                9 => "Killed",
                _ => "Aborted",
            }
        );
        if let Some(q) = running {
            e = e.detail("Failed process was running: %s", vec![q.into()]);
        }
        log(&e);
        signals::raise(signals::SIGUSR2);
    }
}

/// Flag every session to end with a FATAL and wait for them
/// (PM_WAIT_BACKENDS). `false` if some didn't end within 5 seconds.
/// `walsenders` false: database walsenders (B_WAL_SENDER) stay; a fast
/// shutdown stops them after the shutdown checkpoint.
fn end_sessions(shared: &Shared, walsenders: bool) -> bool {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);
    let skip: Vec<i32> = match walsenders {
        true => vec![],
        false => (shared.cluster().walsnds.list().iter())
            .map(|w| w.pid)
            .collect(),
    };
    let left = || {
        let m = shared.sessions.lock().unwrap();
        m.keys().any(|pid| !skip.contains(pid))
    };
    for (pid, h) in shared.sessions.lock().unwrap().iter() {
        if !skip.contains(pid) {
            terminate(h);
        }
    }
    // Stock SIGKILLs backends still running after 5 s (postmaster.c
    // PM_WAIT_BACKENDS, SIGKILL_CHILDREN_AFTER_SECS). Threads can't be
    // killed: shut down the stuck session's socket so a blocked write
    // returns, and abandon whatever still doesn't end (it holds only the
    // old, fenced cluster).
    let wait = |secs: u64| {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while left() {
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(10));
        }
        true
    };
    if !wait(5) {
        for (pid, h) in shared.sessions.lock().unwrap().iter() {
            if !skip.contains(pid) {
                (h.kill)();
            }
        }
        if !wait(1) {
            log(&PgError::new(
                Severity::Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "abandoning sessions that did not end",
                vec![],
            ));
            (shared.sessions.lock().unwrap()).retain(|pid, _| skip.contains(pid));
        }
    }
    true
}

/// What slot invalidation at a checkpoint needs from us
/// ([`storage::slot::SlotHooks`]): the log, SIGTERM to the session
/// holding a slot, and `-b`.
fn slot_hooks(shared: &Arc<Shared>) {
    standby_slots_setting(shared, &shared.guc());
    let logger = shared.logger.clone();
    let weak = Arc::downgrade(shared);
    shared.cluster().slots.set_hooks(storage::slot::SlotHooks {
        log: Box::new(move |e| elog::Log::new(logger.clone(), "checkpointer").log(&e)),
        terminate: Box::new(move |pid| {
            let Some(sh) = weak.upgrade() else { return };
            if let Some(h) = sh.sessions.lock().unwrap().get(&pid) {
                terminate(h);
                return;
            }
            // a physical walsender (not a session)
            let cluster = sh.cluster();
            cluster.walsnds.update(pid, |w| w.terminate = true);
            cluster.wal_wakeup().wake();
        }),
        binary_upgrade: shared.binary_upgrade,
    });
}

/// `synchronized_standby_slots` for sessions waiting mid-statement.
fn standby_slots_setting(shared: &Shared, g: &Guc) {
    let v = g.str("synchronized_standby_slots").to_string();
    *shared.cluster().slots.standby_slots.lock().unwrap() = v;
}

/// SIGTERM to a session: it ends with a FATAL.
fn terminate(h: &Handle) {
    h.flags.terminate.store(true, Ordering::SeqCst);
    h.flags.cancel.store(true, Ordering::SeqCst);
    (h.wake)();
}

/// `postmaster.pid` (miscinit.c CreateLockFile, AddToDataDirLockFile):
/// pid, data dir, start time, port, socket dir, listen address, shared
/// memory key, status. Taken before the folder is touched and removed
/// only after the last write, so two servers never use a folder at once.
struct LockFile {
    path: PathBuf,
    /// The lines before the status.
    head: String,
}

impl LockFile {
    fn create(data_dir: &Path, guc: &Guc) -> Result<LockFile, PgError> {
        const NAME: &str = "postmaster.pid";
        let path = data_dir.join(NAME);
        let io_err = |msg: &'static str, e: &io::Error| {
            let (code, m) = storage::smgr::file_error(e);
            PgError::new(Severity::Fatal, code, msg, errors::args![NAME, m])
        };
        let me = std::process::id() as i32;
        let mut tries = 0;
        let file = loop {
            tries += 1;
            let e = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(f) => break f,
                Err(e) => e,
            };
            if !matches!(
                e.kind(),
                io::ErrorKind::AlreadyExists | io::ErrorKind::PermissionDenied
            ) || tries > 100
            {
                return Err(io_err("could not create lock file \"%s\": %m", &e));
            }
            let body = match std::fs::read_to_string(&path) {
                Ok(b) => b,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io_err("could not read lock file \"%s\": %m", &e)),
            };
            if body.is_empty() {
                return Err(report!(
                    Fatal,
                    sqlstate::LOCK_FILE_EXISTS,
                    "lock file \"%s\" is empty",
                    NAME
                )
                .hint(
                    "Either another server is starting, or the lock file is the remnant of a previous server startup crash.",
                    vec![],
                ));
            }
            // A negative pid is a standalone backend's.
            let Some(other) = (body.lines().next())
                .and_then(|l| l.trim().parse::<i32>().ok())
                .map(i32::abs)
                .filter(|&p| p > 0)
            else {
                return Err(report!(
                    Fatal,
                    sqlstate::INTERNAL_ERROR,
                    "bogus data in lock file \"%s\": \"%s\"",
                    NAME,
                    body
                ));
            };
            // Our own pid or our parent's: a leftover from before a
            // reboot, its pid now reused.
            if other != me
                && other as u32 != std::os::unix::process::parent_id()
                && signals::process_alive(other)
            {
                return Err(report!(
                    Fatal,
                    sqlstate::LOCK_FILE_EXISTS,
                    "lock file \"%s\" already exists",
                    NAME
                )
                .hint(
                    "Is another postmaster (PID %d) running in data directory \"%s\"?",
                    errors::args![other, data_dir.display().to_string()],
                ));
            }
            if let Err(e) = std::fs::remove_file(&path) {
                return Err(io_err("could not remove old lock file \"%s\": %m", &e).hint(
                    "The file seems accidentally left over, but it could not be removed. Please remove the file by hand and try again.",
                    vec![],
                ));
            }
        };
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let head = format!(
            "{me}\n{}\n{started}\n{}\n{}\n{}\n{:>10}\t{:>10}\n",
            data_dir.display(),
            guc.int("port"),
            list(guc.str("unix_socket_directories"))
                .next()
                .unwrap_or(""),
            list(guc.str("listen_addresses")).next().unwrap_or(""),
            0,
            0
        );
        let lock = LockFile { path, head };
        lock.write(file, "starting");
        Ok(lock)
    }

    /// The status line (`PM_STATUS_*`, all 8 bytes long).
    fn set_status(&self, status: &str) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&self.path) {
            self.write(f, status);
        }
    }

    /// Overwrite in place, never truncating: a server killed mid-update
    /// must not leave an empty lock file, which blocks every later start.
    fn write(&self, mut f: std::fs::File, status: &str) {
        use std::io::Write;
        let _ = f.write_all(format!("{}{status}\n", self.head).as_bytes());
    }
}

/// The lock file's status line (`AddToDataDirLockFile(LOCK_FILE_LINE_PM_STATUS)`,
/// 8 bytes) from outside the postmaster thread.
pub(crate) fn pm_status_file(data_dir: &Path, status: &str) {
    use std::io::{Seek, SeekFrom, Write};
    let path = data_dir.join("postmaster.pid");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Some(at) = text.len().checked_sub(status.len() + 1) else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&path) {
        let _ = f
            .seek(SeekFrom::Start(at as u64))
            .and_then(|_| f.write_all(status.as_bytes()));
    }
}

/// Removed however we exit (`UnlinkLockFiles` at `proc_exit`), a FATAL
/// at startup included.
impl Drop for LockFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Fast shutdown (postmaster.c pmdie SIGINT, then PM_WAIT_BACKENDS and
/// the checkpointer's ShutdownXLOG), or the end of a smart one (`fast`
/// false: the clients are gone): refuse new connections, end every
/// session with a FATAL and wait for them, write the shutdown checkpoint,
/// then remove the sockets and, last (on drop), the lock file. If a
/// session didn't end, the lock file stays: the process is gone once we
/// return, and the next server finds the file stale.
/// The preloaded libraries' [`ext::hooks::ServerHook`]s: `startup` or
/// shutdown, with the server's settings and the extensions' shared state.
fn server_hooks(shared: &Shared, startup: bool, log: &dyn Fn(&PgError)) -> Result<(), ()> {
    let mut g = (*shared.guc()).clone();
    let libs = guc::split_guc_list(g.str("shared_preload_libraries"), b',').unwrap_or_default();
    for lib in libs {
        if query::funccmds::library_loadable(&shared.libraries, &lib) {
            query::modules::load(&shared.libraries, &mut g, &lib);
        }
    }
    let hooks = query::modules::server_hooks(&shared.libraries, &g);
    if hooks.is_empty() {
        return Ok(());
    }
    let mut session = query::Session::new(0);
    session.ext_shared = shared.ext_shared.clone();
    let cx = query::modules::SessionCx {
        session: &session,
        guc: &g,
        role: 0,
        database: 0,
    };
    let dir = shared.cluster().smgr.root().to_path_buf();
    for h in hooks {
        let r = match startup {
            true => h.startup(&cx, &dir),
            false => h.shutdown(&cx, &dir),
        };
        if let Err(e) = ext::host::host_result(r) {
            log(&e);
            // a FATAL error of a startup hook stops the server
            if startup && e.severity == errors::Severity::Fatal {
                return Err(());
            }
        }
    }
    Ok(())
}

fn shutdown(shared: &Shared, socket_files: &[PathBuf], lock: LockFile, fast: bool) {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);

    if fast {
        log_msg(shared, "received fast shutdown request");
        log_msg(shared, "aborting any active transactions");
    }
    lock.set_status("stopping");
    // Set before the sweep: a session registering now either is in the
    // map we sweep or sees the flag (session.rs).
    shared.shutting_down.store(true, Ordering::SeqCst);
    let mut ended = end_sessions(shared, false);
    // WalSndInitStopping: idle walsenders leave (HandleWalSndInitStopping:
    // a database walsender not streaming ends like on SIGTERM), streaming
    // ones go on
    let cluster = shared.cluster();
    let walsnd_stop = |level| {
        cluster.walsnds.stop.store(level, Ordering::SeqCst);
        cluster.wal_wakeup().wake();
    };
    walsnd_stop(walsender::STOP_INIT);
    let streaming = |w: &storage::slot::WalSnd| matches!(w.state, "catchup" | "streaming");
    let idle: Vec<i32> = (cluster.walsnds.list().iter())
        .filter(|w| !streaming(w))
        .map(|w| w.pid)
        .collect();
    for (pid, h) in shared.sessions.lock().unwrap().iter() {
        if idle.contains(pid) {
            terminate(h);
        }
    }
    // WalSndWaitStopping: no walsender writes WAL after the checkpoint
    while cluster.walsnds.list().iter().any(streaming) {
        thread::sleep(Duration::from_millis(10));
    }
    // A standby: replay stops, then a shutdown restartpoint.
    let rec = &cluster.recovery;
    let standby = cluster.in_recovery();
    if standby {
        rec.stop.store(true, Ordering::SeqCst);
        rec.wake();
        while !rec.ended.load(Ordering::SeqCst) || rec.walrcv.lock().unwrap().is_some() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    // The shutdown checkpoint, so stock can open the folder.
    let mut stopped = shared.checkpointing.lock().unwrap();
    *stopped = true;
    shared.stats.count_shutdown_checkpoint();
    let done = match standby && cluster.in_recovery() {
        true => cluster.restartpoint(true),
        false => shared.cluster().shutdown(),
    };
    if let Err(mut e) = done {
        e.severity = Severity::Log;
        log(&e);
    }
    // SIGUSR2 (PM_WAIT_XLOG_ARCHIVAL): they send everything up to the
    // checkpoint record and leave once the standby has it (or
    // wal_sender_timeout or wal_sender_shutdown_timeout passes).
    walsnd_stop(walsender::STOP_DONE);
    while !cluster.walsnds.is_empty() {
        thread::sleep(Duration::from_millis(10));
    }
    ended &= end_sessions(shared, true);
    let mode = pgarch::mode(&shared.guc());
    if mode == storage::xlogarchive::ARCHIVE_MODE_ALWAYS
        || mode != storage::xlogarchive::ARCHIVE_MODE_OFF && !standby
    {
        pgarch::last_pass(shared, shared.cluster().smgr.root());
    }
    // pgstat_write_statsfile, after the archiver's last pass counted
    if let Err(e) = shared
        .stats
        .write_file(shared.cluster().smgr.root(), &shared.cluster())
    {
        log(&e);
    }
    // on_shmem_exit of the preloaded libraries
    let _ = server_hooks(shared, false, &log);
    log(&report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "database system is shut down"
    ));
    for f in socket_files {
        let _ = std::fs::remove_file(f);
    }
    if !ended {
        std::mem::forget(lock);
    }
}

/// The checkpointer (checkpointer.c `CheckpointerMain`): an online
/// checkpoint every `checkpoint_timeout`, or sooner when WAL volume asks
/// for one (`max_wal_size`), which bounds the WAL crash recovery replays
/// and the segments kept in `pg_wal`.
// ponytail: polls for WAL-volume requests once a second (upstream sets a latch).
fn checkpointer(shared: &Shared) {
    let log_cx = elog::Log::new(shared.logger.clone(), "checkpointer");
    let log = |e: &PgError| log_cx.log(e);
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    shared.stats.set_backend(pid, |b| b.aux = "checkpointer");
    let wait = shared.stats.wait_slot(pid);
    let mut last = Instant::now();
    // the last archive_timeout switch: when, and the insert LSN after it
    let mut switched = (Instant::now(), 0);
    // a WAL-volume request came during the last checkpoint: no nap
    let mut pending = false;
    loop {
        if !pending {
            let _w = wait.start(storage::wait_event::CHECKPOINTER_MAIN);
            thread::sleep(Duration::from_secs(1));
        }
        // a reload can change it
        let every = Duration::from_secs(shared.guc().int("checkpoint_timeout").max(1) as u64);
        let cluster = shared.cluster();
        // A PANIC stopped the WAL: no checkpoint can pass; the main thread
        // (our postmaster) restarts into crash recovery.
        if cluster.crashed() {
            crash(shared, "checkpointer", pid);
            continue;
        }
        if let Err(mut e) = cluster.disable_logical_decoding_if_necessary() {
            e.severity = Severity::Log;
            log(&e);
        }
        if cluster.in_recovery() {
            continue; // restartpoints are replay's
        }
        check_archive_timeout(shared, &cluster, &mut switched);
        let requested = std::mem::take(&mut pending) || cluster.take_checkpoint_request();
        if !requested && last.elapsed() < every {
            continue;
        }
        let elapsed = last.elapsed().as_secs();
        last = Instant::now();
        let stopped = shared.checkpointing.lock().unwrap();
        if *stopped {
            return;
        }
        if requested && elapsed < shared.guc().int("checkpoint_warning").max(0) as u64 {
            let mut e = report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "checkpoints are occurring too frequently"
            )
            .hint(
                "Consider increasing the configuration parameter \"%s\".",
                errors::args!["max_wal_size"],
            );
            e.message = errors::Msg::plural(
                "checkpoints are occurring too frequently (%d second apart)",
                "checkpoints are occurring too frequently (%d seconds apart)",
                elapsed,
                errors::args![elapsed as i32],
            );
            log(&e);
        }
        let log_cp = shared.guc().bool("log_checkpoints");
        let flags = if requested { " wal" } else { " time" };
        if log_cp {
            log(&report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "checkpoint starting:%s",
                flags
            ));
        }
        // CheckpointWriteDelay: a spread checkpoint naps 100 ms at a time
        // while ahead of schedule, minding archive_timeout; a shutdown
        // waiting for it ends the naps.
        let mut nap = || {
            if shared.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            check_archive_timeout(shared, &cluster, &mut switched);
            let _w = wait.start(storage::wait_event::CHECKPOINT_WRITE_DELAY);
            thread::sleep(Duration::from_millis(100));
        };
        match cluster.checkpoint_with(Some((every, &mut nap))) {
            Ok(st) => {
                if requested {
                    shared.stats.count_checkpoint(st.bufs_written)
                } else {
                    shared.stats.count_timed_checkpoint(st.bufs_written)
                }
                if log_cp {
                    let nbuf = shared.guc().int("shared_buffers");
                    log(&query::checkpoint_complete(&cluster, nbuf, flags, &st));
                }
            }
            Err(mut e) => {
                e.severity = Severity::Log;
                log(&e);
            }
        }
        pending = cluster.take_checkpoint_request();
    }
}

/// The WAL writer (walwriter.c `WalWriterMain`): every `wal_writer_delay`
/// it flushes the WAL asynchronous commits (`synchronous_commit = off`)
/// and other unflushed records left behind, so a crash loses at most the
/// last couple of rounds of them.
// ponytail: wakes on its timer only; stock's backends also set its latch
// when wal_writer_flush_after worth of WAL waits (the 1 MB WAL tail limit
// writes, unflushed, before that matters).
fn walwriter(shared: &Shared) {
    let log_cx = elog::Log::new(shared.logger.clone(), "walwriter");
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    shared.stats.set_backend(pid, |b| b.aux = "walwriter");
    let wait = shared.stats.wait_slot(pid);
    loop {
        let delay = shared.guc().int("wal_writer_delay").max(1) as u64;
        {
            let _w = wait.start(storage::wait_event::WAL_WRITER_MAIN);
            thread::sleep(Duration::from_millis(delay));
        }
        // (held during a checkpoint, which mustn't hold us up)
        if shared.checkpointing.try_lock().is_ok_and(|s| *s) {
            return; // shut down: the shutdown checkpoint flushed it all
        }
        let cluster = shared.cluster();
        if cluster.crashed() {
            continue; // the checkpointer reports it; recovery follows
        }
        if let Err(mut e) = cluster.wal_background_flush() {
            e.severity = Severity::Log;
            log_cx.log(&e);
        }
    }
}

/// checkpointer.c `CheckArchiveTimeout`: switch to a new segment when
/// `archive_timeout` passed and WAL was written since the last switch.
// ponytail: any WAL counts, stock only "important" records (an idle
// server's checkpoint records don't force a switch there).
fn check_archive_timeout(shared: &Shared, cluster: &Cluster, switched: &mut (Instant, u64)) {
    let log = |e: &PgError| shared.logger.log_as("postmaster", e);

    let timeout = shared.guc().int("archive_timeout");
    if timeout <= 0 || switched.0.elapsed() < Duration::from_secs(timeout as u64) {
        return;
    }
    let Ok(before) = cluster.insert_lsn() else {
        return;
    };
    if before > switched.1
        && cluster.switch_wal().is_ok()
        && shared.guc().str("log_min_messages").starts_with("debug")
    {
        log(&report!(
            Debug1,
            sqlstate::SUCCESSFUL_COMPLETION,
            "write-ahead log switch forced (\"archive_timeout\"=%d)",
            timeout
        ));
    }
    *switched = (Instant::now(), cluster.insert_lsn().unwrap_or(before));
}

/// A comma-separated list setting, blanks trimmed, empties dropped.
fn list(s: &str) -> impl Iterator<Item = &str> {
    s.split(',').map(str::trim).filter(|s| !s.is_empty())
}

/// pqcomm.c Setup_AF_UNIX: the socket file's group and permissions
/// (`unix_socket_group`, `unix_socket_permissions`).
// ponytail: after listen(), not before (std binds and listens in one
// call); unix_socket_group by number only (no getgrnam).
fn setup_af_unix(path: &Path, guc: &Guc) -> Result<(), PgError> {
    let file_err = |msg: &'static str, e: io::Error| {
        let (code, m) = storage::smgr::file_error(&e);
        PgError::new(
            Severity::Log,
            code,
            msg,
            errors::args![path.display().to_string(), m],
        )
    };
    let group = guc.str("unix_socket_group");
    if !group.is_empty() {
        let Ok(gid) = group.parse::<u32>() else {
            return Err(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "group \"%s\" does not exist",
                group
            ));
        };
        std::os::unix::fs::chown(path, None, Some(gid))
            .map_err(|e| file_err("could not set group of file \"%s\": %m", e))?;
    }
    let mode = guc.int("unix_socket_permissions") as u32;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| file_err("could not set permissions of file \"%s\": %m", e))
}

/// Binds a Unix socket, replacing a stale socket file nobody listens on.
// ponytail: no `.lock` file; a live server is detected by connecting.
fn bind_unix(path: &Path) -> io::Result<UnixListener> {
    if path.exists() && UnixStream::connect(path).is_err() {
        std::fs::remove_file(path)?;
    }
    UnixListener::bind(path)
}

/// A connection thread. Its stack is bigger than the 2 MB default:
/// nested function calls (PL/pgSQL, SQL functions) recurse through the
/// executor. Untouched stack pages cost nothing. Deep recursion stops at
/// `check_stack_depth` (`max_stack_depth`), well before the stack's end.
fn spawn_session(f: impl FnOnce() + Send + 'static) {
    let _ = errors::stack::spawn_server_thread("session", || {}, f);
}

fn accept_tcp(l: TcpListener, shared: Arc<Shared>) {
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        let _ = s.set_nodelay(true);
        let Ok(w) = s.try_clone() else { continue };
        let Ok(sock) = s.try_clone() else { continue };
        let Ok(k) = s.try_clone() else { continue };
        let shared = shared.clone();
        let client = s.peer_addr().ok();
        let server = s.local_addr().ok();
        spawn_session(move || {
            let wake = Box::new(move || {
                let _ = w.shutdown(Shutdown::Read);
            });
            let kill = Box::new(move || {
                let _ = k.shutdown(Shutdown::Both);
            });
            session::serve(s, client, server, Box::new(sock), wake, kill, shared)
        });
    }
}

fn accept_unix(l: UnixListener, shared: Arc<Shared>) {
    for s in l.incoming() {
        let Ok(s) = s else { continue };
        let Ok(w) = s.try_clone() else { continue };
        let Ok(sock) = s.try_clone() else { continue };
        let Ok(k) = s.try_clone() else { continue };
        let shared = shared.clone();
        spawn_session(move || {
            let wake = Box::new(move || {
                let _ = w.shutdown(Shutdown::Read);
            });
            let kill = Box::new(move || {
                let _ = k.shutdown(Shutdown::Both);
            });
            session::serve(s, None, None, Box::new(sock), wake, kill, shared)
        });
    }
}

/// Command line (postmaster.c `PostmasterMain` getopt subset). Values may
/// be attached (`-p5432`) or separate (`-p 5432`). `-D` falls back to
/// `$PGDATA`.
fn parse_args(mut args: impl Iterator<Item = String>) -> Result<(PathBuf, Guc, bool), PgError> {
    let mut guc = Guc::new();
    let mut binary_upgrade = false;
    guc.apply_environment(|v| std::env::var(v).ok());
    let mut set = |name: &str, v: &str| {
        guc.set(
            name,
            Some(v),
            Context::Postmaster,
            Source::Argv,
            Action::Set,
        )
        .map(|_| ())
        .map_err(|mut e| {
            e.severity = Severity::Fatal;
            e
        })
    };
    let mut data_dir = std::env::var_os("PGDATA").map(PathBuf::from);
    let bad = |msg: &'static str, arg: String| {
        PgError::new(
            Severity::Fatal,
            sqlstate::SYNTAX_ERROR,
            msg,
            errors::args![arg],
        )
    };
    while let Some(arg) = args.next() {
        if let Some(long) = arg.strip_prefix("--") {
            // --name=value, dashes in the name become underscores.
            let Some((name, value)) = long.split_once('=') else {
                return Err(bad("--%s requires a value", long.into()));
            };
            set(&name.replace('-', "_"), value)?;
            continue;
        }
        // -b: binary upgrade mode (postmaster.c IsBinaryUpgrade), for pg_upgrade
        if arg == "-b" {
            binary_upgrade = true;
            continue;
        }
        let Some(opt) = arg
            .strip_prefix('-')
            .and_then(|o| o.chars().next())
            .filter(|o| "Dpkhc".contains(*o))
        else {
            return Err(bad("invalid command-line argument: %s", arg));
        };
        let value = match &arg[2..] {
            "" => args
                .next()
                .ok_or_else(|| bad("option requires an argument -- %s", opt.into()))?,
            v => v.to_string(),
        };
        match opt {
            'D' => data_dir = Some(value.into()),
            'p' => set("port", &value)?,
            'k' => set("unix_socket_directories", &value)?,
            'h' => set("listen_addresses", &value)?,
            _ => {
                let Some((name, v)) = value.split_once('=') else {
                    return Err(bad("-c %s requires a value", value));
                };
                set(&name.replace('-', "_"), v)?;
            }
        }
    }
    let data_dir = data_dir.ok_or_else(|| {
        report!(
            Fatal,
            sqlstate::SYNTAX_ERROR,
            "%s does not know where to find the server configuration file.\nYou must specify the --config-file or -D invocation option or set the PGDATA environment variable.",
            "ferrogres"
        )
    })?;
    Ok((data_dir, guc, binary_upgrade))
}

/// Settings computed at startup, set as upstream does with
/// `PGC_S_DYNAMIC_DEFAULT` (xlog.c XLOGChooseNumBuffers, slru.c
/// SimpleLruAutotuneBuffers, aio_init.c AioChooseMaxConcurrency, ...), so a
/// value from the command line or a config file wins.
// ponytail: shared_memory_size and num_os_semaphores aren't computed (no
// shared memory); no huge pages.
fn runtime_gucs(g: &mut Guc, data_dir: &Path, c: &storage::control::ControlFile) {
    let set = |g: &mut Guc, name: &str, v: String| {
        let ctx = Guc::definition(name).map_or(Context::Internal, |d| d.context);
        let _ = g.set(name, Some(&v), ctx, Source::DynamicDefault, Action::Set);
    };
    set(
        g,
        "data_checksums",
        (if c.data_checksum_version > 0 {
            "on"
        } else {
            "off"
        })
        .into(),
    );
    // ControlFileData.xlog_seg_size (offsetof 240, see storage's control.rs).
    let seg = &c.raw[240..244];
    set(
        g,
        "wal_segment_size",
        u32::from_le_bytes(seg.try_into().unwrap()).to_string(),
    );
    if let Ok(m) = std::fs::metadata(data_dir) {
        set(
            g,
            "data_directory_mode",
            (m.permissions().mode() & 0o777).to_string(),
        );
    }
    let nbuffers = g.int("shared_buffers");
    let slru = (nbuffers / 512 - nbuffers / 512 % 16).clamp(16, 1024);
    for n in [
        "commit_timestamp_buffers",
        "subtransaction_buffers",
        "transaction_buffers",
    ] {
        if g.int(n) == 0 {
            set(g, n, slru.to_string());
        }
    }
    if g.int("wal_buffers") == -1 {
        let max = g.int("wal_segment_size") / 8192;
        set(
            g,
            "wal_buffers",
            (nbuffers / 32).min(max).max(8).to_string(),
        );
    }
    if g.int("io_max_concurrency") == -1 {
        // MaxBackends + NUM_AUXILIARY_PROCS (6 + MAX_IO_WORKERS).
        let backends = g.int("max_connections")
            + g.int("autovacuum_worker_slots")
            + g.int("max_worker_processes")
            + g.int("max_wal_senders")
            + 2
            + 38;
        set(
            g,
            "io_max_concurrency",
            (nbuffers / backends).clamp(1, 64).to_string(),
        );
    }
    set(g, "huge_pages_status", "off".into());
}

/// `transaction_timeout` expiry: cancel the statement, end the session.
fn arm_xact_timeout(
    timer: &timer::Timer,
    flags: &Arc<Flags>,
    hub: &Arc<query::NotifyHub>,
    pid: i32,
    ms: i32,
) -> timer::Key {
    let (flags, hub) = (flags.clone(), hub.clone());
    timer.arm(ms, move || {
        flags.xact_timeout.store(true, Ordering::SeqCst);
        flags.cancel.store(true, Ordering::SeqCst);
        hub.wake(pid);
    })
}

/// One `CLIENT_CONNECTION_CHECK_TIMEOUT` expiry: if the client at `fd` hung
/// up, cancel the session's statement; else check again in `ms` until `stop`.
pub(crate) fn conn_check_tick(
    timer: Arc<timer::Timer>,
    hub: Arc<query::NotifyHub>,
    (fd, pid): (i32, i32),
    ms: i32,
    flags: Arc<Flags>,
    stop: Arc<AtomicBool>,
) {
    let t = timer.clone();
    timer.arm(ms, move || {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if sockopt::peer_closed(fd) {
            flags.client_gone.store(true, Ordering::SeqCst);
            flags.cancel.store(true, Ordering::SeqCst);
            hub.wake(pid);
        } else {
            conn_check_tick(t.clone(), hub, (fd, pid), ms, flags, stop);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An extension crate outside contrib (crates/ext/hello, on the public
    /// API only) registers by being listed with the build's libraries.
    #[test]
    fn linked_extension_registers() {
        let libs = [libraries(), vec![hello_ext::LIBRARY]].concat();
        let libs = Arc::new(ext::Libraries::new(libs));
        let db = ext::Database::default();
        let Some(ext::Function::Strict(f)) = libs.lookup(db, "$libdir/hello", "hello_add_one")
        else {
            panic!("hello_add_one not registered");
        };
        assert_eq!(f(&[ext::Datum::from_i32(41)]).unwrap().as_i32(), 42);
        assert!(query::funccmds::library_loadable(&libs, "$libdir/hello"));
        let mut g = Guc::new();
        query::modules::load(&libs, &mut g, "hello");
        assert!(g.is_loaded("hello"));
        assert_eq!(g.show("hello.step").unwrap().1, "1");
    }
}
