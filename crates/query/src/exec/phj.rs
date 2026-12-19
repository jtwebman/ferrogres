//! Parallel Hash: the one hash table a Parallel Hash Join's participants
//! build and probe together (the parallel-aware half of nodeHash.c and
//! nodeHashjoin.c, with barrier.c's barriers and sharedtuplestore.c's
//! batch files).
//!
//! The participants hash their shares of the inner rows into shared
//! batches: batch 0's rows in memory, the later batches' to shared
//! tuplestores ([`SharedStore`]: each participant writes its own file per
//! batch, all read them back together by chunks). Memory is accounted as
//! stock's (`ExecParallelHashTupleAlloc`: each participant fills its own
//! 32kB chunks, and preallocates a chunk at a time of a later batch's
//! estimated size); the shared state's lock is taken per chunk, not per
//! row. Past the budget (hash_mem × participants for one batch, then
//! hash_mem per batch) the batch count grows: all participants still
//! hashing repartition the rows so far into the new batches together
//! (`ExecParallelHashIncreaseNumBatches`, PHJ_GROW_BATCHES_*), until a
//! batch gets all of its parent's rows (extreme skew). With several
//! batches the participants then write their outer rows to the batches'
//! outer stores, and each takes batches to load and probe, alone or with
//! others (`ExecParallelHashJoinNewBatch`). Match flags are shared: the
//! last participant to finish probing a batch returns its unmatched inner
//! rows (RIGHT, FULL, RIGHT ANTI; `ExecParallelPrepHashTableForUnmatched`).
//!
//! ponytail: the table of a batch is built by the participant that ends
//! its load, from the rows the others loaded (stock: each inserts into the
//! shared buckets as it loads); no ELECT/ALLOCATE barrier phases (nothing
//! to allocate).

use super::ExecCx;
use super::expr::Row;
use super::hashjoin::{
    HASH_CHUNK_HEADER_SIZE, HASH_CHUNK_SIZE, HASH_CHUNK_THRESHOLD, PTR, batch_of, hash_tuple_size,
};
use super::spill::{self, Spill};
use crate::plan::cost::Params;
use errors::Result;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use storage::buffile::{SharedStore, StoreReader, StoreWriter};

/// What a participant does while it waits on a barrier (the leader reads
/// its workers' queues; a cancel ends the wait).
type Tick<'a> = &'a dyn Fn() -> Result<()>;

/// A row in memory with its hash value and size (`HJTUPLE_OVERHEAD +
/// t_len`, MAXALIGNed).
type HRow = (Row, u32, usize);

/// The build barrier's phases (`PHJ_BUILD_*`, ELECT and ALLOCATE left out).
const BUILD_HASH_INNER: u32 = 2;
const BUILD_HASH_OUTER: u32 = 3;
const BUILD_RUN: u32 = 4;
const BUILD_FREE: u32 = 5;
/// A batch barrier's phases (`PHJ_BATCH_*`).
const BATCH_LOAD: u32 = 2;
const BATCH_PROBE: u32 = 3;
const BATCH_SCAN: u32 = 4;

/// The grow barrier's phases, mod 2 (`PHJ_GROW_BATCHES_*`): ELECT, then
/// REPARTITION. REALLOCATE and DECIDE are what the participant that
/// moves the phase does ([`State::advance`]); FINISH is the move back.
const GROW_ELECT: u32 = 0;

/// A Parallel Hash's shared state (`ParallelHashJoinState`).
#[derive(Default)]
pub(crate) struct SharedHash {
    st: Mutex<State>,
    cv: Condvar,
    /// Where each participant starts looking for a batch (`distributor`).
    distributor: AtomicUsize,
}

#[derive(Default)]
struct State {
    init: bool,
    build: Barrier,
    /// The participants still hashing inner rows (`grow_batches_barrier`).
    grow: Barrier,
    nparticipants: usize,
    nbuckets: usize,
    nbuckets_orig: usize,
    nbatch: usize,
    nbatch_orig: usize,
    space_allowed: usize,
    hash_mem: usize,
    growth: Growth,
    /// Bumped when the batches are repartitioned: each participant's
    /// chunk, preallocations and counters are gone then.
    generation: u64,
    total_tuples: usize,
    batches: Vec<Batch>,
    /// While repartitioning: the batches before, and the chunks of old
    /// batch 0's rows no participant has taken yet (`chunk_work_queue`).
    old_batches: Vec<Batch>,
    chunk_queue: Vec<Vec<HRow>>,
}

#[derive(Clone, Copy, PartialEq, Default)]
enum Growth {
    #[default]
    Ok,
    NeedBatches,
    NeedBuckets,
    Disabled,
}

/// A barrier (barrier.c `Barrier`), under the state's lock.
#[derive(Default)]
struct Barrier {
    phase: u32,
    participants: usize,
    arrived: usize,
}

#[derive(Clone, Copy)]
enum Which {
    Build,
    Grow,
    Batch(usize),
}

/// `ParallelHashJoinBatch`.
#[derive(Default)]
struct Batch {
    /// Chunk bytes taken in memory, bytes preallocated while building.
    size: usize,
    estimated_size: usize,
    ntuples: usize,
    old_ntuples: usize,
    exhausted: bool,
    /// The rows in memory, in the participants' chunks: batch 0's while
    /// building, a batch's while it loads.
    chunks: Vec<Vec<HRow>>,
    /// Records: hash value, size, row ([`spill::encode_into`]); the outer
    /// ones without the size.
    inner: Option<Arc<SharedStore>>,
    outer: Option<Arc<SharedStore>>,
    barrier: Barrier,
    table: Option<Arc<Table>>,
    skip_unmatched: bool,
}

