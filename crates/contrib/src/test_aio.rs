//! src/test/modules/test_aio (test_aio.c). Ferrogres does its I/O
//! synchronously (stock's `io_method=sync`), so there is no AIO subsystem
//! to poke: the functions act out what their I/O would do on the public
//! ext API. Reads go through smgr and are checked and reported as
//! bufmgr.c's readv completion callbacks would; the AIO handle and batch
//! API is a per-session flag pair with the resource owner's leak checks;
//! buffer ids are handed out by this module; `StartBufferIO` /
//! `TerminateBufferIO` keep an "I/O in progress" table other sessions wait
//! on (wait event BufferIo); the injection point functions are not
//! supported (DEVIATIONS.md).

use ext::array::{Array, Elem};
use ext::hooks::{ExecutorHook, InstrumentOptions, QueryDesc, SubXactEvent, XactEvent, XactHook};
use ext::storage::{BLCKSZ, Fork, Locator, Relation, Storage};
use ext::{
    Cx, Datum, Error, Function, Level, Library, Registry, Result, Rows, args, error, report,
    sqlstate,
};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const LIBRARY: Library = Library {
    name: "test_aio",
    register: |r: &mut Registry| {
        r.add("errno_from_string", Function::WithCx(errno_from_string));
        r.add("grow_rel", Function::WithCx(grow_rel));
        r.add("modify_rel_block", Function::WithCx(modify_rel_block));
        r.add("read_rel_block_ll", Function::WithCx(read_rel_block_ll));
        r.add("evict_rel", Function::WithCx(evict_rel));
        r.add(
            "invalidate_rel_block",
            Function::WithCx(invalidate_rel_block),
        );
        r.add("buffer_create_toy", Function::WithCx(buffer_create_toy));
        r.add(
            "buffer_call_start_io",
            Function::WithCx(buffer_call_start_io),
        );
        r.add(
            "buffer_call_terminate_io",
            Function::WithCx(buffer_call_terminate_io),
        );
        r.add("read_buffers", Function::WithCxSet(read_buffers));
        r.add(
            "read_stream_for_blocks",
            Function::WithCxSet(read_stream_for_blocks),
        );
        r.add("handle_get", Function::WithCx(handle_get));
        r.add("handle_release_last", Function::WithCx(handle_release_last));
        r.add(
            "handle_get_and_error",
            Function::WithCx(handle_get_and_error),
        );
        r.add("handle_get_twice", Function::WithCx(handle_get_twice));
        r.add("handle_get_release", Function::WithCx(handle_get_release));
        r.add("batch_start", Function::WithCx(batch_start));
        r.add("batch_end", Function::WithCx(batch_end));
        for sym in [
            "inj_io_completion_wait",
            "inj_io_completion_continue",
            "inj_io_short_read_attach",
            "inj_io_short_read_detach",
            "inj_io_reopen_attach",
            "inj_io_reopen_detach",
        ] {
            r.add(sym, Function::WithCx(unsupported));
        }
        r.executor_hook(&HOOKS);
        r.xact_hook(&HOOKS);
    },
};

type Args<'a> = &'a [Option<Datum>];

fn arg(a: Args<'_>, i: usize) -> &Datum {
    a[i].as_ref().unwrap()
}

fn void() -> Result<Option<Datum>> {
    Ok(None)
}

const INT4: Elem = Elem {
    typ: 23,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

/// `PG_IOV_MAX`.
const IOV_MAX: i32 = 128;

/// The relation and its storage.
fn open<'c>(cx: &'c dyn Cx, a: Args) -> Result<(&'c dyn Storage, Relation, Locator)> {
    let st = cx.storage()?;
    let r = st.relation(arg(a, 0).as_oid())?;
    let loc = r.locator.ok_or_else(|| {
        error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "relation \"%s\" does not have storage",
            r.name.as_str()
        )
    })?;
    Ok((st, r, loc))
}

fn guc_on(cx: &dyn Cx, name: &str) -> bool {
    cx.guc(name).ok().flatten().is_some_and(|v| v == "on")
}

