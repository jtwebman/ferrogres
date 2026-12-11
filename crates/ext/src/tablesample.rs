//! Table-sample methods: upstream's `TsmRoutine` (access/tsmapi.h) as a
//! trait. An extension registers its handler symbol
//! (`tsm_system_rows_handler`) as
//! [`Function::TableSample`](crate::Function::TableSample); `TABLESAMPLE
//! name (args) REPEATABLE (seed)` then calls it. The built-in BERNOULLI and
//! SYSTEM methods are the server's own.
//!
//! The scan is block-driven as in nodeSamplescan.c: the server asks
//! [`SampleScan::next_block`], then [`SampleScan::next_tuple`] until it
//! says the block is done; the tuples at the offsets given are returned if
//! visible. `donetuples` is the number returned so far (visible, before
//! the scan's quals). The server doesn't call `SampleScanGetSampleSize`
//! for extension methods yet (the planner assumes 10%).

use crate::{Datum, Oid, Result};

/// A sampling method (`TsmRoutine`).
pub trait TableSampleMethod: Sync {
    /// `parameterTypes`: the types the arguments are coerced to.
    fn parameter_types(&self) -> &'static [Oid];
    /// `repeatable_across_queries`: the same seed gives the same sample in
    /// another query (REPEATABLE is allowed only if so).
    fn repeatable_across_queries(&self) -> bool {
        true
    }
    /// `repeatable_across_scans`: a rescan gives the same sample (else the
    /// planner materializes the scan where it may be rescanned).
    fn repeatable_across_scans(&self) -> bool {
        true
    }
    /// `SampleScanGetSampleSize`: the pages and tuples the scan returns,
    /// given the relation's estimates (`params[i]` is the argument if it is
    /// a non-null constant).
    fn sample_size(&self, rel: &SampleRel, params: &[Option<Datum>]) -> (f64, f64);
    /// `InitSampleScan`: the state of a scan, kept across rescans.
    fn init_sample_scan(&self) -> Box<dyn SampleScan>;
}

/// The relation as the planner estimates it.
#[derive(Clone, Copy, Debug)]
pub struct SampleRel {
    pub pages: f64,
    pub tuples: f64,
    /// The tablespace's `random_page_cost`.
    pub random_page_cost: f64,
}

/// One sample scan's state (`SampleScanState.tsm_state`).
pub trait SampleScan {
    /// `BeginSampleScan`, at the first row and at each rescan: check the
    /// parameters (all non-null). `seed` is REPEATABLE's hash or a random
    /// one.
    fn begin(&mut self, params: &[Datum], seed: u32) -> Result<()>;
    /// `NextSampleBlock`: the next block of the `nblocks`, `None` at the end.
    fn next_block(&mut self, nblocks: u32, donetuples: i64) -> Option<u32>;
    /// `NextSampleTuple`: the next offset (1-based) of the `maxoffset` on
    /// `block`, `None` when the block is done.
    fn next_tuple(&mut self, block: u32, maxoffset: u16, donetuples: i64) -> Option<u16>;
}

/// `pg_prng_state` as `sampler_random_init_state` seeds it
/// (xoroshiro128**, src/common/pg_prng.c).
pub struct SamplerRandomState([u64; 2]);

impl SamplerRandomState {
    /// `sampler_random_init_state`.
    pub fn new(seed: u32) -> Self {
        fn splitmix64(state: &mut u64) -> u64 {
            *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut v = *state;
            v = (v ^ (v >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            v = (v ^ (v >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            v ^ (v >> 31)
        }
        let mut s = seed as u64;
        let (s0, s1) = (splitmix64(&mut s), splitmix64(&mut s));
        if s0 == 0 && s1 == 0 {
            return Self([0x5851_F42D_4C95_7F2D, 0x1405_7B7E_F767_814F]);
        }
        Self([s0, s1])
    }

    fn next(&mut self) -> u64 {
        let [s0, s1] = self.0;
        let sx = s1 ^ s0;
        let val = s0.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        self.0 = [s0.rotate_left(24) ^ sx ^ (sx << 16), sx.rotate_left(37)];
        val
    }

    /// `sampler_random_fract`: uniform in (0, 1).
    pub fn fract(&mut self) -> f64 {
        loop {
            let r = (self.next() >> 12) as f64 * 2f64.powi(-52);
            if r != 0.0 {
                return r;
            }
        }
    }
}
