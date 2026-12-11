//! TABLESAMPLE's built-in methods (src/backend/access/tablesample/system.c,
//! bernoulli.c) and the Sample Scan's parameter handling
//! (nodeSamplescan.c tablesample_init). Both built-in methods pick rows by
//! hashing their TID with the seed, so their sample scan is a sequential
//! scan that drops the rows not picked. An extension's method
//! ([`ext::tablesample`]) chooses the blocks and offsets itself
//! (heapam_handler.c's heapam_scan_sample_next_block/_tuple).

use super::ExecCx;
use super::expr::ExprState;
use crate::nodes::TableSampleClause;
use errors::{Result, error, sqlstate};
use storage::heap::{HeapScan, HeapTuple};
use storage::{Oid, Tid};
use types::hashfn::hash_bytes;

const BERNOULLI: Oid = 3313;
pub(crate) const SYSTEM: Oid = 3314;

/// A sampling method: a built-in one, or an extension's
/// ([`ext::tablesample::TableSampleMethod`]).
#[derive(Clone, Copy)]
pub enum Method {
    Bernoulli,
    System,
    Ext(&'static dyn ext::tablesample::TableSampleMethod),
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
        match crate::funccmds::ext_function(cat, p.probin.as_deref()?, &p.prosrc)? {
            ext::Function::TableSample(m) => Some(Method::Ext(m)),
            _ => None,
        }
    }

    /// `TsmRoutine.parameterTypes`.
    pub fn param_types(self) -> &'static [Oid] {
        match self {
            Method::Bernoulli | Method::System => &[types::typoid::FLOAT4],
            Method::Ext(m) => m.parameter_types(),
        }
    }

    /// `TsmRoutine.repeatable_across_scans`.
    pub fn repeatable_across_scans(self) -> bool {
        match self {
            Method::Ext(m) => m.repeatable_across_scans(),
            _ => true,
        }
    }

    /// `TsmRoutine.repeatable_across_queries`.
    pub fn repeatable(self) -> bool {
        match self {
            Method::Ext(m) => m.repeatable_across_queries(),
            _ => true,
        }
    }
}

/// An extension method's scan: its state and where it is.
struct ExtScan {
    scan: Box<dyn ext::tablesample::SampleScan>,
    /// The block being read.
    block: Option<u32>,
    /// `donetuples`: tuples returned.
    done: i64,
    finished: bool,
}

/// A Sample Scan's state: the compiled parameters, then the sampler once
/// the scan starts.
pub struct SampleState {
    method: Method,
    ext: Option<ExtScan>,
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
        let method = Method::of(cat, ts.tsmhandler).unwrap_or(Method::Bernoulli);
        Ok(SampleState {
            method,
            ext: match method {
                // InitSampleScan
                Method::Ext(m) => Some(ExtScan {
                    scan: m.init_sample_scan(),
                    block: None,
                    done: 0,
                    finished: false,
                }),
                _ => None,
            },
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

    /// `tablesample_init` + `BeginSampleScan`: evaluate the parameters and
    /// the seed; an extension method's scan begins, a built-in one's
    /// cutoff is returned.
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
        if let Some(e) = &mut self.ext {
            let ps: Vec<ext::Datum> = params.iter().map(ext::host::datum).collect();
            ext::host::host_result(e.scan.begin(&ps, seed))?;
            return Ok((0, seed));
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

    /// Whether the scan picks its own blocks and tuples
    /// ([`Self::next_ext`]).
    pub fn is_ext(&self) -> bool {
        self.ext.is_some()
    }

    /// The next tuple an extension method picks, visible to the scan's
    /// snapshot (heapam_scan_sample_next_block/_tuple); `None` at the end.
    pub fn next_ext(&mut self, cx: &ExecCx, scan: &mut HeapScan) -> Result<Option<HeapTuple>> {
        if self.sampler.is_none() {
            self.sampler = Some(self.begin(cx)?);
        }
        let Some(e) = &mut self.ext else {
            return Ok(None);
        };
        while !e.finished {
            let Some(b) = e.block else {
                match e.scan.next_block(scan.nblocks(), e.done) {
                    Some(b) => {
                        scan.goto_block(b)?;
                        e.block = Some(b);
                    }
                    None => e.finished = true,
                }
                continue;
            };
            let Some(off) = e.scan.next_tuple(b, scan.max_offset(), e.done) else {
                e.block = None;
                continue;
            };
            if let Some(t) = scan.tuple_at(off)?
                && storage::heap::satisfies_mvcc(&t, cx.snapshot, cx.xact)?
            {
                e.done += 1;
                return Ok(Some(t));
            }
        }
        Ok(None)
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
        if matches!(self.method, Method::Bernoulli) {
            buf.extend((tid.1 as u32).to_le_bytes());
        }
        buf.extend(seed.to_le_bytes());
        Ok((hash_bytes(&buf) as u64) < cutoff)
    }
}