/// `io_combine_limit` in blocks (shown with a unit).
fn io_combine_limit(cx: &dyn Cx) -> i32 {
    let v = cx
        .guc("io_combine_limit")
        .ok()
        .flatten()
        .unwrap_or_default();
    let n = |s: &str| s.trim().parse::<i32>().unwrap_or(16);
    let kb = BLCKSZ as i32 / 1024;
    match v {
        _ if v.ends_with("kB") => n(&v[..v.len() - 2]) / kb,
        _ if v.ends_with("MB") => n(&v[..v.len() - 2]) * 1024 / kb,
        _ => n(&v),
    }
    .max(1)
}

// matches test_aio.c errno_from_string
fn errno_from_string(_: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let sym = String::from_utf8_lossy(arg(a, 0).as_bytes());
    let sym = sym.as_ref();
    let eagain = if cfg!(target_os = "linux") { 11 } else { 35 };
    let n = match sym {
        "EIO" => 5,
        "EAGAIN" => eagain,
        "EINTR" => 4,
        "ENOSPC" => 28,
        "EROFS" => 30,
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s is not a supported errno value", sym
            ));
        }
    };
    Ok(Some(Datum::from_i32(n)))
}

// matches test_aio.c grow_rel
fn grow_rel(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (st, r, _) = open(cx, a)?;
    st.extend(&r, Fork::Main, arg(a, 1).as_i32() as u32)?;
    void()
}

// Page header fields (bufpage.h PageHeaderData).
fn u16_at(p: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([p[off], p[off + 1]])
}
fn set_u16(p: &mut [u8], off: usize, v: u16) {
    p[off..off + 2].copy_from_slice(&v.to_ne_bytes());
}
const PD_CHECKSUM: usize = 8;
const PD_FLAGS: usize = 10;
const PD_LOWER: usize = 12;
const PD_UPPER: usize = 14;
const PD_SPECIAL: usize = 16;
const PD_VALID_FLAG_BITS: u16 = 0x0007;
/// `SizeOfPageHeaderData`.
const PAGE_HEADER: u16 = 24;

/// `PageIsVerified`: (passes, checksum failure as (calculated, stored)).
/// Logs the checksum failure (`PIV_LOG_LOG`).
// matches src/backend/storage/page/bufpage.c PageIsVerified
fn verify(
    cx: &dyn Cx,
    st: &dyn Storage,
    p: &[u8],
    blk: u32,
    ignore: bool,
    zero: bool,
) -> (bool, bool) {
    let mut failure = None;
    let mut sane = false;
    if u16_at(p, PD_UPPER) != 0 {
        if st.data_checksums() {
            let c = st.page_checksum(p, blk);
            if c != u16_at(p, PD_CHECKSUM) {
                failure = Some(c);
            }
        }
        let (lower, upper, special) = (
            u16_at(p, PD_LOWER),
            u16_at(p, PD_UPPER),
            u16_at(p, PD_SPECIAL),
        );
        sane = u16_at(p, PD_FLAGS) & !PD_VALID_FLAG_BITS == 0
            && lower <= upper
            && upper <= special
            && special as usize <= BLCKSZ
            && special.is_multiple_of(8);
        if sane && failure.is_none() {
            return (true, false);
        }
    }
    if p.iter().all(|&b| b == 0) {
        return (true, false);
    }
    let Some(c) = failure else {
        return (false, false);
    };
    let stored = u16_at(p, PD_CHECKSUM);
    cx.notice(if zero {
        report!(
            Log,
            sqlstate::DATA_CORRUPTED,
            "page verification failed, calculated checksum %u but expected %u, buffer will be zeroed",
            c,
            stored
        )
    } else {
        report!(
            Log,
            sqlstate::DATA_CORRUPTED,
            "page verification failed, calculated checksum %u but expected %u",
            c,
            stored
        )
    });
    (sane && ignore, true)
}

