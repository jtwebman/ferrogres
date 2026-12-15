//! MultiXacts (src/backend/access/transam/multixact.c): the
//! `pg_multixact/offsets` (8-byte offsets, `%04X` segments) and
//! `pg_multixact/members` (groups of 4 flag bytes + 4 xids, `%015X`
//! segments) SLRUs, creating multixacts (`MultiXactIdCreateFromMembers`
//! with its `XLOG_MULTIXACT_*` records), reading them back
//! (`GetMultiXactIdMembers`), replay (`multixact_redo`) and the
//! next-multi/offset counters checkpoints carry.
//!
//! Wraparound limits (`SetMultiXactIdLimit`: past `multiStopLimit` no
//! multixact is made) and truncation of what precedes the oldest
//! `datminmxid` (`TruncateMultiXact`), both moved on by VACUUM.
//!
//! ponytail: one lock, no eviction (pages read stay cached); no
//! per-backend member cache (`mXactCache`: a set of members already made
//! into a multixact by this backend gets a new one).

use crate::xlog::{self, Put, Record};
use crate::xlogreader::Rec;
use crate::{BLCKSZ, Cluster, Smgr, TransactionId, u32_at, u64_at};
use errors::{Result, error, sqlstate};
use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard};

const SLRU_PAGES_PER_SEGMENT: u64 = 32;
const OFFSETS_PER_PAGE: u64 = BLCKSZ as u64 / 8;
const GROUP_SIZE: u64 = 4 * 4 + 4;
const GROUPS_PER_PAGE: u64 = BLCKSZ as u64 / GROUP_SIZE;
const MEMBERS_PER_PAGE: u64 = GROUPS_PER_PAGE * 4;

// XLOG_MULTIXACT_*
const ZERO_OFF_PAGE: u8 = 0x00;
const ZERO_MEM_PAGE: u8 = 0x10;
const CREATE_ID: u8 = 0x20;
const TRUNCATE_ID: u8 = 0x30;

pub type MultiXactId = u32;

/// `MultiXactStatus`: what a member holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    ForKeyShare,
    ForShare,
    ForNoKeyUpdate,
    ForUpdate,
    NoKeyUpdate,
    Update,
}

impl Status {
    fn from_bits(b: u32) -> Status {
        match b & 7 {
            0 => Status::ForKeyShare,
            1 => Status::ForShare,
            2 => Status::ForNoKeyUpdate,
            3 => Status::ForUpdate,
            4 => Status::NoKeyUpdate,
            _ => Status::Update,
        }
    }

    /// `ISUPDATE_from_mxstatus`.
    pub fn is_update(self) -> bool {
        self > Status::ForUpdate
    }

    /// `mxstatus_to_string`.
    pub fn name(self) -> &'static str {
        match self {
            Status::ForKeyShare => "keysh",
            Status::ForShare => "sh",
            Status::ForNoKeyUpdate => "fornokeyupd",
            Status::ForUpdate => "forupd",
            Status::NoKeyUpdate => "nokeyupd",
            Status::Update => "upd",
        }
    }
}

/// A member: its xid and what it holds.
pub type Member = (TransactionId, Status);

/// The counters `pg_control`'s checkpoint keeps (`nextMulti`,
/// `nextMultiOffset`, `oldestMulti`, `oldestMultiDB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Counters {
    pub next: u32,
    pub next_offset: u64,
    pub oldest: u32,
    pub oldest_db: u32,
}

/// SLRU pages read or changed, by file and offset; the changed ones are
/// written by [`Pages::flush`].
#[derive(Default)]
pub struct Pages {
    pages: HashMap<(String, u64), Box<[u8; BLCKSZ]>>,
    dirty: BTreeSet<(String, u64)>,
}

fn offsets_page(pageno: u64) -> (String, u64) {
    let seg = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = pageno % SLRU_PAGES_PER_SEGMENT * BLCKSZ as u64;
    (format!("pg_multixact/offsets/{seg:04X}"), off)
}

