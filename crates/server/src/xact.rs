//! Transaction blocks: the `TBlockState` machine of
//! `src/backend/access/transam/xact.c` (StartTransactionCommand,
//! CommitTransactionCommand, AbortCurrentTransaction, BeginTransactionBlock,
//! EndTransactionBlock, UserAbortTransactionBlock, DefineSavepoint,
//! ReleaseSavepoint, RollbackToSavepoint, ...), with the same WARNINGs and
//! ERRORs.
//!
//! The low-level transitions are the `HOOK` functions at the bottom
//! (`start_transaction`, `commit_transaction`, `abort_transaction`, ...):
//! they run the GUC end-of-transaction work and the storage transaction
//! ([`storage::Transaction`]), and publish catalog changes at commit.
//!
//! Snapshots: READ COMMITTED takes one per statement, REPEATABLE READ and
//! SERIALIZABLE one per transaction (SERIALIZABLE's also starts SSI,
//! `storage::predicate`, whose commit check can fail the COMMIT). The
//! command counter goes up between the statements of a block.
//!
//! Subtransactions: each savepoint level is a storage subtransaction
//! ([`Transaction::begin_sub`]) and a GUC nest level, and remembers the
//! catalogs it started on; rolling it back aborts its xids and puts the
//! session back on those catalogs.

use crate::Catalogs;
use catalog::CatalogSnapshot;
use errors::{PgError, error, report, sqlstate};
use guc::{Action, Context, Guc, Source};
use query::modules::XactEv::{Sub, Top};
use query::modules::{SubXactEvent, XactEvent};
use std::sync::Arc;
use storage::{Cluster, Oid, Snapshot, Transaction};
use wire::TransactionStatus;

/// `TBlockState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// Idle.
    Default,
    /// Running a single-query transaction.
    Started,
    /// BEGIN received.
    Begin,
    InProgress,
    /// Live transaction after an implicit BEGIN (multi-statement query).
    ImplicitInProgress,
    /// COMMIT received.
    End,
    /// Failed, awaiting ROLLBACK.
    Abort,
    /// Failed, ROLLBACK received.
    AbortEnd,
    /// Live, ROLLBACK received.
    AbortPending,
    /// Live, PREPARE received.
    Prepare,
    SubBegin,
    SubInProgress,
    /// RELEASE received.
    SubRelease,
    /// COMMIT received while in a subtransaction.
    SubCommit,
    SubAbort,
    SubAbortEnd,
    SubAbortPending,
    /// Live, ROLLBACK TO received.
    SubRestart,
    /// Failed, ROLLBACK TO received.
    SubAbortRestart,
}

use Block::*;

/// One level of `TransactionStateData`: the top transaction, then each
/// open subtransaction.
struct Level {
    block: Block,
    /// Savepoint name.
    name: Option<String>,
    /// `gucNestLevel`.
    guc_level: u32,
    /// The storage subtransaction is open (`StartSubTransaction` ran and
    /// no abort yet).
    started: bool,
    /// The transaction's DDL state when it started, back after a rollback.
    ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
    /// `prevXactReadOnly`: `transaction_read_only` when it started.
    read_only: String,
}

/// What a session's transactions run on.
pub struct Storage {
    pub cluster: Arc<Cluster>,
    pub catalogs: Arc<Catalogs>,
    pub db: Oid,
    pub dbname: String,
    /// The backend's pid (named on its transactions' locks).
    pub pid: i32,
    /// The committed catalogs as last read ([`Catalogs::get_cached`]).
    pub last: crate::CatalogCache,
}

/// The session's transaction state (upstream's `CurrentTransactionState`).
/// The settings [`Xact::start_transaction`] reads (memoized).
struct Defaults {
    chars: Chars,
    lz4: bool,
    wal_compression: u8,
}