// matches test_aio.c modify_rel_block
fn modify_rel_block(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (st, r, _) = open(cx, a)?;
    let blk = arg(a, 1).as_i32() as u32;
    let (zero, corrupt_header, corrupt_checksum) = (
        arg(a, 2).as_bool(),
        arg(a, 3).as_bool(),
        arg(a, 4).as_bool(),
    );
    // ReadBufferExtended(RBM_ZERO_ON_ERROR), then evicted: what the
    // pool had, written out, is what the file has
    st.evict_block(&r, Fork::Main, blk)?;
    let mut page = st.read_raw(&r, Fork::Main, blk)?;
    if !verify(cx, st, &page[..], blk, false, true).0 {
        page.fill(0);
    }
    if zero {
        page.fill(0);
    }
    if u16_at(&page[..], PD_LOWER) <= PAGE_HEADER && (corrupt_header || corrupt_checksum) {
        ext::storage::page_init(&mut page[..], 0);
    }
    if corrupt_header {
        set_u16(&mut page[..], PD_SPECIAL, BLCKSZ as u16 + 1);
    }
    if corrupt_checksum {
        let mut done = false;
        for _ in 0..100 {
            let old = u16_at(&page[..], PD_CHECKSUM);
            let new = old.wrapping_add(1);
            set_u16(&mut page[..], PD_CHECKSUM, new);
            cx.notice(report!(
                Log,
                sqlstate::INTERNAL_ERROR,
                "corrupting checksum of blk %u from %u to %u",
                blk,
                old,
                new
            ));
            if st.page_checksum(&page[..], blk) != new {
                done = true;
                break;
            }
        }
        if !done {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "could not corrupt checksum, what's going on?"
            ));
        }
    } else if st.data_checksums() && u16_at(&page[..], PD_UPPER) != 0 {
        // PageSetChecksum
        let c = st.page_checksum(&page[..], blk);
        set_u16(&mut page[..], PD_CHECKSUM, c);
    }
    st.write_raw(&r, Fork::Main, blk, &page)?;
    void()
}

/// What a readv completion found (`buffer_readv_encode_error`'s fields).
#[derive(Default)]
struct ReadvResult {
    error_count: u32,
    zeroed_count: u32,
    ignored_count: u32,
    checkfail_count: u32,
    first_error: u32,
    first_zeroed: u32,
    first_ignored: u32,
}

impl ReadvResult {
    fn is_error(&self) -> bool {
        self.error_count > 0
    }
    fn first_off(&self) -> u32 {
        if self.error_count > 0 {
            self.first_error
        } else if self.zeroed_count > 0 {
            self.first_zeroed
        } else {
            self.first_ignored
        }
    }
}

/// `buffer_readv_report` of a read of `nblocks` from `first`.
// matches src/backend/storage/buffer/bufmgr.c buffer_readv_report
fn readv_report(res: &ReadvResult, first: u32, nblocks: u32, path: &str, level: Level) -> Error {
    let last = first + nblocks - 1;
    let code = sqlstate::DATA_CORRUPTED;
    let first_blk = first + res.first_off();
    let (zeroed_any, ignored_any) = (res.zeroed_count > 0, res.ignored_count > 0);
    let zeroed_or_error = if res.is_error() {
        res.error_count
    } else {
        res.zeroed_count
    };
    if zeroed_any && ignored_any {
        let affected = zeroed_or_error;
        let mut e = Error::new(
            level,
            code,
            "zeroing %u page(s) and ignoring %u checksum failure(s) among blocks %u..%u of relation \"%s\"",
            args![affected, res.checkfail_count, first, last, path],
        );
        if affected > 1 {
            e = e.detail("Block %u held the first zeroed page.", args![first_blk]);
        }
        let others = (affected + res.checkfail_count) as i32 - 1;
        return e.hint(
            if others == 1 {
                "See server log for details about the other %d invalid block."
            } else {
                "See server log for details about the other %d invalid blocks."
            },
            args![others],
        );
    }
    let (affected, one, mult, det, hint) = if res.is_error() {
        (
            zeroed_or_error,
            "invalid page in block %u of relation \"%s\"",
            "%u invalid pages among blocks %u..%u of relation \"%s\"",
            "Block %u held the first invalid page.",
            "See server log for the other %u invalid block(s).",
        )
    } else if zeroed_any {
        (
            zeroed_or_error,
            "invalid page in block %u of relation \"%s\"; zeroing out page",
            "zeroing out %u invalid pages among blocks %u..%u of relation \"%s\"",
            "Block %u held the first zeroed page.",
            "See server log for the other %u zeroed block(s).",
        )
    } else {
        (
            res.checkfail_count,
            "ignoring checksum failure in block %u of relation \"%s\"",
            "ignoring %u checksum failures among blocks %u..%u of relation \"%s\"",
            "Block %u held the first ignored page.",
            "See server log for the other %u ignored block(s).",
        )
    };
    if affected == 1 {
        Error::new(level, code, one, args![first_blk, path])
    } else {
        Error::new(level, code, mult, args![affected, first, last, path])
            .detail(det, args![first_blk])
            .hint(hint, args![affected - 1])
    }
}