fn members_page(pageno: u64) -> (String, u64) {
    let seg = pageno / SLRU_PAGES_PER_SEGMENT;
    let off = pageno % SLRU_PAGES_PER_SEGMENT * BLCKSZ as u64;
    (format!("pg_multixact/members/{seg:015X}"), off)
}

/// A member offset's place: its page, the byte of its group's flags
/// word, the byte of its xid and its flags' bit shift
/// (`MXOffsetToMemberPage`, `MXOffsetToFlagsOffset`,
/// `MXOffsetToMemberOffset`, `MXOffsetToFlagsBitShift`).
fn member_at(o: u64) -> ((String, u64), usize, usize, u32) {
    let in_group = (o % 4) as usize;
    let flags = (o / 4 % GROUPS_PER_PAGE * GROUP_SIZE) as usize;
    (
        members_page(o / MEMBERS_PER_PAGE),
        flags,
        flags + 4 + in_group * 4,
        in_group as u32 * 8,
    )
}

/// `MultiXactIdPrecedes`.
pub fn precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// `NextMultiXactId`: 0 is invalid.
fn next_multi(m: u32) -> u32 {
    if m == u32::MAX { 1 } else { m + 1 }
}

/// multixact.c `MultiXactOffsetPagePrecedes`.
fn offset_page_precedes(p1: u64, p2: u64) -> bool {
    let m = |p: u64| {
        (p as u32)
            .wrapping_mul(OFFSETS_PER_PAGE as u32)
            .wrapping_add(2)
    };
    let (m1, m2) = (m(p1), m(p2));
    precedes(m1, m2) && precedes(m1, m2.wrapping_add(OFFSETS_PER_PAGE as u32 - 1))
}

impl Pages {
    /// The cached pages of removed segments `gone` of `dir` go.
    fn forget(&mut self, dir: &str, long: bool, gone: &[u64]) {
        let names: Vec<String> = (gone.iter())
            .map(|s| {
                if long {
                    format!("{dir}/{s:015X}")
                } else {
                    format!("{dir}/{s:04X}")
                }
            })
            .collect();
        self.pages.retain(|k, _| !names.contains(&k.0));
        self.dirty.retain(|k| !names.contains(&k.0));
    }

    /// `SimpleLruReadPage`; a missing file or page reads as zeros.
    fn page(&mut self, smgr: &Smgr, at: (String, u64)) -> &mut [u8; BLCKSZ] {
        self.pages.entry(at).or_insert_with_key(|(path, off)| {
            let mut p = Box::new([0u8; BLCKSZ]);
            if smgr.read_at(path, *off, &mut p[..]).unwrap_or(0) != BLCKSZ {
                p.fill(0);
            }
            p
        })
    }

    fn page_mut(&mut self, smgr: &Smgr, at: (String, u64)) -> &mut [u8; BLCKSZ] {
        self.dirty.insert(at.clone());
        self.page(smgr, at)
    }

    /// `SimpleLruZeroPage`.
    fn zero(&mut self, at: (String, u64)) {
        self.dirty.insert(at.clone());
        self.pages.insert(at, Box::new([0; BLCKSZ]));
    }

    /// Write and fsync the changed pages (`SimpleLruWriteAll`).
    pub fn flush(&mut self, smgr: &Smgr) -> Result<()> {
        let dirty = std::mem::take(&mut self.dirty);
        for (k, at) in dirty.iter().enumerate() {
            if let Err(e) = smgr.write_at(&at.0, at.1, &self.pages[at][..]) {
                // still dirty: the next checkpoint writes them
                self.dirty.extend(dirty.iter().skip(k).cloned());
                return Err(e);
            }
        }
        let mut files: Vec<_> = dirty.into_iter().map(|a| a.0).collect();
        files.dedup();
        for f in &files {
            smgr.sync(f)?;
        }
        Ok(())
    }