pub struct Xact {
    /// Counts the transactions started (which storage transaction `tx` is).
    pub serial: u64,
    /// The memoized [`Defaults`] whose characteristics were assigned last.
    chars_set: Option<Arc<Defaults>>,
    /// Reports for the server log (the session logs them: it has the log
    /// context), e.g. a failed abort.
    to_log: std::cell::RefCell<Vec<PgError>>,
    stack: Vec<Level>,
    /// AND CHAIN was given to COMMIT/ROLLBACK.
    chain: bool,
    /// `XACT_FLAGS_PIPELINING`: an Execute completed in this transaction.
    pub pipelining: bool,
    /// A transaction aborted since the flag was last cleared (its NOTIFYs
    /// are dropped).
    pub aborted: bool,
    /// Counts ended top-level transactions; a portal from an earlier one is
    /// gone (AtCommit_Portals / AtCleanup_Portals).
    pub generation: u64,
    /// WARNINGs raised by the block functions, to send to the client.
    pub notices: Vec<PgError>,
    /// `None` in unit tests: block states and GUCs only.
    storage: Option<Storage>,
    /// The backend's heap insert target blocks, across its transactions.
    targets: std::rc::Rc<storage::TargetBlocks>,
    /// Binary upgrade mode (`-b`): the session's "next OID" values.
    pub binary_upgrade: Option<std::rc::Rc<storage::BinaryUpgrade>>,
    /// The open storage transaction.
    tx: Option<Transaction>,
    /// The current snapshot (`FirstSnapshotSet` if any).
    snapshot: Option<Snapshot>,
    /// DDL done in this transaction: the committed catalogs it started
    /// from, and the catalogs with our changes.
    ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
    /// This transaction changed shared catalogs (pg_database,
    /// pg_db_role_setting): every database's catalogs reload after commit.
    shared_ddl: bool,
    /// Catalog rows this transaction updated in place, as (catalog, oid):
    /// reread when a savepoint rollback restores older catalogs.
    inplace: Vec<(Oid, Oid)>,
    /// The published catalogs before and after our last in-place update
    /// went into them ([`Xact::inplace_done`]).
    inplace_swap: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
    /// `stmtStartTimestamp` (a timestamptz): set by the caller before
    /// each command; an implicit transaction starts at it.
    pub stmt_start: i64,
    /// The session's pending statistics, told of each (sub)transaction
    /// end (`AtEOXact_PgStat`, `AtEOSubXact_PgStat`), and where they go.
    pub stats: Option<(
        std::rc::Rc<std::cell::RefCell<query::pgstat::Local>>,
        Arc<query::pgstat::StatsHub>,
    )>,
    /// The session's pending NOTIFYs and LISTENs, told of subtransactions.
    pub notify: Option<Notify>,
    /// Extensions' session state and the linked libraries, for their
    /// transaction callbacks.
    pub ext_state: Option<(query::modules::ExtState, Arc<ext::Libraries>)>,
    /// PREPARE TRANSACTION's gid and the user preparing.
    prepare: Option<(String, Oid)>,
    /// The transaction's exported snapshot files (the query session's
    /// `exported_snapshots`), removed when it ends.
    pub exported: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

/// The session's pending NOTIFYs and LISTENs, the listeners to hand them to
/// at commit, and the session's pid.
pub type Notify = (
    std::rc::Rc<std::cell::RefCell<query::NotifyState>>,
    Arc<query::NotifyHub>,
    i32,
);

/// The transaction characteristics (`SavedTransactionCharacteristics`).
type Chars = [String; 3];

const CHARS: [&str; 3] = [
    "transaction_isolation",
    "transaction_read_only",
    "transaction_deferrable",
];

fn save_chars(guc: &Guc) -> Chars {
    CHARS.map(|n| guc.get(n).unwrap_or_default())
}

/// Assigns the characteristics directly, as xact.c assigns `XactIsoLevel`
/// etc. Done at GUC nest level 0 so nothing is stacked.
// ponytail: goes through `set` with Source::Session (pg_settings.source
// says "session" where stock says "override"); a raw assign in guc if that
// ever shows.
fn restore_chars(guc: &mut Guc, c: &Chars) {
    for (n, v) in CHARS.iter().zip(c) {
        // (a set to what it already is changes nothing: skipped, it is
        // per transaction)
        if guc.source(n) == Some(Source::Session) && guc.get(n).as_ref() == Some(v) {
            continue;
        }
        let _ = guc.set(n, Some(v), Context::Suset, Source::Session, Action::Set);
    }
}

fn not_in_block(stmt: &str) -> PgError {
    error!(
        sqlstate::NO_ACTIVE_SQL_TRANSACTION,
        "%s can only be used in transaction blocks", stmt
    )
}

fn no_savepoint(name: &str) -> PgError {
    error!(
        sqlstate::S_E_INVALID_SPECIFICATION,
        "savepoint \"%s\" does not exist", name
    )
}

fn no_tx() -> PgError {
    error!(sqlstate::INTERNAL_ERROR, "no storage transaction is open")
}

/// `ours` with the in-place updated `rows` as `tx` sees them.
fn reread_inplace(
    ours: &mut Arc<CatalogSnapshot>,
    s: &Storage,
    tx: &Transaction,
    rows: &[(Oid, Oid)],
    to_log: &mut Vec<PgError>,
) {
    if rows.is_empty() {
        return;
    }
    match ours.reread_inplace(&s.cluster, Some(tx), s.db, rows) {
        Ok(Some(n)) => *ours = Arc::new(n),
        Ok(None) => {}
        Err(e) => to_log.push(e),
    }
}

fn unexpected(func: &str, b: Block) -> ! {
    // elog(FATAL, "%s: unexpected state %s"): a bug, not a user error.
    panic!("{func}: unexpected state {b:?}")
}

impl std::default::Default for Xact {
    fn default() -> Self {
        Xact::new(None)
    }
}

impl Xact {
    pub fn new(storage: Option<Storage>) -> Xact {
        Xact {
            stack: vec![Level {
                block: Default,
                name: None,
                guc_level: 0,
                started: false,
                ddl: None,
                read_only: String::new(),
            }],
            chain: false,
            chars_set: None,
            serial: 0,
            pipelining: false,
            aborted: false,
            generation: 0,
            stats: None,
            notify: None,
            ext_state: None,
            notices: Vec::new(),
            storage,
            targets: std::rc::Rc::default(),
            binary_upgrade: None,
            tx: None,
            snapshot: None,
            ddl: None,
            shared_ddl: false,
            inplace: Vec::new(),
            inplace_swap: None,
            stmt_start: 0,
            prepare: None,
            exported: std::rc::Rc::default(),
            to_log: std::cell::RefCell::default(),
        }
    }

    /// The reports queued for the server log.
    pub fn take_log(&self) -> Vec<PgError> {
        std::mem::take(&mut self.to_log.borrow_mut())
    }

    /// Whether anything is queued: [`Self::take_log`], `notices` or the
    /// storage transaction's ([`Transaction::take_notices`]).
    pub fn has_queued(&self) -> bool {
        !self.to_log.borrow().is_empty()
            || !self.notices.is_empty()
            || self.tx.as_ref().is_some_and(|t| t.has_notices())
    }

    /// The session's handle on the cluster (none in bootstrap).
    pub fn cluster(&self) -> Option<&Arc<Cluster>> {
        self.storage.as_ref().map(|s| &s.cluster)
    }

    /// The open storage transaction.
    pub fn tx(&self) -> Result<&Transaction, PgError> {
        self.tx.as_ref().ok_or_else(no_tx)
    }

    /// [`Self::tx`] without building the error (per protocol message).
    pub fn tx_opt(&self) -> Option<&Transaction> {
        self.tx.as_ref()
    }

    /// `GetTransactionSnapshot`: a new snapshot for each statement, or the
    /// transaction's first one (with the current command id) if
    /// `xact_snapshot` (REPEATABLE READ, SERIALIZABLE). `serializable`
    /// (`Some((read_only, deferrable))`): the first one also starts SSI
    /// (`GetSerializableTransactionSnapshot`).
    pub fn statement_snapshot(
        &mut self,
        xact_snapshot: bool,
        serializable: Option<(bool, bool)>,
    ) -> Result<Snapshot, PgError> {
        let tx = self.tx.as_ref().ok_or_else(no_tx)?;
        let snap = match (self.snapshot.take(), serializable) {
            (Some(mut s), _) if xact_snapshot => {
                s.curcid = tx.command_id(false);
                s
            }
            (None, Some((read_only, deferrable))) => {
                tx.serializable_snapshot(read_only, deferrable)?
            }
            _ => tx.snapshot(),
        };
        self.snapshot = Some(snap.clone());
        Ok(snap)
    }

    /// `RestoreTransactionSnapshot`: `s` becomes the transaction's
    /// snapshot (REPEATABLE READ keeps it).
    pub fn import_snapshot(&mut self, s: Snapshot) -> Result<(), PgError> {
        let tx = self.tx.as_ref().ok_or_else(no_tx)?;
        tx.import_snapshot(&s);
        self.snapshot = Some(s);
        Ok(())
    }

