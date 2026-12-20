//! Incremental Sort (nodeIncrementalSort.c): the input comes sorted on
//! the leading `presorted` keys, so only each group of rows equal on
//! them needs sorting on the rest. Small groups are batched into one
//! full sort (at least `MIN_GROUP_SIZE` rows, on all keys); once a batch
//! passes `MAX_FULL_SORT_GROUP_SIZE` rows the node switches to sorting
//! one prefix group at a time on the remaining keys only. Both sorts
//! are bounded by `work_mem` and spill as a Sort's does.

use super::instr::{Extra, GroupInfo};
use super::sort::Tuplesort;
use super::spill::{self, Spill};
use super::{ExecCx, Node, Row, compare};
use crate::nodes::SortKey;
use errors::Result;
use std::cmp::Ordering;
use types::Support;

/// `DEFAULT_MIN_GROUP_SIZE`.
const MIN_GROUP_SIZE: i64 = 32;
/// `DEFAULT_MAX_FULL_SORT_GROUP_SIZE`.
const MAX_FULL_SORT_GROUP_SIZE: i64 = 2 * MIN_GROUP_SIZE;

/// `IncrementalSortExecutionStatus`.
#[derive(Clone, Copy, PartialEq)]
enum Status {
    LoadFull,
    LoadPrefix,
    ReadFull,
    ReadPrefix,
}

/// `IncrementalSortState`.
pub struct IncSort {
    pub(super) child: Node,
    keys: Vec<(SortKey, Support)>,
    presorted: usize,
    /// `ExecSetTupleBound`'s bound and the rows of it sorted already.
    bound: Option<i64>,
    bound_done: i64,
    status: Status,
    /// The last full sort, its rows still to read or to move into
    /// prefix sorts.
    full_out: Option<Tuplesort>,
    prefix_sort: Option<Tuplesort>,
    prefix_out: Option<Tuplesort>,
    /// Each sort state's largest space so far (`maxSpace`,
    /// `isMaxSpaceDisk`, `maxSpaceStatus`: stock reuses one tuplesort per
    /// kind, so its statistics carry over from group to group).
    full_max: (bool, u64, u32),
    prefix_max: (bool, u64, u32),
    n_fullsort_remaining: i64,
    /// The first row of the next group (or the row the group so far is
    /// compared with).
    group_pivot: Option<Row>,
    transfer: Option<Row>,
    outer_done: bool,
    /// The computed sort keys: evaluated over each row's first `width`
    /// columns and appended for the sort, cut off on return (as Sort's).
    exprs: Vec<super::ExprState>,
    width: usize,
}

impl IncSort {
    pub(super) fn new(
        child: Node,
        keys: Vec<(SortKey, Support)>,
        presorted: usize,
        exprs: Vec<super::ExprState>,
        width: usize,
    ) -> IncSort {
        IncSort {
            exprs,
            width,
            child,
            keys,
            presorted,
            bound: None,
            bound_done: 0,
            status: Status::LoadFull,
            full_out: None,
            prefix_sort: None,
            prefix_out: None,
            full_max: (false, 0, 0),
            prefix_max: (false, 0, 0),
            n_fullsort_remaining: 0,
            group_pivot: None,
            transfer: None,
            outer_done: false,
        }
    }

    /// `ExecSetTupleBound`.
    pub(super) fn set_bound(&mut self, n: Option<i64>) {
        self.bound = n.filter(|&n| n >= 0);
    }

    /// `isCurrentGroup`: `tuple` equals `pivot` on the presorted keys.
    fn is_current_group(&self, pivot: &Row, tuple: &Row, cx: &ExecCx) -> Result<bool> {
        Ok(compare(Some(cx), &self.keys[..self.presorted], pivot, tuple)? == Ordering::Equal)
    }