    /// `RecordNewMultiXact`.
    fn record(&mut self, smgr: &Smgr, multi: u32, offset: u64, members: &[(u32, u32)]) {
        let set = |p: &mut [u8; BLCKSZ], entry: u64, v: u64| {
            let at = entry as usize * 8;
            p[at..at + 8].copy_from_slice(&v.to_le_bytes());
        };
        let m = multi as u64;
        set(
            self.page_mut(smgr, offsets_page(m / OFFSETS_PER_PAGE)),
            m % OFFSETS_PER_PAGE,
            offset,
        );
        let next = next_multi(multi) as u64;
        let mut next_offset = offset + members.len() as u64;
        if next_offset == 0 {
            next_offset = 1;
        }
        let p = self.page_mut(smgr, offsets_page(next / OFFSETS_PER_PAGE));
        set(p, next % OFFSETS_PER_PAGE, next_offset);
        for (i, &(xid, status)) in members.iter().enumerate() {
            let (page, flags, at, shift) = member_at(offset + i as u64);
            let p = self.page_mut(smgr, page);
            p[at..at + 4].copy_from_slice(&xid.to_le_bytes());
            let mut f = u32_at(&p[..], flags);
            f &= !(0xFF << shift);
            f |= status << shift;
            p[flags..flags + 4].copy_from_slice(&f.to_le_bytes());
        }
    }
}

impl Counters {
    /// `MultiXactAdvanceNextMXact`.
    pub fn advance(&mut self, next: u32, next_offset: u64) {
        if precedes(self.next, next) {
            self.next = next;
        }
        if self.next_offset < next_offset {
            self.next_offset = next_offset;
        }
    }
}

/// `autovacuum_multixact_freeze_max_age`'s default (`multiVacLimit`).
pub const AUTOVACUUM_MULTIXACT_FREEZE_MAX_AGE: u32 = 400_000_000;

/// `MultiXactState`'s limits (`SetMultiXactIdLimit`) and the name of the
/// database that sets them (looked up by whoever sets them).
#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub oldest_db: u32,
    pub db_name: Option<String>,
    pub vac: u32,
    pub warn: u32,
    pub stop: u32,
    pub wrap: u32,
}

impl Limits {
    /// `SetMultiXactIdLimit`'s arithmetic.
    pub fn new(oldest: u32, oldest_db: u32, db_name: Option<String>) -> Limits {
        let mut wrap = oldest.wrapping_add(u32::MAX >> 1);
        if wrap < 1 {
            wrap += 1;
        }
        let back = |by: u32| {
            let mut l = wrap.wrapping_sub(by);
            if l < 1 {
                l = l.wrapping_sub(1);
            }
            l
        };
        let mut vac = oldest.wrapping_add(AUTOVACUUM_MULTIXACT_FREEZE_MAX_AGE);
        if vac < 1 {
            vac += 1;
        }
        Limits {
            oldest_db,
            db_name,
            vac,
            warn: back(100_000_000),
            stop: back(3_000_000),
            wrap,
        }
    }

    /// The WARNING past `multiWarnLimit` for the next multixact `cur`;
    /// `setting`: `SetMultiXactIdLimit`'s hint, else
    /// `GetNewMultiXactId`'s. (Always the plural form: there are 3
    /// million left at least.)
    pub fn warning(&self, cur: u32, setting: bool) -> errors::PgError {
        let left = self.wrap.wrapping_sub(cur);
        let pct = left as f64 / (u32::MAX / 2) as f64 * 100.0;
        let e = match &self.db_name {
            Some(n) => errors::report!(
                Warning,
                sqlstate::WARNING,
                "database \"%s\" must be vacuumed before %u more MultiXactIds are used",
                n,
                left
            ),
            None => errors::report!(
                Warning,
                sqlstate::WARNING,
                "database with OID %u must be vacuumed before %u more MultiXactIds are used",
                self.oldest_db,
                left
            ),
        };
        let e = e.detail(
            "Approximately %.2f%% of MultiXactId space remains before wraparound.",
            errors::args![pct],
        );
        if setting {
            e.hint("To avoid MultiXactId assignment failures, execute a database-wide VACUUM in that database.\nYou might also need to commit or roll back old prepared transactions.", errors::args![])
        } else {
            e.hint("Execute a database-wide VACUUM in that database.\nYou might also need to commit or roll back old prepared transactions.", errors::args![])
        }
    }