    /// `ImportSnapshot`'s `SetTransactionSnapshot`: `s` becomes the
    /// transaction's snapshot if its exporter `src` still runs (else
    /// `Ok(false)`); `serializable` (`Some(read_only)`): SSI starts with it.
    pub fn import_exported(
        &mut self,
        mut s: Snapshot,
        src: (u64, u64),
        serializable: Option<bool>,
    ) -> Result<bool, PgError> {
        let tx = self.tx.as_ref().ok_or_else(no_tx)?;
        if !tx.import_snapshot_from(&s, src) {
            return Ok(false);
        }
        s.curcid = tx.command_id(false);
        if let Some(read_only) = serializable {
            s = tx.serializable_import(&s, read_only)?;
        }
        self.snapshot = Some(s);
        Ok(true)
    }

    /// `FirstSnapshotSet`.
    pub fn snapshot_set(&self) -> bool {
        self.snapshot.is_some()
    }

    /// `CommandCounterIncrement`.
    pub fn command_counter_increment(&self) -> Result<(), PgError> {
        match &self.tx {
            Some(tx) => tx.command_counter_increment(),
            None => Ok(()),
        }
    }

    /// The catalogs this transaction sees: its own after DDL, else the
    /// latest committed ones.
    pub fn catalog(&self) -> Result<Option<Arc<CatalogSnapshot>>, PgError> {
        if let Some((_, ours)) = &self.ddl {
            return Ok(Some(ours.clone()));
        }
        match &self.storage {
            Some(s) => (s.catalogs.get_cached(&s.last, s.db, &s.dbname)).map(Some),
            None => Ok(None),
        }
    }

    /// The committed catalogs this transaction's own started from
    /// (`current` if it did no DDL yet).
    pub fn catalog_base(&self, current: &Arc<CatalogSnapshot>) -> Arc<CatalogSnapshot> {
        self.catalog_base_ref(current).clone()
    }

