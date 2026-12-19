//! Block accounting of stock's logical tape set (logtape.c), for
//! `EXPLAIN ANALYZE`'s `Disk:` figure. The bytes themselves live in our
//! own temp files; this only tracks which block numbers stock's tapes
//! would hold, so `LogicalTapeSetBlocks` comes out the same.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, VecDeque};

use storage::BLCKSZ;

/// `TapeBlockPayloadSize`: a block less its prev/next trailer.
const PAYLOAD: usize = BLCKSZ - 16;

/// `LogicalTapeSet`'s block bookkeeping (no preallocation: tuplesort
/// creates its set with `preallocate` false).
#[derive(Default)]
pub(crate) struct LogSet {
    allocated: u64,
    /// `nBlocksWritten`: the file's size in blocks.
    written: u64,
    free: BinaryHeap<Reverse<u64>>,
    forget: bool,
    /// `enable_prealloc` (`LogicalTapeSetCreate(true, ...)`: hash
    /// aggregation's spill tapes).
    prealloc: bool,
    /// The session's temp block counts, which each block written or read
    /// adds to (`pgBufferUsage.temp_blks_*`).
    counter: Option<std::rc::Rc<storage::buffile::TempFiles>>,
}

/// One `LogicalTape`.
#[derive(Default)]
pub(crate) struct LogTape {
    /// Flushed blocks, in tape order.
    chain: VecDeque<u64>,
    /// The block being written, and bytes in it.
    cur: Option<u64>,
    pos: usize,
    last_nbytes: usize,
    // read side
    buf_size: usize,
    rpos: usize,
    rnbytes: usize,
    /// `ltsGetPreallocBlock`'s list (lowest block last) and its size.
    prealloc: Vec<u64>,
    prealloc_size: usize,
}

impl LogSet {
    /// A set counting its block I/O in `t`.
    pub(crate) fn counted(t: std::rc::Rc<storage::buffile::TempFiles>) -> LogSet {
        LogSet {
            counter: Some(t),
            ..LogSet::default()
        }
    }

    /// A set whose tapes preallocate their write blocks.
    pub(crate) fn preallocating(t: Option<std::rc::Rc<storage::buffile::TempFiles>>) -> LogSet {
        LogSet {
            prealloc: true,
            counter: t,
            ..LogSet::default()
        }
    }

    /// `LogicalTapeSetBlocks`.
    pub(crate) fn blocks(&self) -> u64 {
        self.written
    }

    /// `LogicalTapeSetForgetFreeSpace`.
    pub(crate) fn forget_free_space(&mut self) {
        self.forget = true;
        self.free.clear();
    }

    /// `ltsGetFreeBlock`: the lowest free block, else a new one.
    fn get_block(&mut self) -> u64 {
        match self.free.pop() {
            Some(Reverse(b)) => b,
            None => {
                self.allocated += 1;
                self.allocated - 1
            }
        }
    }

    /// `ltsWriteBlock`: only the file's size matters (holes are zero
    /// filled).
    fn write_block(&mut self, b: u64) {
        // the zero blocks that fill a hole are written too
        let n = b.saturating_sub(self.written) + 1;
        self.written = self.written.max(b + 1);
        if let Some(t) = &self.counter {
            t.add_temp_blocks(0, n);
        }
    }

    /// `ltsReleaseBlock`.
    fn release(&mut self, b: u64) {
        if !self.forget {
            self.free.push(Reverse(b));
        }
    }
}

impl LogTape {
    /// `ltsGetBlock`.
    fn get_block(&mut self, s: &mut LogSet) -> u64 {
        if !s.prealloc {
            return s.get_block();
        }
        if self.prealloc.is_empty() {
            // TAPE_WRITE_PREALLOC_MIN .. TAPE_WRITE_PREALLOC_MAX
            self.prealloc_size = (self.prealloc_size * 2).clamp(8, 128);
            let mut v: Vec<u64> = (0..self.prealloc_size).map(|_| s.get_block()).collect();
            v.reverse();
            self.prealloc = v;
        }
        self.prealloc.pop().unwrap()
    }

    /// `LogicalTapeWrite` of `n` bytes.
    pub(crate) fn write(&mut self, s: &mut LogSet, mut n: usize) {
        if self.cur.is_none() {
            self.cur = Some(self.get_block(s));
            self.pos = 0;
        }
        while n > 0 {
            if self.pos >= PAYLOAD {
                let next = self.get_block(s);
                let cur = self.cur.replace(next).unwrap();
                s.write_block(cur);
                self.chain.push_back(cur);
                self.pos = 0;
            }
            let k = (PAYLOAD - self.pos).min(n);
            self.pos += k;
            n -= k;
        }
    }

    /// `LogicalTapeRewindForRead`: flush the last block, then read with a
    /// buffer of `buffer_size` bytes.
    pub(crate) fn rewind_for_read(&mut self, s: &mut LogSet, buffer_size: usize) {
        if let Some(cur) = self.cur.take() {
            s.write_block(cur);
            self.chain.push_back(cur);
            self.last_nbytes = self.pos;
        }
        // return the unused preallocated block numbers
        for b in std::mem::take(&mut self.prealloc) {
            s.release(b);
        }
        self.prealloc_size = 0;
        let b = buffer_size.max(BLCKSZ);
        self.buf_size = b - b % BLCKSZ;
        self.rpos = 0;
        self.rnbytes = 0;
    }

    /// `ltsReadFillBuffer`: false at the end of the tape.
    fn fill(&mut self, s: &mut LogSet) -> bool {
        self.rpos = 0;
        self.rnbytes = 0;
        while let Some(b) = self.chain.pop_front() {
            s.release(b);
            if let Some(t) = &s.counter {
                t.add_temp_blocks(1, 0);
            }
            if self.chain.is_empty() {
                self.rnbytes += self.last_nbytes;
                break;
            }
            self.rnbytes += PAYLOAD;
            if self.buf_size.saturating_sub(self.rnbytes) <= BLCKSZ {
                break;
            }
        }
        self.rnbytes > 0
    }

    /// `LogicalTapeRead` of `n` bytes.
    pub(crate) fn read(&mut self, s: &mut LogSet, mut n: usize) {
        while n > 0 {
            if self.rpos >= self.rnbytes && !self.fill(s) {
                return;
            }
            let k = (self.rnbytes - self.rpos).min(n);
            self.rpos += k;
            n -= k;
        }
    }
}
