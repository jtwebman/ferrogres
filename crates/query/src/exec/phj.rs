//! Parallel Hash: the one hash table a Parallel Hash Join's participants
//! build and probe together (the parallel-aware half of nodeHash.c and
//! nodeHashjoin.c, with barrier.c's barriers and sharedtuplestore.c's
//! batch files).
//!
//! The participants hash their shares of the inner rows into shared
//! batches: batch 0's rows in memory, the later batches' to shared
//! temporary files ([`SharedFile`]). Memory is accounted as stock's
//! (`ExecParallelHashTupleAlloc`: each participant fills its own 32kB
//! chunks, and preallocates a chunk at a time of a later batch's estimated
//! size). Past the budget (hash_mem × participants for one batch, then
//! hash_mem per batch) the batch count grows, the rows so far going to
//! their new batches (`ExecParallelHashIncreaseNumBatches`), until a batch
//! gets all of its parent's rows (extreme skew). With several batches the
//! participants then write their outer rows to the batches' outer files,
//! and each takes batches to load and probe, alone or with others
//! (`ExecParallelHashJoinNewBatch`). Match flags are shared: the last
//! participant to finish probing a batch returns its unmatched inner rows
//! (RIGHT, FULL, RIGHT ANTI; `ExecParallelPrepHashTableForUnmatched`).
//!
//! ponytail: one lock over the whole state, and the participant that finds
//! the batches must grow repartitions all of the rows alone while the
//! others wait on the lock (stock: they all help, PHJ_GROW_BATCHES_*); no
//! ELECT/ALLOCATE barrier phases (nothing to allocate).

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
use storage::buffile::SharedFile;

/// The build barrier's phases (`PHJ_BUILD_*`, ELECT and ALLOCATE left out).
const BUILD_HASH_INNER: u32 = 2;
const BUILD_HASH_OUTER: u32 = 3;
const BUILD_RUN: u32 = 4;
const BUILD_FREE: u32 = 5;
/// A batch barrier's phases (`PHJ_BATCH_*`).
const BATCH_LOAD: u32 = 2;
const BATCH_PROBE: u32 = 3;
const BATCH_SCAN: u32 = 4;

/// Rows a participant hashes or loads per turn of the lock.
const GROUP: usize = 64;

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
    nparticipants: usize,
    nbuckets: usize,
    nbuckets_orig: usize,
    nbatch: usize,
    nbatch_orig: usize,
    space_allowed: usize,
    hash_mem: usize,
    growth: Growth,
    /// Bumped when the batches are repartitioned: each participant's
    /// chunk and preallocations are gone then.
    generation: u64,
    total_tuples: usize,
    batches: Vec<Batch>,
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
    /// The rows in memory with their hash values and sizes: batch 0's
    /// while building, a batch's while it loads.
    rows: Vec<(Row, u32, usize)>,
    inner: Option<Arc<SharedFile>>,
    outer: Option<Arc<SharedFile>>,
    barrier: Barrier,
    table: Option<Arc<Table>>,
    skip_unmatched: bool,
}

/// A batch's hash table, built: its rows with their hash values, match
/// flags and the next row of their bucket chains, and per bucket
/// (`hashvalue & (nbuckets - 1)`) its newest row.
pub(crate) struct Table {
    pub rows: Vec<Row>,
    pub hashes: Vec<u32>,
    pub next: Vec<usize>,
    pub buckets: Vec<usize>,
    pub matched: Vec<AtomicBool>,
}

impl Table {
    fn new(rows: Vec<(Row, u32, usize)>, nbuckets: usize) -> Table {
        let mut buckets = vec![usize::MAX; nbuckets];
        let n = rows.len();
        let (mut out, mut hashes, mut next) = (
            Vec::with_capacity(n),
            Vec::with_capacity(n),
            Vec::with_capacity(n),
        );
        for (i, (r, h, _)) in rows.into_iter().enumerate() {
            next.push(std::mem::replace(
                &mut buckets[h as usize & (nbuckets - 1)],
                i,
            ));
            out.push(r);
            hashes.push(h);
        }
        Table {
            matched: out.iter().map(|_| AtomicBool::new(false)).collect(),
            rows: out,
            hashes,
            next,
            buckets,
        }
    }

    /// The newest row of hash value `h`'s bucket.
    pub fn head(&self, h: u32) -> usize {
        self.buckets[h as usize & (self.buckets.len() - 1)]
    }
}

impl State {
    fn barrier(&mut self, w: Which) -> &mut Barrier {
        match w {
            Which::Build => &mut self.build,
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
            (Which::Batch(b), BATCH_LOAD) => self.end_load(b),
            _ => {}
        }
        let b = self.barrier(w);
        b.phase += 1;
        b.arrived = 0;
    }