/// A batch's hash table, built: per row its hash value, match flag and
/// the next row of its bucket chain in one entry (a probe reads one line
/// per candidate, like stock's `HashJoinTuple` header), its values flat
/// (`width` per row), and per bucket (`hashvalue & (nbuckets - 1)`) its
/// newest row.
pub(crate) struct Table {
    pub entries: Vec<Entry>,
    vals: Vec<Option<types::Datum>>,
    width: usize,
    pub buckets: Vec<usize>,
}

pub(crate) struct Entry {
    pub next: usize,
    pub hash: u32,
    pub matched: AtomicBool,
}

impl Table {
    fn new(chunks: Vec<Vec<HRow>>, nbuckets: usize) -> Table {
        let mut buckets = vec![usize::MAX; nbuckets];
        let n = chunks.iter().map(Vec::len).sum();
        let width = chunks.iter().flatten().next().map_or(0, |r| r.0.len());
        let (mut entries, mut vals) = (Vec::with_capacity(n), Vec::with_capacity(n * width));
        for (i, (r, h, _)) in chunks.into_iter().flatten().enumerate() {
            let next = std::mem::replace(&mut buckets[h as usize & (nbuckets - 1)], i);
            entries.push(Entry {
                next,
                hash: h,
                matched: AtomicBool::new(false),
            });
            // (the inner rows all have the Hash node's columns)
            assert_eq!(r.len(), width);
            vals.extend(r);
        }
        Table {
            entries,
            vals,
            width,
            buckets,
        }
    }

    /// The newest row of hash value `h`'s bucket.
    pub fn head(&self, h: u32) -> usize {
        self.buckets[h as usize & (self.buckets.len() - 1)]
    }

    /// Row `j`'s values.
    pub fn row(&self, j: usize) -> &[Option<types::Datum>] {
        &self.vals[j * self.width..(j + 1) * self.width]
    }
}

impl State {
    fn barrier(&mut self, w: Which) -> &mut Barrier {
        match w {
            Which::Build => &mut self.build,
            Which::Grow => &mut self.grow,
            Which::Batch(b) => &mut self.batches[b].barrier,
        }
    }

    /// Barrier `w` moves to its next phase: what the participant that
    /// moves it does first (the elected one's work).
    fn advance(&mut self, w: Which) {
        match (w, self.barrier(w).phase) {
            // MultiExecParallelHash: growth stops, batch 0 is ready
            (Which::Build, BUILD_HASH_INNER) => {
                self.growth = Growth::Disabled;
                self.total_tuples = self.batches.iter().map(|b| b.ntuples).sum();
                self.end_load(0);
            }
            (Which::Grow, p) if p % 2 == GROW_ELECT => self.reallocate(),
            (Which::Grow, _) => self.decide(),
            (Which::Batch(b), BATCH_LOAD) => self.end_load(b),
            _ => {}
        }
        let b = self.barrier(w);
        b.phase += 1;
        b.arrived = 0;
    }

    fn end_load(&mut self, b: usize) {
        let chunks = std::mem::take(&mut self.batches[b].chunks);
        self.batches[b].table = Some(Arc::new(Table::new(chunks, self.nbuckets)));
    }

    /// PHJ_GROW_BATCHES_ELECT's elected work: more batches, the old ones
    /// kept to repartition from.
    // matches src/backend/executor/nodeHash.c ExecParallelHashIncreaseNumBatches
    fn reallocate(&mut self) {
        let old_n = self.nbatch;
        let new_n = if old_n == 1 {
            // from the participants' combined budget to hash_mem each,
            // two batches per participant
            self.space_allowed = self.hash_mem;
            let n = (self.nparticipants * 2).next_power_of_two();
            let tuples = (self.batches[0].ntuples as f64 * 2.0) / n as f64;
            self.nbuckets = (tuples.ceil() as usize).max(1024).next_power_of_two();
            n
        } else {
            old_n * 2
        };
        let mut old = self.set_up_batches(new_n);
        self.chunk_queue = std::mem::take(&mut old[0].chunks);
        self.old_batches = old;
        self.generation += 1;
        self.growth = Growth::Disabled;
    }

    /// PHJ_GROW_BATCHES_DECIDE: grow again, or stop (extreme skew); the
    /// old batches (and their files) go.
    fn decide(&mut self) {
        let old = std::mem::take(&mut self.old_batches);
        let (mut exhausted, mut skew) = (false, false);
        for i in 0..self.nbatch {
            let over = self.batches[i].estimated_size > self.space_allowed;
            exhausted |= self.batches[i].exhausted || over;
            let parent = i % old.len();
            if (old[parent].exhausted || over)
                && self.batches[i].ntuples == self.batches[parent].old_ntuples
            {
                skew = true;
            }
        }
        self.growth = if skew {
            Growth::Disabled
        } else if exhausted {
            Growth::NeedBatches
        } else {
            Growth::Ok
        };
    }