    fn stop_error(&self) -> errors::PgError {
        let e = match &self.db_name {
            Some(n) => error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "database is not accepting commands that assign new MultiXactIds to avoid wraparound data loss in database \"%s\"",
                n
            ),
            None => error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "database is not accepting commands that assign new MultiXactIds to avoid wraparound data loss in database with OID %u",
                self.oldest_db
            ),
        };
        e.hint(
            "Execute a database-wide VACUUM in that database.\nYou might also need to commit or roll back old prepared transactions.",
            errors::args![],
        )
    }
}

/// The shared multixact state (`MultiXactState` and the two SLRUs).
/// Lock order: the page pool, this, its limits, the WAL.
pub(crate) struct MultiXact {
    inner: Mutex<(Pages, Counters)>,
    limits: Mutex<Limits>,
    /// `inner`'s `next`, stored before each unlock: every snapshot reads
    /// it ([`MultiXact::next`]).
    next: AtomicU32,
}

/// [`MultiXact::lock`]'s guard.
pub(crate) struct Guard<'a> {
    g: MutexGuard<'a, (Pages, Counters)>,
    next: &'a AtomicU32,
}

impl std::ops::Deref for Guard<'_> {
    type Target = (Pages, Counters);
    fn deref(&self) -> &Self::Target {
        &self.g
    }
}

impl std::ops::DerefMut for Guard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.g
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.next.store(self.g.1.next, SeqCst);
    }
}

impl std::fmt::Debug for MultiXact {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("MultiXact").finish_non_exhaustive()
    }
}

impl MultiXact {
    pub fn new(control: &crate::ControlFile) -> MultiXact {
        let c = Counters {
            next: control.next_multi,
            next_offset: control.next_multi_offset,
            oldest: control.oldest_multi,
            oldest_db: control.oldest_multi_db,
        };
        MultiXact {
            inner: Mutex::new((Pages::default(), c)),
            limits: Mutex::new(Limits::new(c.oldest, c.oldest_db, None)),
            next: AtomicU32::new(c.next),
        }
    }

    pub(crate) fn lock(&self) -> Guard<'_> {
        Guard {
            g: self.inner.lock().unwrap_or_else(|e| e.into_inner()),
            next: &self.next,
        }
    }

    /// `nextMXact`, without the lock.
    pub fn next(&self) -> u32 {
        self.next.load(SeqCst)
    }

    /// `MultiXactGetCheckptMulti`.
    pub fn counters(&self) -> Counters {
        self.lock().1
    }

    /// `CheckPointMultiXact`.
    pub fn flush(&self, smgr: &Smgr) -> Result<()> {
        self.lock().0.flush(smgr)
    }
}

/// `find_multixact_start`: the first member offset of `m` (0: not known).
fn offset_of(smgr: &Smgr, pages: &mut Pages, m: u32) -> u64 {
    let m = m as u64;
    let p = pages.page(smgr, offsets_page(m / OFFSETS_PER_PAGE));
    u64_at(&p[..], (m % OFFSETS_PER_PAGE) as usize * 8)
}