    fn end_load(&mut self, b: usize) {
        let rows = std::mem::take(&mut self.batches[b].rows);
        self.batches[b].table = Some(Arc::new(Table::new(rows, self.nbuckets)));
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

    /// `BarrierArriveAndWait` on barrier `w`; the leader keeps reading
    /// its workers' queues meanwhile.
    fn arrive_and_wait<'s>(
        &'s self,
        cx: &ExecCx,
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
            let tick = cx.wait_tick();
            st = self.lock();
            if let Err(e) = tick {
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

/// One participant's side of a Parallel Hash (`HashJoinTable` with its
/// `parallel_state`, the batch accessors).
pub(crate) struct Part {
    sh: Arc<SharedHash>,
    spill: Option<Spill>,
    /// The generation of the batches the fields below are of, the room
    /// left in this participant's chunk, and per batch whether it took a
    /// chunk and the bytes it has preallocated.
    generation: u64,
    free: usize,
    one_chunk: Vec<bool>,
    prealloc: Vec<usize>,
    /// Attached to the build barrier.
    attached: bool,
    pub nbatch: usize,
    nbuckets: usize,
    pub total_tuples: usize,
    pub curbatch: Option<usize>,
    pub table: Option<Arc<Table>>,
    outer_file: Option<Arc<SharedFile>>,
    pub outer_eof: bool,
    done: Vec<bool>,
    peak: usize,
}

impl Part {
    pub fn new(sh: Arc<SharedHash>, spill: Option<Spill>) -> Part {
        Part {
            sh,
            spill,
            generation: u64::MAX,
            free: 0,
            one_chunk: Vec::new(),
            prealloc: Vec::new(),
            attached: false,
            nbatch: 0,
            nbuckets: 0,
            total_tuples: 0,
            curbatch: None,
            table: None,
            outer_file: None,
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
        mut next: impl FnMut() -> Result<Option<(Row, u32)>>,
    ) -> Result<()> {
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
            let mut group = Vec::with_capacity(GROUP);
            loop {
                let row = next()?;
                let end = row.is_none();
                group.extend(row);
                if group.len() == GROUP || end {
                    let mut st = sh.lock();
                    for (r, h) in group.drain(..) {
                        let size = hash_tuple_size(&r);
                        self.insert(&mut st, r, h, size)?;
                    }
                }
                if end {
                    break;
                }
            }
            st = sh.arrive_and_wait(cx, sh.lock(), Which::Build)?;
        }
        self.nbatch = st.nbatch;
        self.nbuckets = st.nbuckets;
        self.total_tuples = st.total_tuples;
        self.done = vec![st.build.phase >= BUILD_FREE; st.nbatch];
        Ok(())
    }

    /// Bring this participant's chunk and preallocations up to the
    /// current batches (`ExecParallelHashEnsureBatchAccessors`).
    fn sync(&mut self, st: &State) {
        if self.generation != st.generation {
            self.generation = st.generation;
            self.free = 0;
            self.one_chunk = vec![false; st.nbatch];
            self.prealloc = vec![0; st.nbatch];
        }
    }

    /// Room for a row of `size` in batch `b`, in this participant's chunk
    /// or a new one (`ExecParallelHashTupleAlloc` cleared to allocate).
    fn alloc(&mut self, st: &mut State, b: usize, size: usize) {
        if size <= HASH_CHUNK_THRESHOLD && self.free >= size {
            self.free -= size;
            return;
        }
        if size > HASH_CHUNK_THRESHOLD {
            st.batches[b].size += size + HASH_CHUNK_HEADER_SIZE;
        } else {
            st.batches[b].size += HASH_CHUNK_SIZE;
            self.free = HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE - size;
        }
        self.one_chunk[b] = true;
    }

    /// Help grow the table if a participant asked for it: true if it grew.
    fn help_grow(&mut self, st: &mut State) -> Result<bool> {
        match st.growth {
            Growth::NeedBatches => self.increase_batches(st)?,
            // ExecParallelHashIncreaseNumBuckets (the table is built once loaded)
            Growth::NeedBuckets => {
                st.nbuckets *= 2;
                st.growth = Growth::Ok;
                self.free = 0;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `ExecParallelHashTableInsert` of a row of hash value `h` and size
    /// `size` (`HJTUPLE_OVERHEAD + t_len`).
    // matches src/backend/executor/nodeHash.c ExecParallelHashTableInsert,
    // ExecParallelHashTupleAlloc, ExecParallelHashTuplePrealloc
    fn insert(&mut self, st: &mut State, row: Row, h: u32, size: usize) -> Result<()> {
        let size = size.div_ceil(8) * 8;
        loop {
            self.sync(st);
            let b = batch_of(h, st.nbuckets, st.nbatch);
            if b == 0 {
                if size > HASH_CHUNK_THRESHOLD || self.free < size {
                    if self.help_grow(st)? {
                        continue;
                    }
                    let chunk = if size > HASH_CHUNK_THRESHOLD {
                        size + HASH_CHUNK_HEADER_SIZE
                    } else {
                        HASH_CHUNK_SIZE
                    };
                    if st.growth != Growth::Disabled {
                        if self.one_chunk[0] && st.batches[0].size + chunk > st.space_allowed {
                            st.growth = Growth::NeedBatches;
                            st.batches[0].exhausted = true;
                            continue;
                        }
                        if st.nbatch == 1 && st.batches[0].ntuples + 1 > st.nbuckets {
                            st.growth = Growth::NeedBuckets;
                            continue;
                        }
                    }
                }
                self.alloc(st, 0, size);
                st.batches[0].rows.push((row, h, size));
                st.batches[0].ntuples += 1;
                return Ok(());
            }
            if self.prealloc[b] < size {
                if self.help_grow(st)? {
                    continue;
                }
                let want = size.max(HASH_CHUNK_SIZE - HASH_CHUNK_HEADER_SIZE);
                let bt = &mut st.batches[b];
                if st.growth != Growth::Disabled
                    && self.one_chunk[b]
                    && bt.estimated_size + want + HASH_CHUNK_HEADER_SIZE > st.space_allowed
                {
                    bt.exhausted = true;
                    st.growth = Growth::NeedBatches;
                    continue;
                }
                self.one_chunk[b] = true;
                bt.estimated_size += want + HASH_CHUNK_HEADER_SIZE;
                self.prealloc[b] = want;
            }
            self.prealloc[b] -= size;
            put(&mut st.batches[b].inner, self.spill.as_ref(), h, &row)?;
            st.batches[b].ntuples += 1;
            return Ok(());
        }
    }

    /// `ExecParallelHashIncreaseNumBatches`, done alone: more batches,
    /// batch 0's rows and the old batches' files repartitioned into them,
    /// then whether to grow again or stop (extreme skew).
    // matches src/backend/executor/nodeHash.c ExecParallelHashIncreaseNumBatches,
    // ExecParallelHashRepartitionFirst, ExecParallelHashRepartitionRest
    fn increase_batches(&mut self, st: &mut State) -> Result<()> {
        let old_n = st.nbatch;
        let new_n = if old_n == 1 {
            // from the participants' combined budget to hash_mem each,
            // two batches per participant
            st.space_allowed = st.hash_mem;
            let n = (st.nparticipants * 2).next_power_of_two();
            let tuples = (st.batches[0].ntuples as f64 * 2.0) / n as f64;
            st.nbuckets = (tuples.ceil() as usize).max(1024).next_power_of_two();
            n
        } else {
            old_n * 2
        };
        let mut old = st.set_up_batches(new_n);
        st.generation += 1;
        st.growth = Growth::Disabled;
        self.sync(st);
        for (row, h, size) in std::mem::take(&mut old[0].rows) {
            let b = batch_of(h, st.nbuckets, new_n);
            if b == 0 {
                self.alloc(st, 0, size);
                st.batches[0].rows.push((row, h, size));
            } else {
                st.batches[b].estimated_size += size;
                put(&mut st.batches[b].inner, self.spill.as_ref(), h, &row)?;
            }
            st.batches[0].old_ntuples += 1;
            st.batches[b].ntuples += 1;
        }
        for (i, ob) in old.iter_mut().enumerate().skip(1) {
            let Some(f) = ob.inner.take() else { continue };
            while let Some((h, row)) = get(&f)? {
                let size = hash_tuple_size(&row).div_ceil(8) * 8;
                let b = batch_of(h, st.nbuckets, new_n);
                st.batches[b].estimated_size += size;
                st.batches[b].ntuples += 1;
                st.batches[i].old_ntuples += 1;
                put(&mut st.batches[b].inner, self.spill.as_ref(), h, &row)?;
            }
        }
        // PHJ_GROW_BATCHES_DECIDE
        let (mut exhausted, mut skew) = (false, false);
        for i in 0..new_n {
            let over = st.batches[i].estimated_size > st.space_allowed;
            exhausted |= st.batches[i].exhausted || over;
            let parent = i % old_n;
            if (old[parent].exhausted || over)
                && st.batches[i].ntuples == st.batches[parent].old_ntuples
            {
                skew = true;
            }
        }
        st.growth = if skew {
            Growth::Disabled
        } else if exhausted {
            Growth::NeedBatches
        } else {
            Growth::Ok
        };
        Ok(())
    }

    /// An empty inner side ends the join: on to PHJ_BUILD_RUN with the
    /// others.
    pub fn skip_to_run(&mut self, cx: &ExecCx) -> Result<()> {
        let sh = self.sh.clone();
        let mut st = sh.lock();
        while st.build.phase < BUILD_RUN {
            st = sh.arrive_and_wait(cx, st, Which::Build)?;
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
            let mut files: Vec<Option<Arc<SharedFile>>> = vec![None; self.nbatch];
            while let Some((r, h)) = next()? {
                let b = batch_of(h, self.nbuckets, self.nbatch);
                if files[b].is_none() {
                    let mut st = sh.lock();
                    let f = &mut st.batches[b].outer;
                    if f.is_none() {
                        *f = Some(Arc::new(shared_file(self.spill.as_ref())?));
                    }
                    files[b] = f.clone();
                }
                let rec = spill::encode_row(&h.to_le_bytes(), &r);
                files[b].as_ref().unwrap().append(&rec[4..])?;
            }
        }
        drop(sh.arrive_and_wait(cx, sh.lock(), Which::Build)?);
        Ok(())
    }

    /// The next outer row of the current batch from its file
    /// (`ExecParallelHashJoinOuterGetTuple` past batch 0 of one).
    pub fn next_outer(&mut self) -> Result<Option<(Row, u32)>> {
        match &self.outer_file {
            Some(f) => Ok(get(f)?.map(|(h, r)| (r, h))),
            None => Ok(None),
        }
    }

    /// `ExecParallelHashJoinNewBatch`: on to a batch this participant
    /// hasn't done, loading it with whoever else is; false when none is
    /// left.
    // matches src/backend/executor/nodeHashjoin.c ExecParallelHashJoinNewBatch
    pub fn new_batch(&mut self, cx: &ExecCx) -> Result<bool> {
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
                    let file = st.batches[b].inner.clone();
                    drop(st);
                    self.free = 0;
                    if let Some(f) = file {
                        let mut group = Vec::with_capacity(GROUP);
                        loop {
                            let row = get(&f)?;
                            let end = row.is_none();
                            group.extend(row);
                            if group.len() == GROUP || end {
                                let mut st = sh.lock();
                                self.sync(&st);
                                for (h, r) in group.drain(..) {
                                    let size = hash_tuple_size(&r).div_ceil(8) * 8;
                                    self.alloc(&mut st, b, size);
                                    st.batches[b].rows.push((r, h, size));
                                }
                            }
                            if end {
                                break;
                            }
                        }
                    }
                    st = sh.arrive_and_wait(cx, sh.lock(), Which::Batch(b))?;
                }
                if phase <= BATCH_PROBE {
                    // (stays attached while probing, never waits again)
                    self.curbatch = Some(b);
                    self.table = st.batches[b].table.clone();
                    self.outer_file = st.batches[b].outer.clone();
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
        self.outer_file = None;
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
            (self.curbatch, self.table, self.outer_file) = (None, None, None);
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

/// A new shared batch file.
fn shared_file(spill: Option<&Spill>) -> Result<SharedFile> {
    spill
        .expect("a spilling Parallel Hash has a session")
        .shared_file()
}

/// `sts_puttuple`: append `row` with hash value `h` to a batch file, made
/// on first use.
fn put(f: &mut Option<Arc<SharedFile>>, spill: Option<&Spill>, h: u32, row: &Row) -> Result<()> {
    if f.is_none() {
        *f = Some(Arc::new(shared_file(spill)?));
    }
    let rec = spill::encode_row(&h.to_le_bytes(), row);
    f.as_ref().unwrap().append(&rec[4..])
}

/// `sts_parallel_scan_next`: a row of a batch file no participant has
/// read yet, with its hash value.
fn get(f: &SharedFile) -> Result<Option<(u32, Row)>> {
    Ok(f.next_record()?.map(|rec| {
        let (h, r) = spill::decode_row::<4>(&rec);
        (u32::from_le_bytes(h), r)
    }))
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

    /// The batches planned and in the end for `tuples` (hash value,
    /// size) hashed by one participant at `work_mem_kb`, and their count.
    fn batches(work_mem_kb: f64, dims: (f64, i32, u32), tuples: &[(u32, usize)]) -> (usize, usize) {
        let root = std::env::temp_dir().join(format!("phj-test-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let spill = Spill::for_test(TempFiles::new(
            &storage::Smgr::new(&root),
            1,
            Box::new(|_, _, _| {}),
        ));
        let cp = Params {
            work_mem: work_mem_kb,
            hash_mem_multiplier: 1.0,
            ..Params::default()
        };
        let sh = Arc::new(SharedHash::default());
        let mut p = Part::new(sh.clone(), Some(spill));
        let mut st = sh.lock();
        st.set_up(&cp, dims, true, true);
        for &(h, size) in tuples {
            let row = vec![Some(types::Datum::ByVal(h as u64))];
            p.insert(&mut st, row, h, size).unwrap();
        }
        st.advance(Which::Build);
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
}