    /// `BarrierArriveAndWait`'s arrival: true if it moved the phase.
    fn arrive(&mut self, w: Which) -> bool {
        let b = self.barrier(w);
        b.arrived += 1;
        let release = b.arrived == b.participants;
        if release {
            self.advance(w);
        }
        release
    }

    /// `BarrierArriveAndDetach` (`arrive`) or `BarrierDetach`: true for
    /// the last one out.
    // matches src/backend/storage/ipc/barrier.c BarrierDetachImpl
    fn detach(&mut self, w: Which, arrive: bool) -> bool {
        let b = self.barrier(w);
        b.participants -= 1;
        let release = (arrive || b.participants > 0) && b.arrived == b.participants;
        let last = b.participants == 0;
        if release {
            self.advance(w);
        }
        last
    }

    /// `BarrierArriveAndDetachExceptLast`: true for the last one, which
    /// stays and moves the phase.
    fn detach_except_last(&mut self, w: Which) -> bool {
        let b = self.barrier(w);
        if b.participants > 1 {
            b.participants -= 1;
            return false;
        }
        self.advance(w);
        true
    }

    /// `ExecHashTableCreate`'s shared state for the planner's `dims` (rows,
    /// width, workers): sized for the participants' combined hash_mem.
    fn set_up(&mut self, cp: &Params, dims: (f64, i32, u32), useskew: bool, can_spill: bool) {
        let (nbuckets, nbatch, allowed, _) =
            cp.hash_table_dims(dims.0, dims.1, Some(dims.2), useskew);
        self.init = true;
        self.build.phase = BUILD_HASH_INNER;
        self.nparticipants = dims.2 as usize + 1;
        (self.nbuckets, self.nbuckets_orig, self.nbatch_orig) = (nbuckets, nbuckets, nbatch);
        self.hash_mem = cp.hash_mem() as usize;
        self.space_allowed = allowed;
        if !can_spill {
            (self.space_allowed, self.growth) = (usize::MAX / 2, Growth::Disabled);
        }
        self.set_up_batches(nbatch);
    }

    /// `ExecParallelHashJoinSetUpBatches`: `n` empty batches, batch 0
    /// ready to probe once built, the others to load.
    fn set_up_batches(&mut self, n: usize) -> Vec<Batch> {
        self.nbatch = n;
        let batches = (0..n)
            .map(|i| Batch {
                barrier: Barrier {
                    phase: if i == 0 { BATCH_PROBE } else { BATCH_LOAD },
                    ..Default::default()
                },
                ..Default::default()
            })
            .collect();
        std::mem::replace(&mut self.batches, batches)
    }
}

impl SharedHash {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `BarrierArriveAndWait` on barrier `w`, calling `tick` meanwhile.
    fn arrive_and_wait<'s>(
        &'s self,
        tick: Tick,
        mut st: MutexGuard<'s, State>,
        w: Which,
    ) -> Result<MutexGuard<'s, State>> {
        let start = st.barrier(w).phase;
        if st.arrive(w) {
            self.cv.notify_all();
            return Ok(st);
        }
        loop {
            st = (self.cv.wait_timeout(st, super::parallel::WAIT))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if st.barrier(w).phase != start {
                return Ok(st);
            }
            drop(st);
            let t = tick();
            st = self.lock();
            if let Err(e) = t {
                if st.barrier(w).phase == start {
                    st.barrier(w).arrived -= 1;
                }
                return Err(e);
            }
            if st.barrier(w).phase != start {
                return Ok(st);
            }
        }
    }
}

/// A participant's counters of one batch, added to the shared ones from
/// time to time (`ParallelHashJoinBatchAccessor`'s).
#[derive(Default, Clone, Copy)]
struct Counts {
    ntuples: usize,
    old_ntuples: usize,
    estimated_size: usize,
}

/// One participant's side of a Parallel Hash (`HashJoinTable` with its
/// `parallel_state`, the batch accessors).
pub(crate) struct Part {
    sh: Arc<SharedHash>,
    spill: Option<Spill>,
    /// The inner rows' columns.
    pub(crate) tys: super::sort::RowTy,
    /// The generation of the batches the fields below are of, the room
    /// left in this participant's chunk, and per batch whether it took a
    /// chunk, the bytes it has preallocated, its counters and its file.
    generation: u64,
    free: usize,
    one_chunk: Vec<bool>,
    prealloc: Vec<usize>,
    counts: Vec<Counts>,
    writers: Vec<Option<StoreWriter>>,
    /// The rows of the batch in memory in this participant's current
    /// chunk, not yet handed to the shared state.
    rows: Vec<HRow>,
    /// Attached to the build barrier, and to the grow barrier.
    attached: bool,
    growing: bool,
    pub nbatch: usize,
    nbuckets: usize,
    pub total_tuples: usize,
    pub curbatch: Option<usize>,
    pub table: Option<Arc<Table>>,
    outer: Option<StoreReader>,
    pub outer_eof: bool,
    done: Vec<bool>,
    peak: usize,
}

impl Part {
    pub fn new(sh: Arc<SharedHash>, spill: Option<Spill>) -> Part {
        Part {
            sh,
            spill,
            tys: super::sort::RowTy::from(Vec::new()),
            generation: u64::MAX,
            free: 0,
            one_chunk: Vec::new(),
            prealloc: Vec::new(),
            counts: Vec::new(),
            writers: Vec::new(),
            rows: Vec::new(),
            attached: false,
            growing: false,
            nbatch: 0,
            nbuckets: 0,
            total_tuples: 0,
            curbatch: None,
            table: None,
            outer: None,
            outer_eof: false,
            done: Vec::new(),
            peak: 0,
        }
    }

