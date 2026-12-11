//! contrib/tsm_system_rows and contrib/tsm_system_time: TABLESAMPLE
//! methods that read blocks in a random order (a random starting block,
//! linear probing with a random step relatively prime to the block count)
//! until a row count or a time limit is reached.

use ext::tablesample::{SampleRel, SampleScan, SamplerRandomState, TableSampleMethod};
use ext::{Datum, Library, Oid, Result, error, sqlstate, typoid};
use std::time::Instant;

pub const ROWS: Library = Library {
    name: "tsm_system_rows",
    register: |r| r.add("tsm_system_rows_handler", ext::Function::TableSample(&Rows)),
};

pub const TIME: Library = Library {
    name: "tsm_system_time",
    register: |r| r.add("tsm_system_time_handler", ext::Function::TableSample(&Time)),
};

use ext::fdw::clamp_row_est;

/// The block walk shared by both methods (`SystemRowsSamplerData` and
/// `SystemTimeSamplerData`).
#[derive(Default)]
struct Probe {
    seed: u32,
    /// Last offset returned on the current block.
    lt: u16,
    doneblocks: u32,
    lb: u32,
    /// These three are not changed by a rescan.
    nblocks: u32,
    firstblock: u32,
    step: u32,
}

impl Probe {
    fn begin(&mut self, seed: u32) {
        self.seed = seed;
        self.lt = 0;
        self.doneblocks = 0;
    }

    // matches tsm_system_rows.c system_rows_nextsampleblock; `done` says
    // the row count or time limit is reached
    fn next_block(&mut self, nblocks: u32, done: impl FnOnce() -> bool) -> Option<u32> {
        if self.doneblocks == 0 {
            if self.step == 0 {
                if nblocks == 0 {
                    return None;
                }
                let mut rnd = SamplerRandomState::new(self.seed);
                self.nblocks = nblocks;
                // (the predecessor of the first block visited)
                self.firstblock = (rnd.fract() * self.nblocks as f64) as u32;
                self.step = random_relative_prime(self.nblocks, &mut rnd);
            }
            self.lb = self.firstblock;
        }
        self.doneblocks += 1;
        if self.doneblocks > self.nblocks || done() {
            return None;
        }
        loop {
            self.lb = ((self.lb as u64 + self.step as u64) % self.nblocks as u64) as u32;
            if self.lb < nblocks {
                return Some(self.lb);
            }
        }
    }

    /// Every tuple of the block, in order.
    fn next_tuple(&mut self, maxoffset: u16) -> Option<u16> {
        let off = self.lt + 1;
        self.lt = if off > maxoffset { 0 } else { off };
        (self.lt != 0).then_some(self.lt)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while a != 0 {
        (a, b) = (b % a, a);
    }
    b
}

/// A random value less than and relatively prime to `n`, if possible
/// (else 1).
fn random_relative_prime(n: u32, rnd: &mut SamplerRandomState) -> u32 {
    if n <= 1 {
        return 1;
    }
    loop {
        let r = (rnd.fract() * n as f64) as u32;
        if r != 0 && gcd(r, n) <= 1 {
            return r;
        }
    }
}

/// A constant parameter as a number, if it is one.
fn const_i64(p: &[Option<Datum>]) -> Option<i64> {
    p.first()?.as_ref().map(|d| d.as_i64())
}

// --- tsm_system_rows ---

struct Rows;

impl TableSampleMethod for Rows {
    fn parameter_types(&self) -> &'static [Oid] {
        &[typoid::INT8]
    }
    fn repeatable_across_queries(&self) -> bool {
        false
    }
    // matches system_rows_samplescangetsamplesize
    fn sample_size(&self, rel: &SampleRel, params: &[Option<Datum>]) -> (f64, f64) {
        let mut ntuples = match const_i64(params) {
            Some(n) if n >= 0 => n as f64,
            _ => 1000.0,
        };
        ntuples = clamp_row_est(ntuples.min(rel.tuples.trunc()));
        let npages = if rel.tuples > 0.0 && rel.pages > 0.0 {
            ntuples / (rel.tuples / rel.pages)
        } else {
            ntuples
        };
        (clamp_row_est(rel.pages.min(npages)), ntuples)
    }
    fn init_sample_scan(&self) -> Box<dyn SampleScan> {
        Box::new(RowsScan {
            probe: Probe::default(),
            ntuples: 0,
        })
    }
}

struct RowsScan {
    probe: Probe,
    ntuples: i64,
}

impl SampleScan for RowsScan {
    fn begin(&mut self, params: &[Datum], seed: u32) -> Result<()> {
        let n = params[0].as_i64();
        if n < 0 {
            return Err(error!(
                sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                "sample size must not be negative"
            ));
        }
        self.ntuples = n;
        self.probe.begin(seed);
        Ok(())
    }
    fn next_block(&mut self, nblocks: u32, donetuples: i64) -> Option<u32> {
        let n = self.ntuples;
        self.probe.next_block(nblocks, || donetuples >= n)
    }
    fn next_tuple(&mut self, _block: u32, maxoffset: u16, donetuples: i64) -> Option<u16> {
        if donetuples >= self.ntuples {
            return None;
        }
        self.probe.next_tuple(maxoffset)
    }
}

// --- tsm_system_time ---

struct Time;

impl TableSampleMethod for Time {
    fn parameter_types(&self) -> &'static [Oid] {
        &[typoid::FLOAT8]
    }
    fn repeatable_across_queries(&self) -> bool {
        false
    }
    fn repeatable_across_scans(&self) -> bool {
        false
    }
    // matches system_time_samplescangetsamplesize
    fn sample_size(&self, rel: &SampleRel, params: &[Option<Datum>]) -> (f64, f64) {
        let millis = match params.first().and_then(|p| p.as_ref()).map(|d| d.as_f64()) {
            Some(m) if m >= 0.0 => m,
            _ => 1000.0,
        };
        let npages = if rel.random_page_cost > 0.0 {
            millis / rel.random_page_cost
        } else {
            millis
        };
        let npages = clamp_row_est(rel.pages.min(npages));
        let ntuples = if rel.tuples > 0.0 && rel.pages > 0.0 {
            npages * (rel.tuples / rel.pages)
        } else {
            npages
        };
        (npages, clamp_row_est(rel.tuples.min(ntuples)))
    }
    fn init_sample_scan(&self) -> Box<dyn SampleScan> {
        Box::new(TimeScan {
            probe: Probe::default(),
            millis: 0.0,
            start: Instant::now(),
        })
    }
}

struct TimeScan {
    probe: Probe,
    millis: f64,
    start: Instant,
}

impl SampleScan for TimeScan {
    fn begin(&mut self, params: &[Datum], seed: u32) -> Result<()> {
        let ms = params[0].as_f64();
        if ms < 0.0 || ms.is_nan() {
            return Err(error!(
                sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                "sample collection time must not be negative"
            ));
        }
        self.millis = ms;
        self.probe.begin(seed);
        Ok(())
    }
    fn next_block(&mut self, nblocks: u32, _donetuples: i64) -> Option<u32> {
        if self.probe.doneblocks == 0 {
            self.start = Instant::now();
        }
        let r = self.probe.next_block(nblocks, || false)?;
        // (checked after the block count, as in stock)
        (self.start.elapsed().as_secs_f64() * 1000.0 < self.millis).then_some(r)
    }
    fn next_tuple(&mut self, _block: u32, maxoffset: u16, _donetuples: i64) -> Option<u16> {
        self.probe.next_tuple(maxoffset)
    }
}
