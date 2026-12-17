//! Rows kept for reading again (src/backend/utils/sort/tuplestore.c): in
//! memory while they fit in `work_mem` (stock's accounting: the
//! `memtuples` array and each tuple's chunk in a generation context), then
//! all of them in a temporary file, later rows appended there.
//!
//! Rows are addressed by number from 0 (the first [`Tuplestore::put`]), so
//! a reader's read pointer is just the number of its next row: random
//! access, mark/restore and any number of read pointers come for free.
//! On disk every row has a trailing length word (stock's
//! `EXEC_FLAG_BACKWARD` layout, always), and a row is found by walking
//! from the nearest known position: a few recently read ones, the end, and
//! one every [`SPARSE`] rows. Readers stepping forward or backward find
//! their row at once, as with stock's per-pointer file positions.
//!
//! [`Tuplestore::trim`] drops in-memory rows before the oldest read
//! pointer (`tuplestore_trim`); like stock's, it leaves files alone.

use super::ExecCx;
use super::expr::Row;
use super::sort::{chunk_space, maxalign, mintuple_len};
use super::spill::{self, Spill};
use errors::{Result, error, sqlstate};
use std::collections::VecDeque;
use storage::buffile::BufFile;

/// Initial `memtupsize`: `Max(16384 / sizeof(void *),
/// ALLOCSET_SEPARATE_THRESHOLD / sizeof(void *) + 1)`.
const INITIAL_MEMTUPSIZE: usize = 2048;
/// A known file position every this many rows.
const SPARSE: usize = 1024;
/// Recently read file positions remembered.
const RECENT: usize = 8;

/// `Tuplestorestate`.
pub struct Tuplestore {
    /// In-memory rows, row `first` first (`TSS_INMEM`).
    mem: VecDeque<Row>,
    /// Rows before this one were trimmed (or are on disk before `disk`'s
    /// first).
    first: usize,
    /// Rows put so far.
    count: usize,
    /// `memtupdeleted`: trimmed slots not yet slid out of the array.
    deleted: usize,
    /// `allowedMem`, `availMem`, `memtupsize`, `growmemtuples`.
    allowed: i64,
    avail: i64,
    memtupsize: usize,
    grow: bool,
    /// Where rows go past `work_mem` (`None`: they stay in memory).
    spill: Option<Spill>,
    /// `TSS_WRITEFILE`/`TSS_READFILE`.
    disk: Option<Disk>,
    /// `maxSpace`, `usedDisk`.
    max_space: i64,
    used_disk: bool,
}

/// The rows in the temporary file.
struct Disk {
    f: BufFile,
    /// The number of the first row in the file, and how many it holds.
    base: usize,
    rows: usize,
    /// The offset of row `base + k * SPARSE` at `k`.
    sparse: Vec<u64>,
    /// Recently read (row - base, offset) pairs, round robin.
    recent: [(usize, u64); RECENT],
    slot: usize,
}

/// The memory stock charges for a row: its minimal tuple in a generation
/// context (`GenerationGetChunkSpace`).
fn tuplen(row: &[Option<types::Datum>]) -> i64 {
    maxalign(mintuple_len(row)) as i64 + 8
}

impl Default for Tuplestore {
    fn default() -> Self {
        Tuplestore::in_memory(Vec::new())
    }
}

impl Tuplestore {
    /// `tuplestore_begin_heap(..., work_mem)` for a node running in `cx`.
    pub(crate) fn new(cx: &ExecCx) -> Result<Tuplestore> {
        Ok(Tuplestore::with_mem(
            spill::work_mem(cx) as i64,
            Spill::new(cx)?,
        ))
    }

    /// A store of `allowed` bytes of memory spilling to `spill`.
    pub(crate) fn with_mem(allowed: i64, spill: Option<Spill>) -> Tuplestore {
        Tuplestore {
            mem: VecDeque::new(),
            first: 0,
            count: 0,
            deleted: 0,
            allowed,
            avail: allowed - chunk_space(INITIAL_MEMTUPSIZE * 8),
            memtupsize: INITIAL_MEMTUPSIZE,
            grow: true,
            spill,
            disk: None,
            max_space: 0,
            used_disk: false,
        }
    }

    /// `rows`, in memory whatever their size.
    pub(crate) fn in_memory(rows: Vec<Row>) -> Tuplestore {
        let mut t = Tuplestore::with_mem(i64::MAX / 4, None);
        t.count = rows.len();
        t.mem = rows.into();
        t
    }