    pub fn catalog_base_ref<'a>(
        &'a self,
        current: &'a Arc<CatalogSnapshot>,
    ) -> &'a Arc<CatalogSnapshot> {
        self.ddl.as_ref().map_or(current, |(b, _)| b)
    }

    /// [`Self::catalog`] if it isn't `current` (no clone otherwise).
    pub fn catalog_if_changed(
        &self,
        current: &Arc<CatalogSnapshot>,
    ) -> Result<Option<Arc<CatalogSnapshot>>, PgError> {
        if let Some((_, ours)) = &self.ddl {
            return Ok((!Arc::ptr_eq(ours, current)).then(|| ours.clone()));
        }
        match &self.storage {
            Some(s) => s
                .catalogs
                .get_cached_if_changed(&s.last, s.db, &s.dbname, current),
            None => Ok(None),
        }
    }

    /// Procedural code ended `n` transactions and started new ones
    /// inside the running statement (SPI_commit).
    pub fn restarted(&mut self, n: u32) {
        self.generation += u64::from(n);
        self.serial += 1;
        self.snapshot = None;
        self.ddl = None;
        self.shared_ddl = false;
        self.pipelining = false;
    }

    /// A statement changed shared catalogs (CREATE/DROP/ALTER DATABASE).
    pub fn shared_catalogs_changed(&mut self) {
        self.shared_ddl = true;
    }

    /// Whether this transaction changed the catalogs (it sees its own then,
    /// not others' later commits).
    pub fn did_ddl(&self) -> bool {
        self.ddl.is_some() || self.shared_ddl
    }

    /// A DDL statement changed the catalogs from `base` (what it ran on)
    /// to `ours`.
    pub fn set_catalog(
        &mut self,
        base: Arc<CatalogSnapshot>,
        ours: impl Into<Arc<CatalogSnapshot>>,
    ) {
        let base = match &self.inplace_swap {
            Some((old, new)) if Arc::ptr_eq(&base, old) => new.clone(),
            _ => base,
        };
        let base = self.ddl.take().map_or(base, |(b, _)| b);
        self.ddl = Some((base, ours.into()));
    }

    /// In-place catalog updates (`Transaction::take_inplace`) show at
    /// once, as stock's immediate invalidation (heapam.c
    /// `heap_inplace_update_and_unlock`): in the published catalogs, so
    /// other sessions see them and so does this one after a rollback, and
    /// in this transaction's own.
    pub fn inplace_done(&mut self) {
        let (Some(tx), Some(s)) = (&self.tx, &self.storage) else {
            return;
        };
        let rows = tx.take_inplace();
        if rows.is_empty() {
            return;
        }
        if let Some((old, new)) = s.catalogs.inplace(s.db, &rows) {
            // so that the commit still finds the catalogs it started from
            // published (`Catalogs::commit`'s fast path)
            let levels = self.stack.iter_mut().filter_map(|l| l.ddl.as_mut());
            for (b, _) in self.ddl.iter_mut().chain(levels) {
                if Arc::ptr_eq(b, &old) {
                    *b = new.clone();
                }
            }
            self.inplace_swap = Some((old, new));
        }
        if let Some((_, ours)) = &mut self.ddl {
            reread_inplace(ours, s, tx, &rows, &mut self.to_log.borrow_mut());
        }
        self.inplace.extend(rows);
    }

    fn cur(&self) -> &Level {
        self.stack.last().unwrap()
    }
    fn set(&mut self, b: Block) {
        self.stack.last_mut().unwrap().block = b;
    }
    fn top(&mut self) -> &mut Block {
        &mut self.stack[0].block
    }
    pub fn block(&self) -> Block {
        self.cur().block
    }

    /// The top transaction, if in progress and not aborted
    /// (`TRANS_INPROGRESS`): its [`Xact::generation`].
    pub fn live(&self) -> Option<u64> {
        self.tx.as_ref().map(|_| self.generation)
    }

    /// `IsAbortedTransactionBlockState`.
    pub fn is_aborted(&self) -> bool {
        matches!(self.block(), Abort | SubAbort)
    }

    /// `IsTransactionBlock`: inside BEGIN ... COMMIT (or an implicit block).
    pub fn is_block(&self) -> bool {
        !matches!(self.block(), Default | Started)
    }

    /// `IsSubTransaction`.
    pub fn is_sub(&self) -> bool {
        self.stack.len() >= 2
    }

    /// `TransactionBlockStatusCode`, for ReadyForQuery.
    pub fn status(&self) -> TransactionStatus {
        match self.block() {
            Default | Started => TransactionStatus::Idle,
            Begin | SubBegin | InProgress | ImplicitInProgress | SubInProgress | End
            | SubRelease | SubCommit | Prepare => TransactionStatus::InBlock,
            Abort | SubAbort | AbortEnd | SubAbortEnd | AbortPending | SubAbortPending
            | SubRestart | SubAbortRestart => TransactionStatus::Failed,
        }
    }

    /// `StartTransactionCommand`.
    pub fn start_command(&mut self, guc: &mut Guc) {
        match self.block() {
            Default => {
                self.start_transaction(guc, None);
                self.set(Started);
            }
            InProgress | ImplicitInProgress | SubInProgress | Abort | SubAbort => {}
            b => unexpected("StartTransactionCommand", b),
        }
    }

    /// `CommitTransactionCommand`. Only PREPARE TRANSACTION can fail; the
    /// caller then aborts as for any error.
    pub fn commit_command(&mut self, guc: &mut Guc) -> Result<(), PgError> {
        loop {
            // (SaveTransactionCharacteristics: only for AND CHAIN's next
            // transaction, before the end resets them)
            match self.block() {
                Default => unexpected("CommitTransactionCommand", Default),
                Started => {
                    self.commit_transaction(guc)?;
                    self.set(Default);
                }
                Begin => self.set(InProgress),
                InProgress | ImplicitInProgress | SubInProgress => {
                    self.command_counter_increment()?;
                }
                Abort | SubAbort => {}
                End => {
                    let saved = self.chain.then(|| save_chars(guc));
                    self.commit_transaction(guc)?;
                    self.end_chain(guc, saved);
                }
                AbortEnd => {
                    let saved = self.chain.then(|| save_chars(guc));
                    self.cleanup_transaction();
                    self.end_chain(guc, saved);
                }
                AbortPending => {
                    let saved = self.chain.then(|| save_chars(guc));
                    self.abort_transaction(guc);
                    self.cleanup_transaction();
                    self.end_chain(guc, saved);
                }
                Prepare => {
                    self.prepare_transaction(guc)?;
                    self.set(Default);
                }
                SubBegin => {
                    self.start_subtransaction(guc);
                    self.set(SubInProgress);
                }
                SubRelease => {
                    while self.block() == SubRelease {
                        self.commit_subtransaction(guc);
                    }
                }
                SubCommit => {
                    while self.block() == SubCommit {
                        self.commit_subtransaction(guc);
                    }
                    match self.block() {
                        End => {
                            let saved = self.chain.then(|| save_chars(guc));
                            self.commit_transaction(guc)?;
                            self.end_chain(guc, saved);
                        }
                        Prepare => {
                            self.prepare_transaction(guc)?;
                            self.set(Default);
                        }
                        b => unexpected("CommitTransactionCommand", b),
                    }
                }
                SubAbortEnd => {
                    self.cleanup_subtransaction();
                    continue;
                }
                SubAbortPending => {
                    self.abort_subtransaction(guc);
                    self.cleanup_subtransaction();
                    continue;
                }
                b @ (SubRestart | SubAbortRestart) => {
                    // Roll back the savepoint's subtransaction and start a
                    // new one with the same name.
                    let name = self.stack.last_mut().unwrap().name.take();
                    if b == SubRestart {
                        self.abort_subtransaction(guc);
                    }
                    self.cleanup_subtransaction();
                    self.push_transaction(guc, name);
                    self.start_subtransaction(guc);
                    self.set(SubInProgress);
                }
            }
            return Ok(());
        }
    }

    /// The end of a top-level transaction: idle, or AND CHAIN's new
    /// transaction with the same characteristics.
    fn end_chain(&mut self, guc: &mut Guc, saved: Option<Chars>) {
        self.set(Default);
        if self.chain {
            self.start_transaction(guc, saved);
            self.set(InProgress);
            self.chain = false;
        }
    }

    /// The next `commit_command` commits (or prepares) the top
    /// transaction: deferred triggers and ON COMMIT actions run first.
    pub fn commit_pending(&self) -> bool {
        match self.block() {
            Started | End | Prepare => true,
            SubCommit => matches!(self.stack[0].block, End | Prepare),
            _ => false,
        }
    }

    /// `AbortOutOfAnyTransaction`: back to idle, whatever the state.
    pub fn abort_out_of_any(&mut self, guc: &mut Guc) {
        self.abort_current(guc);
        if self.block() != Default {
            let _ = self.user_abort_block(false);
            let _ = self.commit_command(guc);
        }
        self.notices.clear();
    }

    /// `AbortCurrentTransaction`: the error path.
    pub fn abort_current(&mut self, guc: &mut Guc) {
        loop {
            let saved = save_chars(guc);
            match self.block() {
                Default | Abort | SubAbort => {}
                Started | ImplicitInProgress | Begin | End | AbortPending | Prepare => {
                    self.abort_transaction(guc);
                    self.cleanup_transaction();
                    self.set(Default);
                }
                InProgress => {
                    self.abort_transaction(guc);
                    restore_chars(guc, &saved);
                    self.set(Abort);
                }
                AbortEnd => {
                    self.cleanup_transaction();
                    self.set(Default);
                }
                SubInProgress => {
                    self.abort_subtransaction(guc);
                    self.set(SubAbort);
                }
                SubBegin | SubRelease | SubCommit | SubAbortPending | SubRestart => {
                    self.abort_subtransaction(guc);
                    self.cleanup_subtransaction();
                    continue;
                }
                SubAbortEnd | SubAbortRestart => {
                    self.cleanup_subtransaction();
                    continue;
                }
            }
            return;
        }
    }

    /// `BeginTransactionBlock` (BEGIN, START TRANSACTION).
    pub fn begin_block(&mut self) {
        match self.block() {
            Started | ImplicitInProgress => self.set(Begin),
            InProgress | SubInProgress | Abort | SubAbort => self.notices.push(report!(
                Warning,
                sqlstate::ACTIVE_SQL_TRANSACTION,
                "there is already a transaction in progress"
            )),
            b => unexpected("BeginTransactionBlock", b),
        }
    }

    /// `EndTransactionBlock` (COMMIT). `Ok(false)`: it will roll back.
    pub fn end_block(&mut self, chain: bool) -> Result<bool, PgError> {
        let mut result = false;
        match self.block() {
            InProgress => {
                self.set(End);
                result = true;
            }
            b @ (ImplicitInProgress | Started) => {
                if chain {
                    return Err(not_in_block("COMMIT AND CHAIN"));
                }
                self.no_transaction_warning();
                if b == ImplicitInProgress {
                    self.set(End);
                }
                result = true;
            }
            Abort => self.set(AbortEnd),
            SubInProgress => {
                for l in self.stack[1..].iter_mut() {
                    match l.block {
                        SubInProgress => l.block = SubCommit,
                        b => unexpected("EndTransactionBlock", b),
                    }
                }
                match *self.top() {
                    InProgress => *self.top() = End,
                    b => unexpected("EndTransactionBlock", b),
                }
                result = true;
            }
            SubAbort => self.abort_subs("EndTransactionBlock"),
            b => unexpected("EndTransactionBlock", b),
        }
        self.chain = chain;
        Ok(result)
    }

    /// `UserAbortTransactionBlock` (ROLLBACK).
    pub fn user_abort_block(&mut self, chain: bool) -> Result<(), PgError> {
        match self.block() {
            InProgress => self.set(AbortPending),
            Abort => self.set(AbortEnd),
            SubInProgress | SubAbort => self.abort_subs("UserAbortTransactionBlock"),
            Started | ImplicitInProgress => {
                if chain {
                    return Err(not_in_block("ROLLBACK AND CHAIN"));
                }
                self.no_transaction_warning();
                self.set(AbortPending);
            }
            b => unexpected("UserAbortTransactionBlock", b),
        }
        self.chain = chain;
        Ok(())
    }

    /// Marks every subtransaction and the top one to be rolled back.
    fn abort_subs(&mut self, func: &str) {
        for l in self.stack[1..].iter_mut() {
            l.block = match l.block {
                SubInProgress => SubAbortPending,
                SubAbort => SubAbortEnd,
                b => unexpected(func, b),
            };
        }
        *self.top() = match *self.top() {
            InProgress => AbortPending,
            Abort => AbortEnd,
            b => unexpected(func, b),
        };
    }

    fn no_transaction_warning(&mut self) {
        self.notices.push(report!(
            Warning,
            sqlstate::NO_ACTIVE_SQL_TRANSACTION,
            "there is no transaction in progress"
        ));
    }

    /// `PrepareTransactionBlock`. `Ok(false)`: nothing to prepare (or it
    /// will roll back).
    pub fn prepare_block(&mut self, gid: &str, owner: Oid) -> Result<bool, PgError> {
        self.prepare = Some((gid.into(), owner));
        if !self.end_block(false)? {
            return Ok(false);
        }
        if *self.top() == End {
            *self.top() = Prepare;
            return Ok(true);
        }
        Ok(false)
    }

    /// `BeginImplicitTransactionBlock`.
    pub fn begin_implicit(&mut self) {
        if self.block() == Started {
            self.set(ImplicitInProgress);
        }
    }

    /// `EndImplicitTransactionBlock`.
    pub fn end_implicit(&mut self) {
        if self.block() == ImplicitInProgress {
            self.set(Started);
        }
    }

    /// `RequireTransactionBlock` / `WarnNoTransactionBlock` (top level):
    /// false outside a block.
    pub fn in_block(&self) -> bool {
        self.is_block() || self.is_sub()
    }

    /// `IsTransactionBlock` is false: a top-level CALL or DO may end
    /// transactions.
    pub fn not_in_block(&self) -> bool {
        self.block() == Started
    }

    /// `PreventInTransactionBlock` (top level).
    pub fn prevent_in_block(&self, stmt: &str) -> Result<(), PgError> {
        if self.is_block() {
            return Err(error!(
                sqlstate::ACTIVE_SQL_TRANSACTION,
                "%s cannot run inside a transaction block", stmt
            ));
        }
        if self.is_sub() {
            return Err(error!(
                sqlstate::ACTIVE_SQL_TRANSACTION,
                "%s cannot run inside a subtransaction", stmt
            ));
        }
        Ok(())
    }

    /// `DefineSavepoint` (SAVEPOINT).
    pub fn define_savepoint(&mut self, guc: &mut Guc, name: &str) -> Result<(), PgError> {
        match self.block() {
            InProgress | SubInProgress => {
                self.push_transaction(guc, Some(name.to_string()));
                Ok(())
            }
            ImplicitInProgress => Err(not_in_block("SAVEPOINT")),
            b => unexpected("DefineSavepoint", b),
        }
    }

    /// The savepoint to release or roll back to: its index in the stack.
    fn find_savepoint(&self, name: &str) -> Result<usize, PgError> {
        // ponytail: one savepoint level; "does not exist within current
        // savepoint level" needs procedures.
        (1..self.stack.len())
            .rev()
            .find(|&i| self.stack[i].name.as_deref() == Some(name))
            .ok_or_else(|| no_savepoint(name))
    }

    /// `ReleaseSavepoint` (RELEASE).
    pub fn release_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        match self.block() {
            InProgress => return Err(no_savepoint(name)),
            ImplicitInProgress => return Err(not_in_block("RELEASE SAVEPOINT")),
            SubInProgress => {}
            b => unexpected("ReleaseSavepoint", b),
        }
        let target = self.find_savepoint(name)?;
        for l in &mut self.stack[target..] {
            l.block = SubRelease;
        }
        Ok(())
    }

    /// `RollbackToSavepoint` (ROLLBACK TO).
    pub fn rollback_to_savepoint(&mut self, name: &str) -> Result<(), PgError> {
        match self.block() {
            InProgress | Abort => return Err(no_savepoint(name)),
            ImplicitInProgress => return Err(not_in_block("ROLLBACK TO SAVEPOINT")),
            SubInProgress | SubAbort => {}
            b => unexpected("RollbackToSavepoint", b),
        }
        let target = self.find_savepoint(name)?;
        for l in &mut self.stack[target + 1..] {
            l.block = match l.block {
                SubInProgress => SubAbortPending,
                SubAbort => SubAbortEnd,
                b => unexpected("RollbackToSavepoint", b),
            };
        }
        let t = &mut self.stack[target];
        t.block = match t.block {
            SubInProgress => SubRestart,
            SubAbort => SubAbortRestart,
            b => unexpected("RollbackToSavepoint", b),
        };
        Ok(())
    }

    // HOOK: the low-level transitions (xact.c StartTransaction,
    // CommitTransaction, ...).

    /// `StartTransaction`. `chars`: AND CHAIN's saved characteristics,
    /// else the `default_transaction_*` settings.
    fn start_transaction(&mut self, guc: &mut Guc, chars: Option<Chars>) {
        self.pipelining = false;
        // the settings read per transaction, kept until one changes
        let d = guc.memo(|g| {
            Arc::new(Defaults {
                chars: CHARS.map(|n| g.get(&format!("default_{n}")).unwrap_or_default()),
                // default_toast_compression: pglz or lz4 (the boot value)
                lz4: g
                    .get("default_toast_compression")
                    .is_none_or(|v| v != "pglz"),
                wal_compression: storage::xlog::wal_compression(
                    &g.get("wal_compression").unwrap_or_default(),
                ),
            })
        });
        // XactReadOnly = DefaultXactReadOnly || RecoveryInProgress()
        let recovery = (self.storage.as_ref()).is_some_and(|s| s.cluster.in_recovery());
        match chars {
            // no setting changed since the defaults were last assigned
            // (the memo is the same): they still hold
            None if !recovery && self.chars_set.as_ref().is_some_and(|a| Arc::ptr_eq(a, &d)) => {}
            chars => {
                let mut chars = chars.unwrap_or_else(|| d.chars.clone());
                if recovery {
                    chars[1] = "on".into();
                }
                restore_chars(guc, &chars);
                self.chars_set = None;
                // (assigning them may have changed a setting: the memo
                // is made again)
                if chars == d.chars {
                    self.chars_set = Some(guc.memo(|_| d.clone()));
                }
            }
        }
        guc.start_transaction();
        self.serial += 1;
        self.tx = self
            .storage
            .as_ref()
            .map(|s| Transaction::start_at(&s.cluster, self.stmt_start));
        if let (Some(tx), Some(s)) = (&self.tx, &self.storage) {
            tx.set_pid(s.pid);
            tx.set_database(s.db);
            tx.set_target_blocks(self.targets.clone());
            if let Some(b) = &self.binary_upgrade {
                tx.set_binary_upgrade(b.clone());
            }
            tx.set_default_toast_compression(if d.lz4 { b'l' } else { b'p' });
            // (a procedure's COMMIT ends it with these)
            tx.set_commit_wait(commit_wait(guc));
            // ponytail: a SET wal_compression applies from the next
            // transaction on
            (s.cluster.io.wal_compression)
                .store(d.wal_compression, std::sync::atomic::Ordering::Relaxed);
        }
        self.snapshot = None;
        self.ddl = None;
        self.shared_ddl = false;
        self.inplace.clear();
        self.inplace_swap = None;
    }

    /// `CommitTransaction`: commit the storage transaction and publish its
    /// catalog changes.
    fn commit_transaction(&mut self, guc: &mut Guc) -> Result<(), PgError> {
        self.ext_event(guc, Top(XactEvent::PreCommit))?;
        // read before SET LOCAL goes away, as RecordTransactionCommit does
        if let Some(tx) = &self.tx {
            tx.set_commit_wait(commit_wait(guc));
        }
        guc.end_nest_level(true, 1);
        self.generation += 1;
        self.snapshot = None;
        let ddl = self.ddl.take();
        let changed = ddl.clone();
        let shared = std::mem::take(&mut self.shared_ddl)
            || self
                .tx
                .as_ref()
                .is_some_and(|t| t.shared_catalogs_changed());
        self.stats_catalog();
        let r = match self.tx.take() {
            Some(tx) => match &self.storage {
                Some(s) if ddl.is_some() || shared => s.catalogs.commit(tx, s.db, ddl, shared),
                _ => tx.commit(),
            },
            None => Ok(()),
        };
        self.drop_exported();
        if let (Ok(()), Some((l, h)), Some((base, ours))) = (&r, &self.stats, changed) {
            l.borrow_mut().objects_changed(h, true, &base, &ours);
        }
        self.stats_end(r.is_ok());
        if let (Some((n, h, pid)), Some(s)) = (&self.notify, &self.storage) {
            match r {
                Ok(()) => {
                    let z = n.borrow_mut().commit(h, *pid, s.db);
                    if let Some((l, _)) = &self.stats {
                        // SLRU_NAMES[3] is "notify"
                        l.borrow_mut().count_slru_zeroed(3, z);
                    }
                }
                Err(_) => n.borrow_mut().abort(),
            }
        }
        if r.is_ok() {
            let _ = self.ext_event(guc, Top(XactEvent::Commit));
        }
        r
    }

    /// The loaded extensions' transaction callbacks
    /// ([`query::modules::xact_event`]); what they report is logged.
    fn ext_event(&self, guc: &Guc, ev: query::modules::XactEv) -> Result<(), PgError> {
        let Some((st, libs)) = &self.ext_state else {
            return Ok(());
        };
        let mut log = Vec::new();
        let r = query::modules::xact_event(libs, guc, st, ev, &mut log);
        for w in &log {
            self.to_log.borrow_mut().push(w.clone());
        }
        r
    }

    /// Hand the transaction's queued catalog writes to the session's pgstat.
    fn stats_catalog(&self) {
        if let (Some((l, _)), Some(tx)) = (&self.stats, &self.tx) {
            l.borrow_mut().apply_catalog(tx.take_catalog_stats());
        }
    }

    /// `AtEOXact_PgStat`.
    fn stats_end(&self, commit: bool) {
        self.stats_catalog();
        if let Some((l, _)) = &self.stats {
            l.borrow_mut().at_eoxact(commit);
        }
    }

    /// `AtSubCommit_Notify` / `AtSubAbort_Notify` (`None`: a subtransaction
    /// started).
    fn notify_sub(&self, end: Option<bool>) {
        if let Some((n, _, _)) = &self.notify {
            match end {
                None => n.borrow_mut().sub_start(),
                Some(commit) => n.borrow_mut().sub_end(commit),
            }
        }
    }

    /// `AtEOSubXact_PgStat` of the current storage subtransaction.
    fn stats_sub_end(&self, commit: bool) {
        if let (Some((l, _)), Some(tx)) = (&self.stats, &self.tx) {
            l.borrow_mut().apply_catalog(tx.take_catalog_stats());
            l.borrow_mut().at_eosubxact(commit, tx.nest_level() + 1);
        }
    }

    /// `AbortTransaction`: undo, but keep the (failed) transaction until
    /// [`Xact::cleanup_transaction`]. The session goes back to the
    /// committed catalogs.
    fn abort_transaction(&mut self, guc: &mut Guc) {
        let _ = self.ext_event(guc, Top(XactEvent::Abort));
        guc.end_nest_level(false, 1);
        self.inplace_done();
        if let Some((n, _, _)) = &self.notify {
            n.borrow_mut().abort();
        }
        self.aborted = true;
        self.snapshot = None;
        let ddl = self.ddl.take();
        self.shared_ddl = false;
        if self.tx.is_some() {
            if let (Some((l, h)), Some((base, ours))) = (&self.stats, ddl) {
                l.borrow_mut().objects_changed(h, false, &base, &ours);
            }
            self.stats_end(false);
        }
        if let Some(tx) = self.tx.take()
            && let Err(e) = tx.abort()
        {
            self.to_log.borrow_mut().push(e);
        }
        self.drop_exported();
    }

    /// `AtEOXact_Snapshot`'s removal of the exported snapshot files.
    fn drop_exported(&self) {
        if let Some(s) = &self.storage
            && !self.exported.borrow().is_empty()
        {
            query::snapmgr::at_eoxact(&s.cluster.smgr, &self.exported);
        }
    }

    /// `CleanupTransaction`.
    fn cleanup_transaction(&mut self) {
        self.generation += 1;
    }

    /// `PrepareTransaction`: the storage transaction is handed over as
    /// prepared ([`Transaction::prepare`]); its catalog changes show once
    /// COMMIT PREPARED commits it ([`Xact::finish_prepared`]).
    fn prepare_transaction(&mut self, guc: &mut Guc) -> Result<(), PgError> {
        // matches src/backend/access/transam/xact.c PrepareTransaction
        self.ext_event(guc, Top(XactEvent::PrePrepare))?;
        let (gid, owner) = self.prepare.take().unwrap_or_default();
        if !self.exported.borrow().is_empty() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has exported snapshots"
            ));
        }
        if self.tx.as_ref().is_some_and(|t| t.accessed_temp()) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has operated on temporary objects"
            ));
        }
        // matches src/backend/commands/async.c AtPrepare_Notify
        if self
            .notify
            .as_ref()
            .is_some_and(|n| n.0.borrow().has_pending())
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot PREPARE a transaction that has executed LISTEN, UNLISTEN, or NOTIFY"
            ));
        }
        let db = self.storage.as_ref().map_or(0, |s| s.db);
        // the predicate lock records name relations by OID
        let by_node: std::collections::HashMap<Oid, Oid> = match self.catalog()? {
            Some(cat) => (cat.rows.class.iter())
                .filter(|r| r.relfilenode != 0)
                .map(|r| (r.relfilenode, r.oid))
                .collect(),
            None => std::collections::HashMap::new(),
        };
        // AtPrepare_PgStat, and the stats drops of the header
        self.stats_catalog();
        let (tabstats, (commit_stats, abort_stats)) = match &self.stats {
            Some((l, _)) => {
                let l = l.borrow();
                let drops = (self.ddl.as_ref())
                    .map(|(base, ours)| l.transactional_drops(base, ours))
                    .unwrap_or_default();
                (l.at_prepare(), drops)
            }
            None => std::default::Default::default(),
        };
        if let Some(tx) = self.tx.take() {
            tx.set_commit_wait(commit_wait(guc));
            let args = storage::twophase::PrepareArgs {
                gid: &gid,
                owner,
                db,
                catalog_changes: self.did_ddl(),
                rel_oid: &|n| by_node.get(&n).copied(),
                tabstats,
                commit_stats,
                abort_stats,
            };
            if let Err(e) = tx.prepare(args) {
                // rolled back: counted as an abort (AbortTransaction)
                if let (Some((l, h)), Some((base, ours))) = (&self.stats, self.ddl.take()) {
                    l.borrow_mut().objects_changed(h, false, &base, &ours);
                }
                self.stats_end(false);
                return Err(e);
            }
        }
        guc.end_nest_level(true, 1);
        self.generation += 1;
        self.snapshot = None;
        self.ddl = None;
        self.shared_ddl = false;
        // PostPrepare_PgStat
        if let Some((l, _)) = &self.stats {
            l.borrow_mut().post_prepare();
        }
        let _ = self.ext_event(guc, Top(XactEvent::Prepare));
        Ok(())
    }

    /// `FinishPreparedTransaction` (COMMIT PREPARED with `commit`, else
    /// ROLLBACK PREPARED). Committing one that did DDL makes every session
    /// reload its catalogs.
    pub fn finish_prepared(
        &mut self,
        gid: &str,
        commit: bool,
        user: Oid,
        superuser: bool,
        guc: &Guc,
    ) -> Result<(), PgError> {
        let Some(s) = &self.storage else {
            return Ok(());
        };
        let own = self
            .tx
            .as_ref()
            .and_then(|t| t.top_xid_if_any())
            .unwrap_or(0);
        // SyncRepWaitForLSN (a rollback: flush at most)
        let remote = commit_wait(guc).remote;
        let wait = |lsn| {
            if let (Some(m), Some(tx)) = (remote, &self.tx) {
                let m = if commit {
                    m
                } else {
                    m.min(storage::syncrep::WAIT_FLUSH)
                };
                tx.sync_rep_wait(lsn, m);
            }
        };
        let origin = self.tx.as_ref().map_or((0, 0, 0), |t| t.origin());
        let f = (s.cluster).finish_prepared(
            gid,
            commit,
            (user, superuser),
            s.db,
            (own, origin),
            (&wait, self.tx.as_ref()),
        )?;
        if commit && f.catalog_changes {
            s.catalogs.invalidate_all();
        }
        if let Some((l, h)) = &self.stats {
            let mut l = l.borrow_mut();
            l.execute_drops(h, &f.drops);
            l.twophase_finish(commit, &f.tabstats);
        }
        Ok(())
    }

    /// `PushTransaction`: a new subtransaction level (SubBegin).
    fn push_transaction(&mut self, guc: &mut Guc, name: Option<String>) {
        let guc_level = guc.new_nest_level();
        self.stack.push(Level {
            block: SubBegin,
            name,
            guc_level,
            started: false,
            ddl: self.ddl.clone(),
            read_only: guc.get(CHARS[1]).unwrap_or_default(),
        });
    }

    /// `StartSubTransaction`.
    fn start_subtransaction(&mut self, guc: &Guc) {
        if let Some(tx) = &self.tx {
            self.notify_sub(None);
            tx.begin_sub();
            self.stack.last_mut().unwrap().started = true;
            let level = tx.nest_level() as u32 + 1;
            let _ = self.ext_event(guc, Sub(SubXactEvent::Start, level));
        }
    }

    /// `CommitSubTransaction`: merge into the parent and pop.
    fn commit_subtransaction(&mut self, guc: &mut Guc) {
        guc.end_nest_level(true, self.cur().guc_level);
        if let (Some(tx), true) = (&self.tx, self.cur().started) {
            let level = tx.nest_level() + 1;
            let _ = self.ext_event(guc, Sub(SubXactEvent::PreCommit, level as u32));
            self.stats_sub_end(true);
            self.notify_sub(Some(true));
            tx.commit_sub();
            let _ = self.ext_event(guc, Sub(SubXactEvent::Commit, level as u32));
        }
        let l = self.stack.pop().unwrap();
        // CommitSubTransaction: `XactReadOnly = s->prevXactReadOnly`.
        if guc.get(CHARS[1]).is_some_and(|v| v != l.read_only) {
            let _ = guc.set(
                CHARS[1],
                Some(&l.read_only),
                Context::Suset,
                Source::Session,
                Action::Local,
            );
        }
    }

    /// `AbortSubTransaction`: undo its writes and catalog changes, keep
    /// the level until cleanup.
    fn abort_subtransaction(&mut self, guc: &mut Guc) {
        guc.end_nest_level(false, self.cur().guc_level);
        self.inplace_done();
        if self.cur().started {
            if let Some(tx) = &self.tx {
                let level = tx.nest_level() + 1;
                let _ = self.ext_event(guc, Sub(SubXactEvent::Abort, level as u32));
            }
            self.stats_sub_end(false);
            self.notify_sub(Some(false));
        }
        let l = self.stack.last_mut().unwrap();
        if let (Some(tx), true) = (&self.tx, std::mem::take(&mut l.started))
            && let Err(e) = tx.abort_sub()
        {
            self.to_log.borrow_mut().push(e);
        }
        self.ddl = l.ddl.clone();
        // the catalogs it restores don't have our in-place updates since
        if let (Some(tx), Some(s), Some((_, ours))) = (&self.tx, &self.storage, &mut self.ddl) {
            reread_inplace(ours, s, tx, &self.inplace, &mut self.to_log.borrow_mut());
        }
    }

    /// `CleanupSubTransaction`: pop.
    fn cleanup_subtransaction(&mut self) {
        self.stack.pop();
    }
}