/// `PerformMembersTruncation` + `PerformOffsetsTruncation`: the segments
/// before `oldest_offset`'s and `c.oldest`'s go (their failures to `log`).
fn perform_truncation(
    smgr: &Smgr,
    pages: &mut Pages,
    c: &Counters,
    oldest_offset: u64,
    log: &mut dyn FnMut(errors::PgError),
) {
    let mut cut = |dir: &str, long, cutoff, latest, precedes: &dyn Fn(u64, u64) -> bool| {
        match crate::clog::slru_truncate(smgr, dir, long, cutoff, latest, precedes) {
            Ok(gone) => pages.forget(dir, long, &gone),
            Err(e) => log(e),
        }
    };
    if oldest_offset > 1 {
        let cutoff = (oldest_offset - 1) / MEMBERS_PER_PAGE;
        let latest = c.next_offset / MEMBERS_PER_PAGE;
        cut("pg_multixact/members", true, cutoff, latest, &|a, b| a < b);
    }
    // PreviousMultiXactId
    let prev = if c.oldest <= 1 {
        u32::MAX
    } else {
        c.oldest - 1
    };
    let page = |m: u32| m as u64 / OFFSETS_PER_PAGE;
    cut(
        "pg_multixact/offsets",
        false,
        page(prev),
        page(c.next),
        &offset_page_precedes,
    );
}

/// `MULTIXACT_MEMBER_LOW_THRESHOLD`, `MULTIXACT_MEMBER_HIGH_THRESHOLD`.
const MEMBER_LOW_THRESHOLD: u64 = 2_000_000_000;
const MEMBER_HIGH_THRESHOLD: u64 = 4_000_000_000;

impl Cluster {
    /// `ReadNextMultiXactId`.
    pub fn next_multixact(&self) -> u32 {
        self.multixact.counters().next
    }

    /// `MultiXactMemberFreezeThreshold`: `max_age`
    /// (`autovacuum_multixact_freeze_max_age`), less if the members take
    /// a lot of room.
    pub fn multixact_member_freeze_threshold(&self, max_age: u32) -> u32 {
        let mut g = self.multixact.lock();
        let (pages, c) = &mut *g;
        let oldest_offset = if c.oldest == c.next {
            c.next_offset
        } else {
            offset_of(&self.smgr, pages, c.oldest)
        };
        if oldest_offset == 0 {
            return max_age;
        }
        let members = c.next_offset.saturating_sub(oldest_offset);
        if members <= MEMBER_LOW_THRESHOLD {
            return max_age;
        }
        let fraction = (members - MEMBER_LOW_THRESHOLD) as f64
            / (MEMBER_HIGH_THRESHOLD - MEMBER_LOW_THRESHOLD) as f64;
        if fraction >= 1.0 {
            return 0;
        }
        let multixacts = c.next.wrapping_sub(c.oldest);
        let victims = (multixacts as f64 * fraction) as u32;
        (multixacts - victims).min(max_age)
    }

    /// `SetMultiXactIdLimit`: the oldest multixact still in use
    /// (`datminmxid` of database `db` named `name`) and its limits; the
    /// WARNING if the next multixact is past the new warn limit already.
    pub fn set_multixact_limit(
        &self,
        oldest: u32,
        db: u32,
        name: Option<String>,
    ) -> Option<errors::PgError> {
        let mut g = self.multixact.lock();
        g.1.oldest = oldest;
        g.1.oldest_db = db;
        let cur = g.1.next;
        let l = Limits::new(oldest, db, name);
        let warn = (!precedes(cur, l.warn)).then(|| l.warning(cur, true));
        *self
            .multixact
            .limits
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = l;
        warn
    }