    /// A sort of `keys` like `tuplesort_begin_heap(..., work_mem, ...)`.
    fn new_sort(&self, keys: &[(SortKey, Support)], cx: &ExecCx) -> Result<Tuplesort> {
        let mut s = Tuplesort::with_mem(keys, spill::work_mem(cx) as i64, Spill::new(cx)?, false);
        if self.bound.is_some() {
            s.allow_bounded(); // node->bounded
        }
        Ok(s)
    }

    /// The next row of a sort being read.
    fn read(sort: &mut Option<Tuplesort>, cx: &ExecCx) -> Result<Option<Row>> {
        sort.as_mut().map_or(Ok(None), |s| s.next(Some(cx)))
    }

    /// `tuplesort_performsort` plus `instrumentSortedGroup`.
    fn perform(&mut self, mut sort: Tuplesort, prefix: bool, cx: &ExecCx) -> Result<Tuplesort> {
        sort.perform(Some(cx))?;
        // tuplesort_updatemax: disk space outranks memory
        let (name, disk, kb) = sort.stats();
        let max = if prefix {
            &mut self.prefix_max
        } else {
            &mut self.full_max
        };
        let method = match name {
            "top-N heapsort" => 1,
            "quicksort" => 2,
            "external sort" => 4,
            _ => 8,
        };
        if (disk && !max.0) || (disk == max.0 && kb > max.1) {
            *max = (disk, kb, method);
        }
        // tuplesort_get_stats: the method of the status at the most space,
        // in memory top-N or not as this sort went (`boundUsed`)
        let (disk, kb, method) = if max.0 { *max } else { (max.0, max.1, method) };
        cx.instr(|i| {
            if !matches!(i.extra, Extra::IncSort { .. }) {
                i.extra = Extra::IncSort {
                    full: GroupInfo::default(),
                    prefix: GroupInfo::default(),
                };
            }
            let Extra::IncSort { full, prefix: pre } = &mut i.extra else {
                unreachable!()
            };
            let g = if prefix { pre } else { full };
            g.count += 1;
            g.methods |= method;
            if disk {
                g.total_disk_kb += kb;
                g.max_disk_kb = g.max_disk_kb.max(kb);
            } else {
                g.total_kb += kb;
                g.max_kb = g.max_kb.max(kb);
            }
        });
        Ok(sort)
    }

    fn add_bound_done(&mut self, n: i64) {
        if let Some(b) = self.bound {
            self.bound_done = b.min(self.bound_done + n);
        }
    }

    /// `switchToPresortedPrefixMode`: move the leading prefix group of
    /// the full sort's rows into a prefix sort.
    fn switch_to_prefix(&mut self, cx: &ExecCx) -> Result<()> {
        let mut sort = match self.prefix_sort.take() {
            Some(s) => s,
            None => self.new_sort(&self.keys[self.presorted..], cx)?,
        };
        if let Some(b) = self.bound {
            sort.set_bound(Some(b - self.bound_done));
        }
        let mut n = 0;
        while n < self.n_fullsort_remaining {
            if n == 0
                && let Some(t) = &self.transfer
            {
                sort.put(Some(cx), t.clone())?;
                self.group_pivot = Some(t.clone());
            } else {
                let t = Self::read(&mut self.full_out, cx)?.expect("full sort rows");
                let pivot = self.group_pivot.get_or_insert_with(|| t.clone());
                let same =
                    compare(Some(cx), &self.keys[..self.presorted], pivot, &t)? == Ordering::Equal;
                self.transfer = Some(t.clone());
                if same {
                    sort.put(Some(cx), t)?;
                } else {
                    self.group_pivot = None;
                    break;
                }
            }
            n += 1;
        }
        self.n_fullsort_remaining -= n;
        if self.n_fullsort_remaining == 0 {
            self.group_pivot = self.transfer.take();
            self.prefix_sort = Some(sort);
            self.status = Status::LoadPrefix;
        } else {
            self.prefix_out = Some(self.perform(sort, true, cx)?);
            self.add_bound_done(n);
            self.status = Status::ReadPrefix;
        }
        Ok(())
    }