/// `synchronous_commit`, `commit_delay`, `commit_siblings` for a commit;
/// `SyncRepRequested()` and `SyncRepWaitMode`.
fn commit_wait(guc: &Guc) -> storage::CommitWait {
    guc.memo(read_commit_wait)
}

fn read_commit_wait(guc: &Guc) -> storage::CommitWait {
    use storage::syncrep::{WAIT_APPLY, WAIT_FLUSH, WAIT_WRITE};
    let mode = guc.get("synchronous_commit");
    let remote = match mode.as_deref() {
        _ if guc.int("max_wal_senders") <= 0 => None,
        Some("remote_write") => Some(WAIT_WRITE),
        Some("remote_apply") => Some(WAIT_APPLY),
        Some("off" | "local") => None,
        _ => Some(WAIT_FLUSH),
    };
    storage::CommitWait {
        sync: mode.is_none_or(|v| v != "off"),
        delay_us: guc.int("commit_delay").max(0) as u32,
        siblings: guc.int("commit_siblings").max(0) as u32,
        remote,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One statement, run like postgres.c does: start, `f`, commit (or
    /// abort on error).
    fn stmt(x: &mut Xact, g: &mut Guc, f: impl FnOnce(&mut Xact, &mut Guc) -> Result<(), PgError>) {
        x.start_command(g);
        match f(x, g).and_then(|_| x.commit_command(g)) {
            Ok(()) => {}
            Err(_) => x.abort_current(g),
        }
    }

    fn set(g: &mut Guc, v: &str) -> Result<(), PgError> {
        g.set(
            "work_mem",
            Some(v),
            Context::Userset,
            Source::Session,
            Action::Set,
        )
        .map(|_| ())
    }

    #[test]
    fn blocks_savepoints_and_settings() {
        let (mut x, mut g) = (Xact::default(), Guc::new());
        stmt(&mut x, &mut g, |x, _| {
            x.begin_block();
            Ok(())
        });
        assert_eq!(x.status(), TransactionStatus::InBlock);
        stmt(&mut x, &mut g, |x, g| x.define_savepoint(g, "a"));
        stmt(&mut x, &mut g, |_, g| set(g, "1MB"));
        stmt(&mut x, &mut g, |x, g| x.define_savepoint(g, "b"));
        stmt(&mut x, &mut g, |_, g| set(g, "2MB"));
        // An error aborts the subtransaction; ROLLBACK TO a undoes both SETs.
        stmt(&mut x, &mut g, |_, g| set(g, "lots"));
        assert_eq!(x.status(), TransactionStatus::Failed);
        stmt(&mut x, &mut g, |x, _| x.rollback_to_savepoint("a"));
        assert_eq!(
            (x.block(), g.show("work_mem").unwrap().1),
            (SubInProgress, "4MB".into())
        );
        stmt(&mut x, &mut g, |_, g| set(g, "3MB"));
        stmt(&mut x, &mut g, |x, _| x.release_savepoint("a"));
        assert!(x.release_savepoint("a").is_err());
        stmt(&mut x, &mut g, |x, _| x.end_block(false).map(|_| ()));
        assert_eq!(
            (x.block(), g.show("work_mem").unwrap().1),
            (Default, "3MB".into())
        );
        // COMMIT outside a block warns and commits.
        stmt(&mut x, &mut g, |x, _| x.end_block(false).map(|_| ()));
        assert_eq!(x.notices.len(), 1);
        assert_eq!(x.status(), TransactionStatus::Idle);
    }

    /// A loaded library's transaction callbacks (testpl records them).
    #[test]
    fn extension_xact_callbacks() {
        let (mut x, mut g) = (Xact::default(), Guc::new());
        let st = query::modules::ExtState::default();
        let libs = Arc::new(ext::Libraries::new(contrib::LIBRARIES.iter().copied()));
        x.ext_state = Some((st.clone(), libs.clone()));
        stmt(&mut x, &mut g, |_, _| Ok(()));
        assert!(st.borrow().is_empty(), "not loaded: no callbacks");
        query::modules::load(&libs, &mut g, "testpl");
        stmt(&mut x, &mut g, |_, _| Ok(()));
        stmt(&mut x, &mut g, |_, _| {
            Err(error!(sqlstate::DIVISION_BY_ZERO, "division by zero"))
        });
        let log = st.borrow()["testpl.xact"].clone();
        let log = log
            .downcast_ref::<std::cell::RefCell<Vec<String>>>()
            .unwrap();
        assert_eq!(*log.borrow(), ["PreCommit", "Commit", "Abort"]);
    }
}