    /// `ExecHashTableCreate` and `MultiExecParallelHash`: attach to the
    /// build and, unless it's over, hash this participant's inner rows
    /// (`next`) with the others and wait for them. `dims`: the planner's
    /// rows, width and workers; `useskew`: as for `ExecChooseHashTableSize`
    /// (a Parallel Hash makes no skew buckets).
    pub fn build(
        &mut self,
        cx: &ExecCx,
        dims: (f64, i32, u32),
        useskew: bool,
        next: impl FnMut() -> Result<Option<(Row, u32)>>,
    ) -> Result<()> {
        let tick = || cx.wait_tick();
        let sh = self.sh.clone();
        let mut st = sh.lock();
        if !st.init {
            // the first participant sets the table up
            let cp = (cx.io.env.as_ref())
                .map_or_else(Params::default, |e| Params::from_guc(&e.guc.guc()));
            st.set_up(&cp, dims, useskew, self.spill.is_some());
        }
        let phase = st.build.attach();
        self.attached = true;
        if phase == BUILD_HASH_INNER {
            drop(st);
            let mut next = next;
            let tys = self.tys.clone();
            self.hash_inner(&tick, || {
                Ok(next()?.map(|(r, h)| {
                    let size = hash_tuple_size(&r, &tys);
                    (r, h, size)
                }))
            })?;
            st = sh.arrive_and_wait(&tick, sh.lock(), Which::Build)?;
        }
        self.nbatch = st.nbatch;
        self.nbuckets = st.nbuckets;
        self.total_tuples = st.total_tuples;
        self.done = vec![st.build.phase >= BUILD_FREE; st.nbatch];
        Ok(())
    }

    /// PHJ_BUILD_HASH_INNER: hash this participant's inner rows (with
    /// hash values and sizes), helping to grow the table as needed; then
    /// hand its rows, files and counters to the shared state.
    fn hash_inner(
        &mut self,
        tick: Tick,
        mut next: impl FnMut() -> Result<Option<HRow>>,
    ) -> Result<()> {
        let sh = self.sh.clone();
        let mut st = sh.lock();
        let phase = st.grow.attach();
        self.growing = true;
        self.sync(&st);
        if phase % 2 != GROW_ELECT {
            // repartitioning is under way: help
            self.increase_batches(tick, &sh, st)?;
        } else {
            drop(st);
        }
        while let Some((r, h, size)) = next()? {
            self.insert(tick, r, h, size)?;
        }
        // make the files and rows visible, add the counters
        // (sts_end_write, ExecParallelHashMergeCounters)
        self.end_writes()?;
        let mut st = sh.lock();
        self.hand_over(&mut st, 0);
        self.growing = false;
        st.detach(Which::Grow, false);
        sh.cv.notify_all();
        Ok(())
    }

    /// Bring this participant's chunk, preallocations and counters up to
    /// the current batches (`ExecParallelHashEnsureBatchAccessors`).
    fn sync(&mut self, st: &State) {
        self.nbuckets = st.nbuckets;
        if self.generation != st.generation {
            debug_assert!(self.rows.is_empty() && self.writers.iter().all(Option::is_none));
            self.generation = st.generation;
            self.nbatch = st.nbatch;
            self.free = 0;
            self.one_chunk = vec![false; st.nbatch];
            self.prealloc = vec![0; st.nbatch];
            self.counts = vec![Counts::default(); st.nbatch];
            self.writers = (0..st.nbatch).map(|_| None).collect();
        }
    }

    /// This participant's rows of batch `b` (in memory) and its counters
    /// to the shared state.
    fn hand_over(&mut self, st: &mut State, b: usize) {
        if !self.rows.is_empty() {
            st.batches[b].chunks.push(std::mem::take(&mut self.rows));
        }
        if self.generation == st.generation {
            for (bt, c) in st.batches.iter_mut().zip(&mut self.counts) {
                let c = std::mem::take(c);
                bt.ntuples += c.ntuples;
                bt.old_ntuples += c.old_ntuples;
                bt.estimated_size += c.estimated_size;
            }
        }
    }

    /// `sts_end_write` of this participant's inner files.
    fn end_writes(&mut self) -> Result<()> {
        for w in self.writers.iter_mut().filter_map(Option::take) {
            w.finish()?;
        }
        Ok(())
    }