// matches test_aio.c read_rel_block_ll (its I/O done at once, as with
// io_method=sync; the checks are bufmgr.c buffer_readv_complete's)
fn read_rel_block_ll(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let first = arg(a, 1).as_i32() as u32;
    let nblocks = arg(a, 2).as_i32();
    let wait_complete = arg(a, 3).as_bool();
    let (batch_enter, batch_exit) = (arg(a, 4).as_bool(), arg(a, 6).as_bool());
    if nblocks <= 0 || nblocks > IOV_MAX {
        return Err(error!(sqlstate::INTERNAL_ERROR, "nblocks is out of range"));
    }
    let nblocks = nblocks as u32;
    let (st, r, loc) = open(cx, a)?;
    let path = st.rel_path(&r, Fork::Main)?;
    // create_toy_buffer: the blocks' buffers, not valid
    for b in first..first + nblocks {
        st.evict_block(&r, Fork::Main, b)?;
    }
    let zero = arg(a, 7).as_bool() || guc_on(cx, "zero_damaged_pages");
    let ignore = guc_on(cx, "ignore_checksum_failure");
    if batch_enter {
        batch_start(cx, a)?;
    }
    let mut res = ReadvResult::default();
    let mut valid = Vec::new();
    for off in 0..nblocks {
        let blk = first + off;
        let page = st.read_raw(&r, Fork::Main, blk)?;
        let (ok, checkfail) = verify(cx, st, &page[..], blk, ignore, zero);
        let (invalid, zeroed, ignored) = (!ok && !zero, !ok && zero, ok && checkfail);
        if invalid && res.error_count == 0 {
            res.first_error = off;
        }
        if zeroed && res.zeroed_count == 0 {
            res.first_zeroed = off;
        }
        if ignored && res.ignored_count == 0 {
            res.first_ignored = off;
        }
        res.error_count += invalid as u32;
        res.zeroed_count += zeroed as u32;
        res.ignored_count += ignored as u32;
        res.checkfail_count += checkfail as u32;
        if ok && !checkfail || zeroed {
            valid.push((blk, zeroed));
        }
        if invalid || checkfail || zeroed {
            // the server log learns of each block at once
            let one = ReadvResult {
                error_count: invalid as u32,
                zeroed_count: zeroed as u32,
                ignored_count: ignored as u32,
                checkfail_count: checkfail as u32,
                first_error: off,
                first_zeroed: off,
                first_ignored: off,
            };
            cx.notice(readv_report(&one, first, nblocks, &path, Level::Log));
        }
    }
    if res.checkfail_count > 0 {
        st.report_checksum_failures(loc.db, res.checkfail_count)?;
    }
    if batch_exit {
        batch_end(cx, a)?;
    }
    // the blocks read stay in the pool, valid (zeroed ones as zeros)
    for (b, zeroed) in valid {
        let _ = if zeroed {
            st.read_page_zero_on_error(&r, Fork::Main, b)
        } else {
            st.read_page(&r, Fork::Main, b)
        };
    }
    if wait_complete && (res.error_count + res.zeroed_count + res.ignored_count) > 0 {
        if res.is_error() {
            return Err(readv_report(&res, first, nblocks, &path, Level::Error));
        }
        cx.notice(readv_report(&res, first, nblocks, &path, Level::Warning));
    }
    void()
}

/// Every fork's blocks out of the pool (`EvictRelUnpinnedBuffers`).
// matches test_aio.c evict_rel
fn evict_rel(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (st, r, _) = open(cx, a)?;
    for f in [Fork::Main, Fork::Fsm, Fork::Vm, Fork::Init] {
        if !st.fork_exists(&r, f)? {
            continue;
        }
        for b in 0..st.nblocks(&r, f)? {
            st.evict_block(&r, f, b)?;
        }
    }
    void()
}

// matches test_aio.c invalidate_rel_block
fn invalidate_rel_block(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (st, r, _) = open(cx, a)?;
    st.evict_block(&r, Fork::Main, arg(a, 1).as_i32() as u32)?;
    void()
}

// --- buffers and their I/O state ---

type Tag = (Locator, u32);

