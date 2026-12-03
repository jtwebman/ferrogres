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

/// Whether `GetTsmRoutine` knows the handler.
pub fn is_builtin_handler(h: Oid) -> bool {
    matches!(h, BERNOULLI | SYSTEM)
}

/// A Sample Scan's state: the compiled parameters, then the sampler once
/// the scan starts.
pub struct SampleState {
    bernoulli: bool,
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
            bernoulli: ts.tsmhandler == BERNOULLI,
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
        let mut buf = Vec::with_capacity(12);
        buf.extend(tid.0.to_le_bytes());
        if self.bernoulli {
            buf.extend((tid.1 as u32).to_le_bytes());
        }
        buf.extend(seed.to_le_bytes());
        Ok((hash_bytes(&buf) as u64) < cutoff)
    }
}