    /// Room for a row of `size` in batch `b`'s memory: in this
    /// participant's chunk, else a new one; false (try again) if the
    /// table had to grow first (`ExecParallelHashTupleAlloc`).
    // matches src/backend/executor/nodeHash.c ExecParallelHashTupleAlloc
    fn alloc(&mut self, tick: Tick, b: usize, size: usize) -> Result<bool> {
        if size <= HASH_CHUNK_THRESHOLD && self.free >= size {
            self.free -= size;
            return Ok(true);
        }
        let sh = self.sh.clone();
        let Some(mut st) = self.help_grow(tick, &sh, sh.lock())? else {
            return Ok(false);
        };
        let chunk = if size > HASH_CHUNK_THRESHOLD {
            size + HASH_CHUNK_HEADER_SIZE
        } else {
            HASH_CHUNK_SIZE
        };
        if st.growth != Growth::Disabled {
            if self.one_chunk[0] && st.batches[0].size + chunk > st.space_allowed {
                st.growth = Growth::NeedBatches;
                st.batches[0].exhausted = true;
                return Ok(false);
            }
            if st.nbatch == 1 {
                st.batches[0].ntuples += std::mem::take(&mut self.counts[0].ntuples);
                if st.batches[0].ntuples + 1 > st.nbuckets {
                    st.growth = Growth::NeedBuckets;
                    return Ok(false);
                }
            }
        }
        st.batches[b].size += chunk;
        if size <= HASH_CHUNK_THRESHOLD {
            self.free = HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE - size;
        }
        if !self.rows.is_empty() {
            st.batches[b].chunks.push(std::mem::take(&mut self.rows));
        }
        self.one_chunk[b] = true;
        Ok(true)
    }

    /// Room for a row of `size` in later batch `b`'s estimate; false (try
    /// again) if the table had to grow first.
    // matches src/backend/executor/nodeHash.c ExecParallelHashTuplePrealloc
    fn prealloc(&mut self, tick: Tick, b: usize, size: usize) -> Result<bool> {
        let sh = self.sh.clone();
        let Some(mut st) = self.help_grow(tick, &sh, sh.lock())? else {
            return Ok(false);
        };
        let want = size.max(HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE);
        let st = &mut *st;
        let bt = &mut st.batches[b];
        if st.growth != Growth::Disabled
            && self.one_chunk[b]
            && bt.estimated_size + want + HASH_CHUNK_HEADER_SIZE > st.space_allowed
        {
            bt.exhausted = true;
            st.growth = Growth::NeedBatches;
            return Ok(false);
        }
        self.one_chunk[b] = true;
        bt.estimated_size += want + HASH_CHUNK_HEADER_SIZE;
        self.prealloc[b] = want;
        Ok(true)
    }