/// Shared: the buffer ids handed out (a temporary relation's negative,
/// as local buffers'), and the blocks with I/O in progress (by pid).
#[derive(Default)]
struct Bufs {
    tags: Vec<(Relation, u32)>,
    ids: HashMap<Tag, i32>,
    in_progress: HashMap<Tag, i32>,
}

#[derive(Default)]
struct Shared {
    bufs: Mutex<Bufs>,
    /// Signalled when an I/O ends (`ConditionVariableBroadcast` of the
    /// buffer's I/O CV).
    io_done: Condvar,
}

fn shared(cx: &dyn Cx) -> Result<Arc<Shared>> {
    let s = cx.shared_state("test_aio", &mut || Arc::new(Shared::default()))?;
    s.downcast::<Shared>()
        .map_err(|_| error!(sqlstate::INTERNAL_ERROR, "test_aio shared state"))
}

fn lock(sh: &Shared) -> std::sync::MutexGuard<'_, Bufs> {
    sh.bufs.lock().unwrap_or_else(|e| e.into_inner())
}

/// The buffer id of `blk` of `r`.
fn buffer_id(sh: &Shared, r: &Relation, loc: Locator, blk: u32) -> i32 {
    let mut b = lock(sh);
    let n = b.tags.len() as i32 + 1;
    let id = *b.ids.entry((loc, blk)).or_insert(n);
    if id == n {
        b.tags.push((r.clone(), blk));
    }
    if loc.backend.is_some() { -id } else { id }
}

fn buffer_tag(sh: &Shared, buf: i32) -> Result<(Relation, u32)> {
    let b = lock(sh);
    (b.tags
        .get((buf.unsigned_abs() as usize).wrapping_sub(1))
        .cloned())
    .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "bad buffer ID: %d", buf))
}

