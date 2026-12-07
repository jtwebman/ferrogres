//! TABLESAMPLE's built-in methods (src/backend/access/tablesample/system.c,
//! bernoulli.c) and the Sample Scan's parameter handling
//! (nodeSamplescan.c tablesample_init). Both methods pick rows by hashing
//! their TID with the seed, so a sample scan is a sequential scan that
//! drops the rows not picked.

use super::ExecCx;
use super::expr::ExprState;
use crate::nodes::TableSampleClause;
use errors::{Result, error, sqlstate};
use storage::{Oid, Tid};
use types::hashfn::hash_bytes;

const BERNOULLI: Oid = 3313;
pub(crate) const SYSTEM: Oid = 3314;

/// A sampling method: the built-in ones, and contrib's tsm_system_rows and
/// tsm_system_time (identified by their handler's C symbol).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Bernoulli,
    System,
    Rows,
    Time,
}

impl Method {
    /// `GetTsmRoutine`: the method of a handler function, if we have it.
    pub fn of(cat: &catalog::CatalogSnapshot, h: Oid) -> Option<Method> {
        match h {
            BERNOULLI => return Some(Method::Bernoulli),
            SYSTEM => return Some(Method::System),
            _ => {}
        }
        let p = cat.proc(h)?;
        if p.prolang != catalog::C_LANGUAGE_ID {
            return None;
        }
        match (
            contrib::library_stem(p.probin.as_deref()?),
            p.prosrc.as_str(),
        ) {
            ("tsm_system_rows", "tsm_system_rows_handler") => Some(Method::Rows),
            ("tsm_system_time", "tsm_system_time_handler") => Some(Method::Time),
            _ => None,
        }
    }

    /// `TsmRoutine.parameterTypes`.
    pub fn param_type(self) -> Oid {
        match self {
            Method::Bernoulli | Method::System => types::typoid::FLOAT4,
            Method::Rows => types::typoid::INT8,
            Method::Time => types::typoid::FLOAT8,
        }
    }

    /// `TsmRoutine.repeatable_across_scans`.
    pub fn repeatable_across_scans(self) -> bool {
        self != Method::Time
    }

    /// `TsmRoutine.repeatable_across_queries`.
    pub fn repeatable(self) -> bool {
        matches!(self, Method::Bernoulli | Method::System)
    }
}

/// A Sample Scan's state: the compiled parameters, then the sampler once
/// the scan starts.
pub struct SampleState {
    method: Method,
    /// SYSTEM_ROWS / SYSTEM_TIME: tuples returned so far and the limit,
    /// the block being read, and when the scan began.
    // ponytail: these two read from the start of the table in physical
    // order (stock starts at a random block and probes with a random step)
    done_tuples: i64,
    limit: f64,
    cur_block: Option<u32>,
    started: Option<std::time::Instant>,
    stopped: bool,
    args: Vec<ExprState>,
    repeatable: Option<ExprState>,
    /// The seed without REPEATABLE, picked once (ExecInitSampleScan).
    random_seed: u32,
    /// (cutoff, seed)
    sampler: Option<(u64, u32)>,
}

impl SampleState {
    pub fn new(cat: &catalog::CatalogSnapshot, ts: &TableSampleClause) -> Result<Self> {
        let l = super::Layout::new();
        use std::hash::{BuildHasher, Hasher};
        Ok(SampleState {
            method: Method::of(cat, ts.tsmhandler).unwrap_or(Method::Bernoulli),
            done_tuples: 0,
            limit: 0.0,
            cur_block: None,
            started: None,
            stopped: false,
            args: ts
                .args
                .iter()
                .map(|e| super::expr::compile(cat, e, &l))
                .collect::<Result<_>>()?,
            repeatable: ts
                .repeatable
                .as_ref()
                .map(|e| super::expr::compile(cat, e, &l))
                .transpose()?,
            random_seed: std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish() as u32,
            sampler: None,
        })
    }

    /// `tablesample_init` + `BeginSampleScan`: evaluate the parameters.
    fn begin(&mut self, cx: &ExecCx) -> Result<(u64, u32)> {
        let mut params = Vec::new();
        for a in &self.args {
            match a.eval(&[], cx, None)? {
                Some(d) => params.push(d),
                None => {
                    return Err(error!(
                        sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                        "TABLESAMPLE parameter cannot be null"
                    ));
                }
            }
        }
        let seed = match &self.repeatable {
            Some(r) => match r.eval(&[], cx, None)? {
                // hashfloat8
                Some(d) => match d.as_f64() {
                    0.0 => 0,
                    v if v.is_nan() => hash_bytes(&f64::NAN.to_le_bytes()),
                    v => hash_bytes(&v.to_le_bytes()),
                },
                None => {
                    return Err(error!(
                        sqlstate::INVALID_TABLESAMPLE_REPEAT,
                        "TABLESAMPLE REPEATABLE parameter cannot be null"
                    ));
                }
            },
            None => self.random_seed,
        };
        // system_rows_beginsamplescan / system_time_beginsamplescan
        match self.method {
            Method::Rows => {
                let n = params[0].as_i64();
                if n < 0 {
                    return Err(error!(
                        sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                        "sample size must not be negative"
                    ));
                }
                self.limit = n as f64;
                return Ok((0, seed));
            }
            Method::Time => {
                let ms = params[0].as_f64();
                if ms < 0.0 || ms.is_nan() {
                    return Err(error!(
                        sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                        "sample collection time must not be negative"
                    ));
                }
                self.limit = ms;
                return Ok((0, seed));
            }
            _ => {}
        }
        // system_beginsamplescan / bernoulli_beginsamplescan
        let percent = params[0].as_f32() as f64;
        if !(0.0..=100.0).contains(&percent) {
            return Err(error!(
                sqlstate::INVALID_TABLESAMPLE_ARGUMENT,
                "sample percentage must be between 0 and 100"
            ));
        }
        let cutoff = ((u32::MAX as f64 + 1.0) * percent / 100.0).round_ties_even() as u64;
        Ok((cutoff, seed))
    }

    /// Whether the row at `tid` is in the sample: SYSTEM hashes the block
    /// with the seed, BERNOULLI the block, offset and seed.
    /// Starts the scan first if need be.
    pub fn keep(&mut self, cx: &ExecCx, tid: Option<Tid>) -> Result<bool> {
        let (cutoff, seed) = match self.sampler {
            Some(s) => s,
            None => {
                let s = self.begin(cx)?;
                *self.sampler.insert(s)
            }
        };
        let Some(tid) = tid else {
            return Ok(false);
        };
        match self.method {
            Method::Rows => {
                if self.done_tuples as f64 >= self.limit {
                    return Ok(false);
                }
                self.done_tuples += 1;
                return Ok(true);
            }
            Method::Time => {
                // the clock is read when a block starts (NextSampleBlock)
                let started = *self.started.get_or_insert_with(std::time::Instant::now);
                if self.cur_block != Some(tid.0) {
                    self.cur_block = Some(tid.0);
                    if started.elapsed().as_secs_f64() * 1000.0 >= self.limit {
                        self.stopped = true;
                    }
                }
                return Ok(!self.stopped);
            }
            _ => {}
        }
        let mut buf = Vec::with_capacity(12);
        buf.extend(tid.0.to_le_bytes());
        if self.method == Method::Bernoulli {
            buf.extend((tid.1 as u32).to_le_bytes());
        }
        buf.extend(seed.to_le_bytes());
        Ok((hash_bytes(&buf) as u64) < cutoff)
    }
}