    /// Help grow the table if a participant asked for it; the lock back
    /// if not.
    fn help_grow<'s>(
        &mut self,
        tick: Tick,
        sh: &'s SharedHash,
        mut st: MutexGuard<'s, State>,
    ) -> Result<Option<MutexGuard<'s, State>>> {
        match st.growth {
            Growth::NeedBatches => self.increase_batches(tick, sh, st)?,
            // ExecParallelHashIncreaseNumBuckets (the table is built once loaded)
            Growth::NeedBuckets => {
                st.nbuckets *= 2;
                st.growth = Growth::Ok;
                self.free = 0;
                self.nbuckets = st.nbuckets;
            }
            _ => return Ok(Some(st)),
        }
        Ok(None)
    }

    /// `ExecParallelHashTableInsert` of a row of hash value `h` and size
    /// `size` (`HJTUPLE_OVERHEAD + t_len`).
    // matches src/backend/executor/nodeHash.c ExecParallelHashTableInsert
    fn insert(&mut self, tick: Tick, row: Row, h: u32, size: usize) -> Result<()> {
        let size = size.div_ceil(8) * 8;
        loop {
            let b = batch_of(h, self.nbuckets, self.nbatch);
            if b == 0 {
                if !self.alloc(tick, 0, size)? {
                    continue;
                }
                self.rows.push((row, h, size));
            } else {
                if self.prealloc[b] < size && !self.prealloc(tick, b, size)? {
                    continue;
                }
                self.prealloc[b] -= size;
                self.writer(b)?
                    .append_with(|buf| spill::encode_into(buf, &inner_prefix(h, size), &row))?;
            }
            self.counts[b].ntuples += 1;
            return Ok(());
        }
    }

    /// This participant's file of inner batch `b`, made on first use.
    fn writer(&mut self, b: usize) -> Result<&mut StoreWriter> {
        if self.writers[b].is_none() {
            let w = new_writer(&self.sh, self.spill.as_ref(), b, false)?;
            self.writers[b] = Some(w);
        }
        Ok(self.writers[b].as_mut().unwrap())
    }

    /// `ExecParallelHashIncreaseNumBatches` with the others still
    /// hashing, from the phase the grow barrier is in (`st` held): more
    /// batches, batch 0's rows and the old batches' files repartitioned
    /// into them, then whether to grow again or stop.
    // matches src/backend/executor/nodeHash.c ExecParallelHashIncreaseNumBatches
    fn increase_batches<'s>(
        &mut self,
        tick: Tick,
        sh: &'s SharedHash,
        mut st: MutexGuard<'s, State>,
    ) -> Result<()> {
        if st.grow.phase % 2 == GROW_ELECT {
            // ExecParallelHashCloseBatchAccessors: this participant's
            // files and rows to the shared state, then elect one to
            // reallocate (State::reallocate)
            drop(st);
            self.end_writes()?;
            st = sh.lock();
            if !self.rows.is_empty() {
                st.batches[0].chunks.push(std::mem::take(&mut self.rows));
            }
            st = sh.arrive_and_wait(tick, st, Which::Grow)?;
        }
        // PHJ_GROW_BATCHES_REPARTITION
        self.sync(&st);
        let old: Vec<_> = st.old_batches.iter().map(|b| b.inner.clone()).collect();
        drop(st);
        self.repartition_first(tick, sh)?;
        self.repartition_rest(old)?;
        let mut st = sh.lock();
        self.hand_over(&mut st, 0);
        // PHJ_GROW_BATCHES_DECIDE (State::decide)
        drop(sh.arrive_and_wait(tick, st, Which::Grow)?);
        Ok(())
    }

    /// Repartition chunks of old batch 0's rows until none is left: kept
    /// in memory or written to a later batch.
    // matches src/backend/executor/nodeHash.c ExecParallelHashRepartitionFirst
    fn repartition_first(&mut self, tick: Tick, sh: &SharedHash) -> Result<()> {
        loop {
            let Some(chunk) = sh.lock().chunk_queue.pop() else {
                return Ok(());
            };
            for (row, h, size) in chunk {
                let b = batch_of(h, self.nbuckets, self.nbatch);
                if b == 0 {
                    // (growth is disabled: never false)
                    self.alloc(tick, 0, size)?;
                    self.rows.push((row, h, size));
                } else {
                    self.counts[b].estimated_size += size;
                    self.writer(b)?
                        .append_with(|buf| spill::encode_into(buf, &inner_prefix(h, size), &row))?;
                }
                self.counts[0].old_ntuples += 1;
                self.counts[b].ntuples += 1;
            }
        }
    }

    /// Help repartition old inner batches 1..n, records copied as read.
    // matches src/backend/executor/nodeHash.c ExecParallelHashRepartitionRest
    fn repartition_rest(&mut self, old: Vec<Option<Arc<SharedStore>>>) -> Result<()> {
        for (i, store) in old.into_iter().enumerate().skip(1) {
            let Some(store) = store else { continue };
            let mut r = StoreReader::new(store);
            while let Some(rec) = r.next_record()? {
                let (h, size) = inner_header(rec);
                let b = batch_of(h, self.nbuckets, self.nbatch);
                self.counts[b].estimated_size += size;
                self.counts[b].ntuples += 1;
                self.counts[i].old_ntuples += 1;
                self.writer(b)?.append_with(|buf| {
                    buf.extend_from_slice(&(rec.len() as u32).to_le_bytes());
                    buf.extend_from_slice(rec);
                })?;
            }
        }
        Ok(())
    }

    /// An empty inner side ends the join: on to PHJ_BUILD_RUN with the
    /// others.
    pub fn skip_to_run(&mut self, cx: &ExecCx) -> Result<()> {
        let tick = || cx.wait_tick();
        let sh = self.sh.clone();
        let mut st = sh.lock();
        while st.build.phase < BUILD_RUN {
            st = sh.arrive_and_wait(&tick, st, Which::Build)?;
        }
        Ok(())
    }

    /// PHJ_BUILD_HASH_OUTER: with several batches, write this
    /// participant's outer rows (`next`) to their batches' files; then
    /// wait for the others. Nothing if probing has begun.
    // matches src/backend/executor/nodeHashjoin.c ExecParallelHashJoinPartitionOuter
    pub fn partition_outer(
        &mut self,
        cx: &ExecCx,
        mut next: impl FnMut() -> Result<Option<(Row, u32)>>,
    ) -> Result<()> {
        let sh = self.sh.clone();
        if sh.lock().build.phase != BUILD_HASH_OUTER {
            return Ok(());
        }
        if self.nbatch > 1 {
            let mut files: Vec<Option<StoreWriter>> = (0..self.nbatch).map(|_| None).collect();
            while let Some((r, h)) = next()? {
                let b = batch_of(h, self.nbuckets, self.nbatch);
                if files[b].is_none() {
                    files[b] = Some(new_writer(&sh, self.spill.as_ref(), b, true)?);
                }
                (files[b].as_mut().unwrap())
                    .append_with(|buf| spill::encode_into(buf, &h.to_le_bytes(), &r))?;
            }
            for f in files.into_iter().flatten() {
                f.finish()?;
            }
        }
        let tick = || cx.wait_tick();
        drop(sh.arrive_and_wait(&tick, sh.lock(), Which::Build)?);
        Ok(())
    }

    /// The next outer row of the current batch from its file
    /// (`ExecParallelHashJoinOuterGetTuple` past batch 0 of one).
    pub fn next_outer(&mut self) -> Result<Option<(Row, u32)>> {
        let Some(r) = &mut self.outer else {
            return Ok(None);
        };
        Ok(r.next_record()?.map(|rec| {
            let (h, row) = spill::decode_row::<4>(rec);
            (row, u32::from_le_bytes(h))
        }))
    }

    /// `ExecParallelHashJoinNewBatch`: on to a batch this participant
    /// hasn't done, loading it with whoever else is; false when none is
    /// left.
    // matches src/backend/executor/nodeHashjoin.c ExecParallelHashJoinNewBatch
    pub fn new_batch(&mut self, cx: &ExecCx) -> Result<bool> {
        let tick = || cx.wait_tick();
        if let Some(b) = self.curbatch {
            self.done[b] = true;
            self.detach_batch();
        }
        let n = self.nbatch;
        if n == 0 || self.done.iter().all(|d| *d) {
            return Ok(false);
        }
        let sh = self.sh.clone();
        let start = sh.distributor.fetch_add(1, Ordering::Relaxed) % n;
        let mut b = start;
        loop {
            if !self.done[b] {
                let mut st = sh.lock();
                let phase = st.batches[b].barrier.attach();
                if phase == BATCH_LOAD {
                    let store = st.batches[b].inner.clone();
                    self.sync(&st);
                    drop(st);
                    self.free = 0;
                    if let Some(store) = store {
                        let mut r = StoreReader::new(store);
                        while let Some(rec) = r.next_record()? {
                            let (p, row) = spill::decode_row::<8>(rec);
                            let (h, size) = inner_header(&p);
                            // (growth is disabled: never false)
                            self.alloc(&tick, b, size)?;
                            self.rows.push((row, h, size));
                        }
                    }
                    st = sh.lock();
                    if !self.rows.is_empty() {
                        st.batches[b].chunks.push(std::mem::take(&mut self.rows));
                    }
                    st = sh.arrive_and_wait(&tick, st, Which::Batch(b))?;
                }
                if phase <= BATCH_PROBE {
                    // (stays attached while probing, never waits again)
                    self.curbatch = Some(b);
                    self.table = st.batches[b].table.clone();
                    self.outer = st.batches[b].outer.clone().map(StoreReader::new);
                    self.outer_eof = false;
                    return Ok(true);
                }
                drop(st);
                // too late to help: SCAN (another returns the unmatched
                // rows) or FREE
                self.done[b] = true;
                self.curbatch = Some(b);
                self.detach_batch();
            }
            b = (b + 1) % n;
            if b == start {
                return Ok(false);
            }
        }
    }

    /// `ExecHashTableDetachBatch`: leave the current batch; the last one
    /// out frees it. Leaving while still probing means no participant
    /// returns its unmatched rows (the plan wants no more rows).
    // matches src/backend/executor/nodeHash.c ExecHashTableDetachBatch
    fn detach_batch(&mut self) {
        let Some(b) = self.curbatch.take() else {
            return;
        };
        self.table = None;
        self.outer = None;
        let mut st = self.sh.lock();
        let w = Which::Batch(b);
        let probing = st.batches[b].barrier.phase == BATCH_PROBE;
        if probing && !self.outer_eof {
            st.batches[b].skip_unmatched = true;
        }
        let attached = !probing || st.detach_except_last(w);
        if attached && st.detach(w, true) {
            let bt = &mut st.batches[b];
            (bt.table, bt.inner, bt.outer) = (None, None, None);
        }
        self.peak = self.peak.max(st.batches[b].size + st.nbuckets * PTR);
        self.sh.cv.notify_all();
    }

    /// `ExecParallelPrepHashTableForUnmatched`: true for the last
    /// participant to finish probing the current batch, which then
    /// returns its unmatched rows (unless one gave up early); the others
    /// leave it without waiting.
    // matches src/backend/executor/nodeHash.c ExecParallelPrepHashTableForUnmatched
    pub fn prep_unmatched(&mut self) -> bool {
        let Some(b) = self.curbatch else {
            return false;
        };
        let mut st = self.sh.lock();
        if !st.detach_except_last(Which::Batch(b)) {
            self.done[b] = true;
            self.peak = self.peak.max(st.batches[b].size + st.nbuckets * PTR);
            (self.curbatch, self.table, self.outer) = (None, None, None);
            return false;
        }
        debug_assert_eq!(st.batches[b].barrier.phase, BATCH_SCAN);
        if st.batches[b].skip_unmatched {
            drop(st);
            self.done[b] = true;
            self.detach_batch();
            return false;
        }
        true
    }

    /// `ExecHashTableDetach`: leave the join; the last one out frees the
    /// batches.
    pub fn detach(&mut self) {
        self.detach_batch();
        if std::mem::take(&mut self.growing) {
            // (an error while hashing)
            self.sh.lock().detach(Which::Grow, false);
            self.sh.cv.notify_all();
        }
        if !std::mem::take(&mut self.attached) {
            return;
        }
        let mut st = self.sh.lock();
        let run = st.build.phase >= BUILD_RUN;
        if st.detach(Which::Build, run) && run {
            st.batches.clear();
        }
        self.sh.cv.notify_all();
    }

    /// EXPLAIN ANALYZE's hash table numbers as this participant saw them.
    pub fn dims(&self) -> super::hashjoin::Dims {
        let st = self.sh.lock();
        super::hashjoin::Dims {
            buckets: st.nbuckets,
            buckets_orig: st.nbuckets_orig,
            batches: st.nbatch,
            batches_orig: st.nbatch_orig,
            peak: self.peak,
        }
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.detach();
    }
}