/// Wait while another session has I/O on `tag` in progress (`WaitIO`).
fn wait_io(cx: &dyn Cx, sh: &Shared, tag: Tag) -> Result<()> {
    let me = cx.backend_pid();
    let busy = |b: &Bufs| b.in_progress.get(&tag).is_some_and(|&p| p != me);
    if !busy(&lock(sh)) {
        return Ok(());
    }
    cx.wait_event("IPC", "BufferIo", &mut || {
        let mut b = lock(sh);
        while busy(&b) {
            b = (sh.io_done.wait_timeout(b, Duration::from_millis(100)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            cx.check_for_interrupts()?;
        }
        Ok(())
    })
}

/// The pool's copy of the block is valid (`BM_VALID`).
fn valid(st: &dyn Storage, r: &Relation, blk: u32) -> Result<bool> {
    st.is_cached(r, Fork::Main, blk)
}

// matches test_aio.c buffer_create_toy: the block's buffer, not valid
fn buffer_create_toy(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (st, r, loc) = open(cx, a)?;
    let blk = arg(a, 1).as_i32() as u32;
    st.evict_block(&r, Fork::Main, blk)?;
    Ok(Some(Datum::from_i32(buffer_id(
        &*shared(cx)?,
        &r,
        loc,
        blk,
    ))))
}

// matches test_aio.c buffer_call_start_io (StartSharedBufferIO,
// StartLocalBufferIO): whether the caller may do the I/O
fn buffer_call_start_io(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (buf, for_input, wait) = (arg(a, 0).as_i32(), arg(a, 1).as_bool(), arg(a, 2).as_bool());
    let sh = shared(cx)?;
    let st = cx.storage()?;
    let (r, blk) = buffer_tag(&sh, buf)?;
    let loc = r.locator.unwrap();
    let done = |st: &dyn Storage| -> Result<bool> { Ok(for_input && valid(st, &r, blk)?) };
    // local buffers have no I/O in progress
    if buf < 0 {
        return Ok(Some(Datum::from_bool(!done(st)?)));
    }
    loop {
        if lock(&sh).in_progress.contains_key(&(loc, blk)) {
            if !wait {
                return Ok(Some(Datum::from_bool(false)));
            }
            wait_io(cx, &sh, (loc, blk))?;
            // (our own I/O: wait_io returned at once)
            if lock(&sh).in_progress.contains_key(&(loc, blk)) {
                return Ok(Some(Datum::from_bool(false)));
            }
            continue;
        }
        if done(st)? {
            return Ok(Some(Datum::from_bool(false)));
        }
        let mut b = lock(&sh);
        if b.in_progress.contains_key(&(loc, blk)) {
            continue;
        }
        b.in_progress.insert((loc, blk), cx.backend_pid());
        return Ok(Some(Datum::from_bool(true)));
    }
}

// matches test_aio.c buffer_call_terminate_io (TerminateBufferIO)
fn buffer_call_terminate_io(cx: &dyn Cx, a: Args) -> Result<Option<Datum>> {
    let (buf, for_input, succeed) = (arg(a, 0).as_i32(), arg(a, 1).as_bool(), arg(a, 2).as_bool());
    let sh = shared(cx)?;
    let st = cx.storage()?;
    let (r, blk) = buffer_tag(&sh, buf)?;
    if for_input && succeed {
        // BM_VALID: the block is in the pool
        let _ = st.read_page(&r, Fork::Main, blk);
    }
    lock(&sh).in_progress.remove(&(r.locator.unwrap(), blk));
    sh.io_done.notify_all();
    void()
}

/// `StartReadBuffers` of up to `max` blocks from `first`: whether I/O is
/// needed, and for how many blocks (a hit is one block; misses combine
/// up to the next hit or block with I/O in progress).
// matches src/backend/storage/buffer/bufmgr.c StartReadBuffersImpl
fn start_read(
    cx: &dyn Cx,
    st: &dyn Storage,
    sh: &Shared,
    r: &Relation,
    first: u32,
    max: i32,
) -> Result<(bool, i32)> {
    let loc = r.locator.unwrap();
    let busy =
        |blk: u32| (lock(sh).in_progress.get(&(loc, blk))).is_some_and(|&p| p != cx.backend_pid());
    wait_io(cx, sh, (loc, first))?;
    if valid(st, r, first)? {
        return Ok((false, 1));
    }
    let mut n = 1;
    while n < max {
        let blk = first + n as u32;
        if busy(blk) || valid(st, r, blk)? {
            break;
        }
        n += 1;
    }
    Ok((true, n))
}

fn buffers_array(ids: Vec<i32>) -> Datum {
    Array::from_items(
        INT4.typ,
        ids.into_iter().map(|i| Some(Datum::from_i32(i))).collect(),
    )
    .encode(&INT4)
}

// matches test_aio.c read_buffers
fn read_buffers(cx: &dyn Cx, a: Args) -> Result<Rows> {
    let (st, r, loc) = open(cx, a)?;
    let (start, nblocks) = (arg(a, 1).as_i32() as u32, arg(a, 2).as_i32());
    let sh = shared(cx)?;
    let limit = io_combine_limit(cx);
    let mut ops = Vec::new();
    let mut done = 0;
    while done < nblocks {
        let first = start + done as u32;
        let (io, n) = start_read(cx, st, &sh, &r, first, (nblocks - done).min(limit))?;
        ops.push((done, first, io, n));
        done += n;
    }
    // WaitReadBuffers
    for &(_, first, io, n) in &ops {
        for b in first..first + n as u32 {
            if io || !valid(st, &r, b)? {
                st.read_page(&r, Fork::Main, b)?;
            }
        }
    }
    let rows: Vec<Result<Vec<Option<Datum>>>> = (ops.into_iter())
        .map(|(off, first, io, n)| {
            let ids = (first..first + n as u32)
                .map(|b| buffer_id(&sh, &r, loc, b))
                .collect();
            Ok(vec![
                Some(Datum::from_i32(off)),
                Some(Datum::from_i32(first as i32)),
                Some(Datum::from_bool(io)),
                Some(Datum::from_bool(false)),
                Some(Datum::from_i32(n)),
                Some(buffers_array(ids)),
            ])
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

// matches test_aio.c read_stream_for_blocks
fn read_stream_for_blocks(cx: &dyn Cx, a: Args) -> Result<Rows> {
    let (st, r, loc) = open(cx, a)?;
    let arr = Array::decode(arg(a, 1).as_bytes(), &INT4)?;
    if arr.ndim() != 1 || arr.items.iter().any(Option::is_none) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "expected 1 dimensional int4 array"
        ));
    }
    let sh = shared(cx)?;
    let mut rows = Vec::new();
    for (i, d) in arr.items.iter().enumerate() {
        let blk = d.as_ref().unwrap().as_i32() as u32;
        st.read_page(&r, Fork::Main, blk)?;
        rows.push(Ok(vec![
            Some(Datum::from_i32(i as i32)),
            Some(Datum::from_i32(blk as i32)),
            Some(Datum::from_i32(buffer_id(&sh, &r, loc, blk))),
        ]));
    }
    Ok(Box::new(rows.into_iter()))
}

// --- AIO handles and batch mode (aio.c) ---

/// The session's AIO state: a handle handed out, `last_handle` set, in
/// batch mode.
#[derive(Default)]
struct Session {
    handed_out: bool,
    last_handle: bool,
    batch: bool,
}

fn with_session<R>(cx: &dyn Cx, f: impl FnOnce(&mut Session) -> R) -> Result<R> {
    let s = ext::lang::session_state::<Session>(cx, "test_aio")?;
    Ok(f(&mut s.borrow_mut()))
}

// matches src/backend/storage/aio/aio.c pgaio_io_acquire_nb
fn acquire(cx: &dyn Cx) -> Result<()> {
    with_session(cx, |s| {
        if s.handed_out {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "API violation: Only one IO can be handed out"
            ));
        }
        s.handed_out = true;
        Ok(())
    })?
}