    /// multixact.c `TruncateMultiXact`: the multixacts before `oldest`
    /// (the oldest `datminmxid`, of database `db`) and their members go,
    /// WAL-logged (`XLOG_MULTIXACT_TRUNCATE_ID`). ponytail: stock's LOG
    /// messages for an offset it can't find skip the truncation silently.
    pub(crate) fn truncate_multixact(&self, oldest: u32, db: u32) -> Result<()> {
        let mut g = self.multixact.lock();
        let (pages, c) = &mut *g;
        if !precedes(c.oldest, oldest) {
            return Ok(());
        }
        let oldest_offset = if oldest == c.next {
            c.next_offset
        } else {
            offset_of(&self.smgr, pages, oldest)
        };
        if oldest_offset == 0 {
            return Ok(());
        }
        let mut r = Record::new(xlog::RM_MULTIXACT_ID, TRUNCATE_ID, 0);
        r.main.u32(db).u32(oldest).u64(oldest_offset);
        self.log(&r, true)?;
        c.oldest = oldest;
        c.oldest_db = db;
        perform_truncation(&self.smgr, pages, c, oldest_offset, &mut |_| {});
        Ok(())
    }
}

impl Cluster {
    /// `GetMultiXactIdMembers`: the members of `multi` (none for the
    /// invalid one).
    pub fn multi_members(&self, multi: MultiXactId) -> Result<Vec<Member>> {
        if multi == 0 {
            return Ok(Vec::new());
        }
        let mut g = self.multixact.lock();
        let (pages, c) = &mut *g;
        if precedes(multi, c.oldest) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "MultiXactId %u does no longer exist -- apparent wraparound", multi
            ));
        }
        if !precedes(multi, c.next) {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "MultiXactId %u has not been created yet -- apparent wraparound", multi
            ));
        }
        let offset_of = |pages: &mut Pages, m: u32| {
            let m = m as u64;
            let p = pages.page(&self.smgr, offsets_page(m / OFFSETS_PER_PAGE));
            u64_at(&p[..], (m % OFFSETS_PER_PAGE) as usize * 8)
        };
        let offset = offset_of(pages, multi);
        if offset == 0 {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "MultiXact %u has invalid offset", multi
            ));
        }
        let next = offset_of(pages, next_multi(multi));
        if next == 0 {
            return Err(error!(
                sqlstate::DATA_CORRUPTED,
                "MultiXact %u has invalid next offset", multi
            ));
        }
        // ponytail: stock's errors for a next offset not past this one
        // (zero or negative member counts) read as no members here.
        Ok((offset..next.max(offset))
            .map(|o| {
                let (page, flags, at, shift) = member_at(o);
                let p = pages.page(&self.smgr, page);
                (
                    u32_at(&p[..], at),
                    Status::from_bits(u32_at(&p[..], flags) >> shift),
                )
            })
            .collect())
    }

    /// `MultiXactIdIsRunning`: whether any member is still running.
    /// ponytail: stock skips reading a lock-only multi older than any
    /// running transaction can be a member of (`OldestVisibleMXactId`);
    /// we read it.
    pub fn multi_is_running(&self, multi: MultiXactId) -> Result<bool> {
        Ok(self
            .multi_members(multi)?
            .iter()
            .any(|&(x, _)| self.xid_in_progress(x)))
    }

    /// `MultiXactIdCreateFromMembers`: a new multixact of `members`,
    /// WAL-logged as transaction `xid`; the one `x` already created of
    /// the same members if any (`mXactCacheGetBySet`), and the wraparound
    /// warning goes to `x`'s notices.
    pub(crate) fn multi_create(
        &self,
        xid: TransactionId,
        mut members: Vec<Member>,
        x: Option<&crate::xact::Transaction>,
    ) -> Result<MultiXactId> {
        members.sort();
        // matches src/backend/access/transam/multixact.c mXactCacheGetBySet
        if let Some(x) = x {
            let mut cache = x.mxact_cache.borrow_mut();
            if let Some(i) = cache.iter().position(|e| e.0 == members) {
                let e = cache.remove(i).unwrap();
                let multi = e.1;
                cache.push_front(e);
                return Ok(multi);
            }
        }
        if members.iter().filter(|m| m.1.is_update()).count() > 1 {
            // mxid_to_string(InvalidMultiXactId, ...)
            let list: Vec<String> = (members.iter())
                .map(|(x, s)| format!("{x} ({})", s.name()))
                .collect();
            let desc = format!("0 {}[{}]", members.len(), list.join(", "));
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "new multixact has more than one updating member: %s", desc
            ));
        }
        // DELAY_CHKPT_START: no checkpoint between the allocation and the
        // pages holding the new multixact.
        let _delay = (self.delay_checkpoint)
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let mut g = self.multixact.lock();
        let (pages, c) = &mut *g;
        // matches src/backend/access/transam/multixact.c GetNewMultiXactId:
        // the limits first
        {
            let l = self
                .multixact
                .limits
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !precedes(c.next, l.vac) {
                if !precedes(c.next, l.stop) {
                    return Err(l.stop_error());
                }
                if let Some(x) = x.filter(|_| !precedes(c.next, l.warn)) {
                    x.notice(l.warning(c.next, false));
                }
            }
        }
        // GetNewMultiXactId: room for the next multi's offset (recording
        // this one sets it, ExtendMultiXactOffset) and for the members
        // (ExtendMultiXactMember), each new page zeroed and logged.
        let multi = c.next;
        let next = next_multi(multi);
        if (next as u64).is_multiple_of(OFFSETS_PER_PAGE) || next == 1 {
            let pageno = next as u64 / OFFSETS_PER_PAGE;
            pages.zero(offsets_page(pageno));
            let mut r = Record::new(xlog::RM_MULTIXACT_ID, ZERO_OFF_PAGE, xid);
            r.main.u64(pageno);
            self.log(&r, false)?;
        }
        let offset = c.next_offset;
        let (mut o, mut left) = (offset, members.len() as u64);
        while left > 0 {
            if o.is_multiple_of(MEMBERS_PER_PAGE) {
                let pageno = o / MEMBERS_PER_PAGE;
                pages.zero(members_page(pageno));
                let mut r = Record::new(xlog::RM_MULTIXACT_ID, ZERO_MEM_PAGE, xid);
                r.main.u64(pageno);
                self.log(&r, false)?;
            }
            let room = MEMBERS_PER_PAGE - o % MEMBERS_PER_PAGE;
            left = left.saturating_sub(room);
            o += room;
        }
        c.next = next;
        c.next_offset += members.len() as u64;
        // GetNewMultiXactId returns without MultiXactGenLock: other backends
        // create multixacts while this one waits at the injection point.
        drop(g);
        match x {
            Some(x) => crate::injection_point!(x, "multixact-create-from-members")?,
            None => crate::injection_point!(self, "multixact-create-from-members")?,
        }
        let mut g = self.multixact.lock();
        let (pages, _) = &mut *g;
        let raw: Vec<(u32, u32)> = members.iter().map(|&(x, s)| (x, s as u32)).collect();
        // xl_multixact_create {mid, moff (8-aligned), nmembers,
        // members[] {xid, status}}
        let mut r = Record::new(xlog::RM_MULTIXACT_ID, CREATE_ID, xid);
        (r.main).u32(multi).u32(0).u64(offset).u32(raw.len() as u32);
        for &(x, s) in &raw {
            r.main.u32(x).u32(s);
        }
        // `_delay` keeps a checkpoint from writing the pages between the
        // record and the change (stock's DELAY_CHKPT_START).
        self.log(&r, false)?;
        pages.record(&self.smgr, multi, offset, &raw);
        // mXactCachePut (MAX_CACHE_ENTRIES 256)
        if let Some(x) = x {
            let mut cache = x.mxact_cache.borrow_mut();
            cache.push_front((members, multi));
            cache.truncate(256);
        }
        Ok(multi)
    }

    /// `MultiXactIdCreateFromMembers` for a caller outside the heap code
    /// (test_slru's `test_create_multixact`): `members` are (xid, status
    /// code, 0 = FOR KEY SHARE .. 5 = UPDATE); `x` logs it and caches it.
    pub fn multi_create_members(
        &self,
        x: &crate::xact::Transaction,
        members: &[(TransactionId, u8)],
    ) -> Result<MultiXactId> {
        let members = members
            .iter()
            .map(|&(xid, s)| (xid, Status::from_bits(s as u32)))
            .collect();
        self.multi_create(x.xid()?, members, Some(x))
    }

    /// `MultiXactIdExpand`: `multi` plus this transaction's `xid` with
    /// `status`, as a new multixact keeping the members still running and
    /// committed updaters; `multi` itself if that member is in it already.
    pub(crate) fn multi_expand(
        &self,
        multi: MultiXactId,
        xid: TransactionId,
        status: Status,
        x: &crate::xact::Transaction,
    ) -> Result<MultiXactId> {
        let old = self.multi_members(multi)?;
        if old.contains(&(xid, status)) {
            return Ok(multi);
        }
        let mut keep = Vec::with_capacity(old.len() + 1);
        for m in old {
            if self.xid_in_progress(m.0) || (m.1.is_update() && self.xid_did_commit(m.0)?) {
                keep.push(m);
            }
        }
        keep.push((xid, status));
        self.multi_create(xid, keep, Some(x))
    }
}