/// A participant's file of batch `b`'s inner or outer store
/// (`sts_puttuple`'s first call), the store made by the first to write.
fn new_writer(
    sh: &SharedHash,
    spill: Option<&Spill>,
    b: usize,
    outer: bool,
) -> Result<StoreWriter> {
    let spill = spill.expect("a spilling Parallel Hash has a session");
    let store = {
        let mut st = sh.lock();
        let bt = &mut st.batches[b];
        let s = if outer { &mut bt.outer } else { &mut bt.inner };
        s.get_or_insert_with(|| Arc::new(spill.store())).clone()
    };
    Ok(StoreWriter::new(store, spill.file()?))
}

/// An inner record's prefix: hash value and size.
fn inner_prefix(h: u32, size: usize) -> [u8; 8] {
    let mut p = [0; 8];
    p[..4].copy_from_slice(&h.to_le_bytes());
    p[4..].copy_from_slice(&(size as u32).to_le_bytes());
    p
}

/// The hash value and size at the start of an inner record.
fn inner_header(rec: &[u8]) -> (u32, usize) {
    let h = u32::from_le_bytes(rec[..4].try_into().unwrap());
    (
        h,
        u32::from_le_bytes(rec[4..8].try_into().unwrap()) as usize,
    )
}

impl Barrier {
    /// `BarrierAttach`: the phase it's in.
    fn attach(&mut self) -> u32 {
        self.participants += 1;
        self.phase
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::buffile::TempFiles;

    fn spill(root: &std::path::Path, pid: i32) -> Spill {
        Spill::for_test(TempFiles::new(
            &storage::Smgr::new(root),
            pid,
            Box::new(|_, _, _| {}),
        ))
    }

    fn params(work_mem_kb: f64) -> Params {
        Params {
            work_mem: work_mem_kb,
            hash_mem_multiplier: 1.0,
            ..Params::default()
        }
    }

    /// Participant `p` hashes `tuples` (hash value, size) and waits for
    /// the others.
    fn hash(sh: &Arc<SharedHash>, p: &mut Part, tuples: &[(u32, usize)]) {
        sh.lock().build.attach();
        let mut it = tuples.iter();
        let next = || {
            Ok(it
                .next()
                .map(|&(h, size)| (vec![Some(types::Datum::ByVal(h as u64))], h, size)))
        };
        p.hash_inner(&|| Ok(()), next).unwrap();
        drop(
            sh.arrive_and_wait(&|| Ok(()), sh.lock(), Which::Build)
                .unwrap(),
        );
    }

    /// The batches planned and in the end for `tuples` (hash value,
    /// size) hashed by one participant at `work_mem_kb`, and their count.
    fn batches(work_mem_kb: f64, dims: (f64, i32, u32), tuples: &[(u32, usize)]) -> (usize, usize) {
        let root = std::env::temp_dir().join(format!("phj-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let sh = Arc::new(SharedHash::default());
        let mut p = Part::new(sh.clone(), Some(spill(&root, 1)));
        sh.lock().set_up(&params(work_mem_kb), dims, true, true);
        hash(&sh, &mut p, tuples);
        let st = sh.lock();
        let n: usize = st.batches.iter().map(|b| b.ntuples).sum();
        assert_eq!(n, tuples.len());
        let r = (st.nbatch_orig, st.nbatch);
        drop(st);
        drop(p);
        let _ = std::fs::remove_dir_all(&root);
        r
    }

    /// join_hash's cases: 20000 int keys (well spread hash values), or
    /// 20000 rows of one key.
    #[test]
    fn batches_as_join_hash_expects() {
        let spread: Vec<(u32, usize)> = (0..20000u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b9), 40))
            .collect();
        let same: Vec<(u32, usize)> = (0..20000).map(|_| (0x1234_5678, 72)).collect();
        // planned right: several batches, no growth
        let (orig, end) = batches(192.0, (20000.0, 4, 2), &spread);
        assert!(orig > 1 && end == orig, "{orig} {end}");
        // underestimated: one batch planned, grows
        let (orig, end) = batches(192.0, (1000.0, 4, 1), &spread);
        assert!(orig == 1 && end > 1, "{orig} {end}");
        // skewed: grows once, then gives up
        assert_eq!(batches(128.0, (2.0, 38, 1), &same), (1, 4));
    }

    /// Three participants hash together and grow the batches together
    /// (repartitioning batch 0's chunks and the batch files); every row
    /// ends up once in its batch.
    #[test]
    fn participants_grow_together() {
        let root = std::env::temp_dir().join(format!("phj-par-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let sh = Arc::new(SharedHash::default());
        sh.lock().set_up(&params(256.0), (1000.0, 4, 2), true, true);
        let all: Vec<(u32, usize)> = (0..60000u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b9), 40))
            .collect();
        std::thread::scope(|s| {
            for (i, part) in all.chunks(20000).enumerate() {
                let (sh, root) = (&sh, &root);
                s.spawn(move || {
                    let mut p = Part::new(sh.clone(), Some(spill(root, 10 + i as i32)));
                    hash(sh, &mut p, part);
                });
            }
        });
        let st = sh.lock();
        assert!(st.nbatch > 4, "{}", st.nbatch);
        assert_eq!(
            st.batches.iter().map(|b| b.ntuples).sum::<usize>(),
            all.len()
        );
        let mut seen = Vec::new();
        for (b, bt) in st.batches.iter().enumerate() {
            let mut n = 0;
            if b == 0 {
                let t = bt.table.as_ref().unwrap();
                n = t.entries.len();
                seen.extend(t.entries.iter().map(|e| e.hash));
            } else if let Some(store) = &bt.inner {
                let mut r = StoreReader::new(store.clone());
                while let Some(rec) = r.next_record().unwrap() {
                    let (h, size) = inner_header(rec);
                    assert_eq!((batch_of(h, st.nbuckets, st.nbatch), size), (b, 40));
                    seen.push(h);
                    n += 1;
                }
            }
            assert_eq!(n, bt.ntuples);
        }
        seen.sort();
        let mut want: Vec<u32> = all.iter().map(|t| t.0).collect();
        want.sort();
        assert_eq!(seen, want);
        drop(st);
        let _ = std::fs::remove_dir_all(&root);
    }
}