// matches src/backend/storage/aio/aio.c pgaio_io_release
fn release(cx: &dyn Cx) -> Result<()> {
    with_session(cx, |s| {
        if !s.handed_out {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "release in unexpected state"
            ));
        }
        s.handed_out = false;
        Ok(())
    })?
}

fn handle_get(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    acquire(cx)?;
    with_session(cx, |s| s.last_handle = true)?;
    void()
}

fn handle_release_last(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    if !with_session(cx, |s| s.last_handle)? {
        return Err(error!(sqlstate::INTERNAL_ERROR, "no handle"));
    }
    release(cx)?;
    void()
}

fn handle_get_and_error(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    acquire(cx)?;
    Err(error!(sqlstate::INTERNAL_ERROR, "as you command"))
}

fn handle_get_twice(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    acquire(cx)?;
    acquire(cx)?;
    void()
}

fn handle_get_release(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    acquire(cx)?;
    release(cx)?;
    void()
}

// matches src/backend/storage/aio/aio.c pgaio_enter_batchmode
fn batch_start(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    with_session(cx, |s| {
        if s.batch {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "starting batch while batch already in progress"
            ));
        }
        s.batch = true;
        Ok(())
    })??;
    void()
}

fn batch_end(cx: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    with_session(cx, |s| s.batch = false)?;
    void()
}

fn unsupported(_: &dyn Cx, _: Args) -> Result<Option<Datum>> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "test_aio's injection point functions are not supported"
    ))
}

struct Hooks;
static HOOKS: Hooks = Hooks;

/// The portal's resource owner going away: a handle still handed out
/// leaked (`pgaio_io_release_resowner`).
impl ExecutorHook for Hooks {
    fn start(&self, _: &dyn Cx, q: &dyn QueryDesc) -> Result<Option<InstrumentOptions>> {
        Ok((q.nesting_level() == 0).then(InstrumentOptions::default))
    }

    fn end(&self, cx: &dyn Cx, _: &dyn QueryDesc) -> Result<()> {
        let (leaked, batch) = with_session(cx, |s| {
            (
                std::mem::take(&mut s.handed_out),
                std::mem::take(&mut s.batch),
            )
        })?;
        if leaked {
            cx.notice(report!(Warning, sqlstate::WARNING, "leaked AIO handle"));
        }
        // ponytail: stock checks at the end of the (sub)transaction
        // (AtEOXact_Aio), but notices of our transaction callbacks only
        // reach the server log; no batch outlives a statement anyway
        if batch {
            cx.notice(report!(
                Warning,
                sqlstate::WARNING,
                "open AIO batch at end of (sub-)transaction"
            ));
        }
        Ok(())
    }
}

/// An error lets go of the handle and leaves batch mode quietly
/// (`pgaio_error_cleanup`).
impl XactHook for Hooks {
    fn xact(&self, cx: &dyn Cx, event: XactEvent) -> Result<()> {
        if event == XactEvent::Abort {
            with_session(cx, |s| (s.handed_out, s.batch) = (false, false))?;
        }
        Ok(())
    }

    fn subxact(&self, cx: &dyn Cx, event: SubXactEvent, _: u32) -> Result<()> {
        if event == SubXactEvent::Abort {
            with_session(cx, |s| (s.handed_out, s.batch) = (false, false))?;
        }
        Ok(())
    }
}