    /// The child's next row with the computed keys after its columns.
    fn fetch(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        let mut r = self.child.next(cx)?;
        if let Some(r) = &mut r {
            for e in &self.exprs {
                let v = e.eval(&r[..self.width], cx, None)?;
                r.push(v);
            }
        }
        Ok(r)
    }

    pub(super) fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        let mut r = self.next_sorted(cx)?;
        if let Some(r) = &mut r
            && !self.exprs.is_empty()
        {
            r.truncate(self.width);
        }
        Ok(r)
    }

    /// `ExecIncrementalSort`.
    fn next_sorted(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        cx.check_cancel()?;
        let mut n: i64 = 0;
        if matches!(self.status, Status::ReadFull | Status::ReadPrefix) {
            let r = if self.status == Status::ReadFull {
                Self::read(&mut self.full_out, cx)?
            } else {
                Self::read(&mut self.prefix_out, cx)?
            };
            if r.is_some() || self.outer_done {
                return Ok(r);
            } else if self.n_fullsort_remaining > 0 {
                self.switch_to_prefix(cx)?;
            } else {
                self.status = Status::LoadFull;
            }
        }
        if self.status == Status::LoadFull {
            let mut sort = self.new_sort(&self.keys, cx)?;
            let min_group = match self.bound {
                Some(b) => {
                    let cur = b - self.bound_done;
                    if cur < MIN_GROUP_SIZE {
                        sort.set_bound(Some(cur));
                    }
                    MIN_GROUP_SIZE.min(cur).max(1)
                }
                None => MIN_GROUP_SIZE,
            };
            if let Some(p) = &self.group_pivot {
                sort.put(Some(cx), p.clone())?;
                n += 1;
                if n != min_group {
                    self.group_pivot = None;
                }
            }
            loop {
                let Some(row) = self.fetch(cx)? else {
                    self.outer_done = true;
                    self.full_out = Some(self.perform(sort, false, cx)?);
                    self.status = Status::ReadFull;
                    break;
                };
                if n < min_group {
                    n += 1;
                    if n == min_group {
                        self.group_pivot = Some(row.clone());
                    }
                    sort.put(Some(cx), row)?;
                } else if self.is_current_group(self.group_pivot.as_ref().unwrap(), &row, cx)? {
                    sort.put(Some(cx), row)?;
                    n += 1;
                } else {
                    self.group_pivot = Some(row);
                    self.add_bound_done(n);
                    self.full_out = Some(self.perform(sort, false, cx)?);
                    self.status = Status::ReadFull;
                    break;
                }
                if n > MAX_FULL_SORT_GROUP_SIZE {
                    // Probably a large group: sort what we have, then
                    // read the rest of its prefix group into a prefix sort.
                    self.group_pivot = None;
                    let sort = self.perform(sort, false, cx)?;
                    let top_n = sort.top_n;
                    self.full_out = Some(sort);
                    if top_n {
                        n = n.min(self.bound.unwrap() - self.bound_done);
                    }
                    self.n_fullsort_remaining = n;
                    self.switch_to_prefix(cx)?;
                    break;
                }
            }
        }
        if self.status == Status::LoadPrefix {
            let mut sort = self.prefix_sort.take().expect("prefix sort");
            let pivot = self.group_pivot.take().expect("group pivot");
            loop {
                let Some(row) = self.fetch(cx)? else {
                    self.outer_done = true;
                    break;
                };
                if self.is_current_group(&pivot, &row, cx)? {
                    sort.put(Some(cx), row)?;
                    n += 1;
                } else {
                    self.group_pivot = Some(row);
                    break;
                }
            }
            self.prefix_out = Some(self.perform(sort, true, cx)?);
            self.status = Status::ReadPrefix;
            self.add_bound_done(n);
        }
        if self.status == Status::ReadFull {
            Self::read(&mut self.full_out, cx)
        } else {
            Self::read(&mut self.prefix_out, cx)
        }
    }
}
