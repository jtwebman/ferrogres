//! Incremental Sort (nodeIncrementalSort.c): the input comes sorted on
//! the leading `presorted` keys, so only each group of rows equal on
//! them needs sorting on the rest. Small groups are batched into one
//! full sort (at least `MIN_GROUP_SIZE` rows, on all keys); once a batch
//! passes `MAX_FULL_SORT_GROUP_SIZE` rows the node switches to sorting
//! one prefix group at a time on the remaining keys only.

use super::instr::{Extra, GroupInfo};
use super::sort::Tuplesort;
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
    LoadFullSort,
    LoadPrefixSort,
    ReadFullSort,
    ReadPrefixSort,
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
    /// The sorted rows of the last full sort, still to read or to move
    /// into prefix sorts.
    full_out: std::vec::IntoIter<Row>,
    prefix_sort: Option<Tuplesort>,
    prefix_out: std::vec::IntoIter<Row>,
    n_fullsort_remaining: i64,
    /// The first row of the next group (or the row the group so far is
    /// compared with).
    group_pivot: Option<Row>,
    transfer: Option<Row>,
    outer_done: bool,
}

impl IncSort {
    pub(super) fn new(child: Node, keys: Vec<(SortKey, Support)>, presorted: usize) -> IncSort {
        IncSort {
            child,
            keys,
            presorted,
            bound: None,
            bound_done: 0,
            status: Status::LoadFullSort,
            full_out: Vec::new().into_iter(),
            prefix_sort: None,
            prefix_out: Vec::new().into_iter(),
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
    fn is_current_group(&self, pivot: &Row, tuple: &Row) -> Result<bool> {
        Ok(compare(&self.keys[..self.presorted], pivot, tuple)? == Ordering::Equal)
    }

    /// `tuplesort_performsort` plus `instrumentSortedGroup`.
    fn perform(sort: &mut Tuplesort, prefix: bool, cx: &ExecCx) -> Result<std::vec::IntoIter<Row>> {
        let rows = sort.finish()?;
        let cells: u64 = rows.iter().map(|r| r.len() as u64).sum();
        // stock's tuplesort accounting, roughly (as for Sort)
        let kb = 25 + (rows.len() as u64 * 40 + cells * 8) / 1024;
        let method = if sort.top_n { 1 } else { 2 };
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
            g.total_kb += kb;
            g.max_kb = g.max_kb.max(kb);
        });
        Ok(rows.into_iter())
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
            None => Tuplesort::new(&self.keys[self.presorted..]),
        };
        if let Some(b) = self.bound {
            sort.set_bound(Some(b - self.bound_done));
        }
        let mut n = 0;
        while n < self.n_fullsort_remaining {
            if n == 0
                && let Some(t) = &self.transfer
            {
                sort.put(t.clone())?;
                self.group_pivot = Some(t.clone());
            } else {
                let t = self.full_out.next().expect("full sort rows");
                let pivot = self.group_pivot.get_or_insert_with(|| t.clone());
                let same = compare(&self.keys[..self.presorted], pivot, &t)? == Ordering::Equal;
                self.transfer = Some(t.clone());
                if same {
                    sort.put(t)?;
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
            self.status = Status::LoadPrefixSort;
        } else {
            self.prefix_out = Self::perform(&mut sort, true, cx)?;
            self.add_bound_done(n);
            self.status = Status::ReadPrefixSort;
        }
        Ok(())
    }

    /// `ExecIncrementalSort`.
    pub(super) fn next(&mut self, cx: &ExecCx) -> Result<Option<Row>> {
        cx.check_cancel()?;
        let mut n: i64 = 0;
        if matches!(self.status, Status::ReadFullSort | Status::ReadPrefixSort) {
            let r = if self.status == Status::ReadFullSort {
                self.full_out.next()
            } else {
                self.prefix_out.next()
            };
            if r.is_some() || self.outer_done {
                return Ok(r);
            } else if self.n_fullsort_remaining > 0 {
                self.switch_to_prefix(cx)?;
            } else {
                self.status = Status::LoadFullSort;
            }
        }
        if self.status == Status::LoadFullSort {
            let mut sort = Tuplesort::new(&self.keys);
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
                sort.put(p.clone())?;
                n += 1;
                if n != min_group {
                    self.group_pivot = None;
                }
            }
            loop {
                let Some(row) = self.child.next(cx)? else {
                    self.outer_done = true;
                    self.full_out = Self::perform(&mut sort, false, cx)?;
                    self.status = Status::ReadFullSort;
                    break;
                };
                if n < min_group {
                    n += 1;
                    if n == min_group {
                        self.group_pivot = Some(row.clone());
                    }
                    sort.put(row)?;
                } else if self.is_current_group(self.group_pivot.as_ref().unwrap(), &row)? {
                    sort.put(row)?;
                    n += 1;
                } else {
                    self.group_pivot = Some(row);
                    self.add_bound_done(n);
                    self.full_out = Self::perform(&mut sort, false, cx)?;
                    self.status = Status::ReadFullSort;
                    break;
                }
                if n > MAX_FULL_SORT_GROUP_SIZE {
                    // Probably a large group: sort what we have, then
                    // read the rest of its prefix group into a prefix sort.
                    self.group_pivot = None;
                    self.full_out = Self::perform(&mut sort, false, cx)?;
                    if sort.top_n {
                        n = n.min(self.bound.unwrap() - self.bound_done);
                    }
                    self.n_fullsort_remaining = n;
                    self.switch_to_prefix(cx)?;
                    break;
                }
            }
        }
        if self.status == Status::LoadPrefixSort {
            let mut sort = self.prefix_sort.take().expect("prefix sort");
            let pivot = self.group_pivot.take().expect("group pivot");
            loop {
                let Some(row) = self.child.next(cx)? else {
                    self.outer_done = true;
                    break;
                };
                if self.is_current_group(&pivot, &row)? {
                    sort.put(row)?;
                    n += 1;
                } else {
                    self.group_pivot = Some(row);
                    break;
                }
            }
            self.prefix_out = Self::perform(&mut sort, true, cx)?;
            self.status = Status::ReadPrefixSort;
            self.add_bound_done(n);
        }
        Ok(if self.status == Status::ReadFullSort {
            self.full_out.next()
        } else {
            self.prefix_out.next()
        })
    }
}