    /// `tuplestore_tuple_count`: rows put since the start or the last
    /// [`Self::clear`].
    pub(crate) fn len(&self) -> usize {
        self.count
    }

    /// `tuplestore_in_memory`.
    pub(crate) fn is_in_memory(&self) -> bool {
        self.disk.is_none()
    }

    /// `tuplestore_puttupleslot`.
    // matches src/backend/utils/sort/tuplestore.c tuplestore_puttuple_common
    pub(crate) fn put(&mut self, row: Row) -> Result<()> {
        self.count += 1;
        if let Some(d) = &mut self.disk {
            return d.write(&row);
        }
        self.avail -= tuplen(&row);
        if self.deleted + self.mem.len() >= self.memtupsize.saturating_sub(1) {
            self.grow_memtuples();
        }
        self.mem.push_back(row);
        if self.deleted + self.mem.len() < self.memtupsize && self.avail >= 0 {
            return Ok(());
        }
        if self.spill.is_none() {
            // nowhere to spill: stay in memory
            self.memtupsize = usize::MAX;
            return Ok(());
        }
        self.update_max();
        let mut d = Disk {
            f: self.spill.as_ref().unwrap().file()?,
            base: self.first,
            rows: 0,
            sparse: Vec::new(),
            recent: [(usize::MAX, 0); RECENT],
            slot: 0,
        };
        // dumptuples
        while let Some(r) = self.mem.pop_front() {
            self.avail += tuplen(&r);
            d.write(&r)?;
        }
        self.deleted = 0;
        self.disk = Some(d);
        Ok(())
    }

    /// `grow_memtuples`.
    fn grow_memtuples(&mut self) {
        if !self.grow {
            return;
        }
        let used = self.allowed - self.avail;
        let size = self.memtupsize;
        let new = if used <= self.avail {
            size * 2
        } else {
            self.grow = false;
            (size as f64 * (self.allowed as f64 / used as f64)) as usize
        };
        if new <= size || self.avail < ((new - size) * 8) as i64 {
            self.grow = false;
            return;
        }
        self.avail += chunk_space(size * 8);
        self.memtupsize = new;
        self.avail -= chunk_space(new * 8);
    }

    /// Row `i`, `None` past the last one.
    pub(crate) fn get(&mut self, i: usize) -> Result<Option<Row>> {
        if i >= self.count {
            return Ok(None);
        }
        let trimmed = || error!(sqlstate::INTERNAL_ERROR, "tuplestore row was trimmed");
        match &mut self.disk {
            None => self
                .mem
                .get(i.wrapping_sub(self.first))
                .cloned()
                .map(Some)
                .ok_or_else(trimmed),
            Some(d) if i < d.base => Err(trimmed()),
            Some(d) => d.read(i - d.base).map(Some),
        }
    }

    /// Row `i`'s values appended to `out` (no copy of the row itself when
    /// it is in memory); false past the last one.
    pub(crate) fn append_to(&mut self, i: usize, out: &mut Row) -> Result<bool> {
        if i >= self.count {
            return Ok(false);
        }
        if self.disk.is_none()
            && let Some(r) = self.mem.get(i.wrapping_sub(self.first))
        {
            out.extend_from_slice(r);
            return Ok(true);
        }
        let r = self.get(i)?;
        out.extend(r.into_iter().flatten());
        Ok(true)
    }

    /// `tuplestore_trim`: forget the in-memory rows before row `keep`
    /// (callers keep one row before their oldest read pointer, as stock's
    /// callers can still look at it). Rows on disk stay.
    pub(crate) fn trim(&mut self, keep: usize) {
        if self.disk.is_some() || keep <= self.first {
            return;
        }
        self.update_max();
        let keep = keep.min(self.count);
        while self.first < keep {
            let r = self.mem.pop_front().unwrap();
            self.avail += tuplen(&r);
            self.first += 1;
            self.deleted += 1;
        }
        // the array slides down once 1/8 of it is unused
        if self.deleted >= (self.deleted + self.mem.len()) / 8 {
            self.deleted = 0;
        }
    }

    /// `tuplestore_clear`: no rows (numbered from 0 again); the statistics
    /// stay.
    pub(crate) fn clear(&mut self) {
        self.update_max();
        self.disk = None;
        self.mem.clear();
        self.first = 0;
        self.count = 0;
        self.deleted = 0;
        self.avail = self.allowed - chunk_space(self.memtupsize.min(1 << 40) * 8);
    }