/// `multixact_redo`; `false` for an unknown record. `max_xid` is raised
/// to the members' xids.
pub fn redo(
    smgr: &Smgr,
    pages: &mut Pages,
    c: &mut Counters,
    r: &Rec,
    max_xid: &mut dyn FnMut(u32),
    log: &mut dyn FnMut(errors::PgError),
) -> Result<bool> {
    let m = &r.main;
    match r.op() {
        // {pageno int64}
        ZERO_OFF_PAGE => pages.zero(offsets_page(u64_at(m, 0))),
        ZERO_MEM_PAGE => pages.zero(members_page(u64_at(m, 0))),
        CREATE_ID => {
            let (mid, moff, n) = (u32_at(m, 0), u64_at(m, 8), u32_at(m, 16) as usize);
            let members: Vec<(u32, u32)> = (0..n)
                .map(|i| (u32_at(m, 20 + 8 * i), u32_at(m, 24 + 8 * i)))
                .collect();
            pages.record(smgr, mid, moff, &members);
            c.advance(next_multi(mid), moff + n as u64);
            for &(xid, _) in &members {
                max_xid(xid);
            }
        }
        TRUNCATE_ID => {
            // xl_multixact_truncate {oldestMultiDB, oldestMulti,
            // oldestOffset}: SetMultiXactIdLimit, then
            // PerformMembersTruncation and PerformOffsetsTruncation.
            c.oldest_db = u32_at(m, 0);
            c.oldest = u32_at(m, 4);
            perform_truncation(smgr, pages, c, u64_at(m, 8), log);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        // 1024 offsets per page; 409 groups of 4 members per page.
        assert_eq!(offsets_page(33), ("pg_multixact/offsets/0001".into(), 8192));
        assert_eq!(MEMBERS_PER_PAGE, 1636);
        assert_eq!(members_page(32).0, "pg_multixact/members/000000000000001");
        let dir = std::env::temp_dir().join(format!("mxact-test-{}", std::process::id()));
        let smgr = Smgr::new(&dir);
        let mut p = Pages::default();
        p.record(&smgr, 1, 1, &[(700, 0), (701, 1)]);
        let off = p.page(&smgr, offsets_page(0));
        assert_eq!((u64_at(&off[..], 8), u64_at(&off[..], 16)), (1, 3));
        let mem = p.page(&smgr, members_page(0));
        // offsets 1 and 2: group 0, members 1 and 2
        assert_eq!((u32_at(&mem[..], 8), u32_at(&mem[..], 12)), (700, 701));
        assert_eq!(u32_at(&mem[..], 0), 1 << 16);
        assert_eq!(member_at(5), (members_page(0), 20, 28, 8));
        assert_eq!(member_at(1636).0, members_page(1));
    }
}