    /// A new store in place of this one (`tuplestore_end` and
    /// `tuplestore_begin_heap`): no rows, its statistics start over.
    pub(crate) fn restart(&mut self) {
        let (allowed, spill) = (self.allowed, self.spill.take());
        *self = Tuplestore::with_mem(allowed, spill);
    }

    /// `tuplestore_updatemax`.
    fn update_max(&mut self) {
        match &self.disk {
            None => self.max_space = self.max_space.max(self.allowed - self.avail),
            Some(d) => {
                self.max_space = self.max_space.max(d.f.len() as i64);
                self.used_disk = true;
            }
        }
    }

    /// `tuplestore_get_stats`: whether it went to disk, and the most
    /// bytes it used (in memory, or on disk once spilled).
    pub(crate) fn stats(&mut self) -> (bool, i64) {
        self.update_max();
        (self.used_disk, self.max_space)
    }
}

impl Disk {
    /// `writetup_heap`: the row and a trailing length word.
    fn write(&mut self, row: &[Option<types::Datum>]) -> Result<()> {
        let off = self.f.len();
        if self.rows.is_multiple_of(SPARSE) {
            self.sparse.push(off);
        }
        spill::write_row(&mut self.f, &[], row)?;
        let t = (self.f.len() - off) as u32;
        self.f.write(&t.to_le_bytes())?;
        self.rows += 1;
        Ok(())
    }

    fn u32_at(&mut self, off: u64) -> Result<u64> {
        let mut b = [0; 4];
        self.f.seek(off);
        self.f.read(&mut b)?;
        Ok(u32::from_le_bytes(b) as u64)
    }

    /// Row `k` of the file: walk to it from the nearest known position
    /// (`tuplestore_skiptuples`, a length word at a time), read it.
    fn read(&mut self, k: usize) -> Result<Row> {
        let s = (k / SPARSE).min(self.sparse.len() - 1);
        let mut best = (s * SPARSE, self.sparse[s]);
        let known = (self.recent.iter().copied()).chain([(self.rows, self.f.len())]);
        for (j, off) in known {
            if j != usize::MAX && j.abs_diff(k) < best.0.abs_diff(k) {
                best = (j, off);
            }
        }
        let (mut j, mut off) = best;
        while j < k {
            off += self.u32_at(off)? + 8;
            j += 1;
        }
        while j > k {
            off -= self.u32_at(off - 4)? + 4;
            j -= 1;
        }
        self.f.seek(off);
        let Some((_, row)) = spill::read_row::<0>(&mut self.f)? else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected end of tuplestore temporary file"
            ));
        };
        let next = self.f.tell() + 4;
        self.recent[self.slot] = (k, off);
        self.recent[(self.slot + 1) % RECENT] = (k + 1, next);
        self.slot = (self.slot + 2) % RECENT;
        Ok(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use types::Datum;

    /// Past work_mem the rows go to a file; every row reads back in any
    /// order, also while more are appended; trim and clear.
    #[test]
    fn spills_and_reads_anywhere() {
        let root = std::env::temp_dir().join(format!("tstore-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let space =
            storage::buffile::TempFiles::new(&storage::Smgr::new(&root), 9, Box::new(|_, _, _| {}));
        let row = |i: usize| -> Row {
            vec![
                Some(Datum::from_i32(i as i32)),
                (!i.is_multiple_of(7))
                    .then(|| Datum::from_bytes(format!("r{}", i * 31).into_bytes())),
            ]
        };
        let mut t = Tuplestore::with_mem(64 * 1024, Some(Spill::for_test(space.clone())));
        for i in 0..100 {
            t.put(row(i)).unwrap();
        }
        assert!(!t.stats().0);
        t.trim(40);
        assert!(t.get(39).is_err());
        assert_eq!(t.get(40).unwrap(), Some(row(40)));
        for i in 100..5000 {
            t.put(row(i)).unwrap();
            if i % 1000 == 0 {
                assert_eq!(t.get(i - 3).unwrap(), Some(row(i - 3)));
            }
        }
        assert!(t.stats().0);
        assert!(space.used() > 0);
        for i in (40..5000).rev().chain(40..5000) {
            assert_eq!(t.get(i).unwrap(), Some(row(i)), "{i}");
        }
        for i in (40..5000).step_by(997) {
            assert_eq!(t.get(i).unwrap(), Some(row(i)), "{i}");
        }
        assert_eq!(t.get(5000).unwrap(), None);
        t.clear();
        assert_eq!(space.used(), 0);
        t.put(row(1)).unwrap();
        assert_eq!(t.get(0).unwrap(), Some(row(1)));
        assert!(t.stats().0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
