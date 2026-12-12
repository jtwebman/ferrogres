//! Deadlock detection (src/backend/storage/lmgr/deadlock.c), run once by
//! a waiter whose `deadlock_timeout` has passed (proc.c `CheckDeadLock`).
//!
//! The waits-for graph is by backend pid: hard edges to holders of a
//! conflicting mode (or the backend running an awaited xid), soft edges to
//! waiters queued ahead wanting one. A cycle of hard edges through the
//! checker is a deadlock. A cycle through soft edges is fixed by moving a
//! waiter ahead of the one it waits for, if that leaves no cycle.
//! ponytail: one reversal at a time, deepest edge first; stock's
//! `DeadLockCheckRecurse` searches combinations of reversals
//! (`ExpandConstraints`/`TopoSort`) — port it if a spec needs two at once.

use super::*;
use std::collections::HashSet;

type Procs = HashMap<u64, (i32, Option<TransactionId>)>;

/// What a backend waits for (`PGPROC.waitLock`, `waitLockMode`).
#[derive(Clone, Copy)]
struct Waiting {
    tag: LockTag,
    mode: i32,
}

/// An edge of the waits-for graph (`EDGE`).
#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub(super) to: i32,
    to_owner: u64,
    hard: bool,
}

#[derive(Default)]
pub(super) struct Graph {
    waits: HashMap<i32, Waiting>,
    pub(super) edges: HashMap<i32, Vec<Edge>>,
}

/// The backends waiting in [`Transaction::xact_wait`], each with its
/// edge to the backend running the xid. Read before the lock table is
/// locked (the xid's owner is under the transam lock).
type XidWaits = Vec<(i32, Waiting, Edge)>;

fn xid_waits(c: &Cluster, procs: &Procs) -> XidWaits {
    let mut out = Vec::new();
    for &(pid, xid) in procs.values() {
        let Some(xid) = xid else { continue };
        let Some(o) = c.xid_owner(xid) else { continue };
        let Some(&(to, _)) = procs.get(&o) else {
            continue;
        };
        if to != pid {
            let w = Waiting {
                tag: LockTag::Xid(xid),
                mode: SHARE,
            };
            let e = Edge {
                to,
                to_owner: o,
                hard: true,
            };
            out.push((pid, w, e));
        }
    }
    out
}

fn graph(
    procs: &Procs,
    map: &HashMap<RelTag, Entry>,
    xids: &XidWaits,
    lockers: &LockersWaits,
) -> Graph {
    let pid_of = |o: &u64| procs.get(o).map(|p| p.0);
    let mut g = Graph::default();
    // [`Transaction::wait_for_lockers`]: hard edges to the awaited holders
    // still holding a conflicting mode
    // ponytail: shown as a wait for the relation lock; stock waits for
    // each holder's virtual xid
    for (&o, &(ref tags, mode, ref holders)) in lockers {
        let Some(pid) = pid_of(&o) else { continue };
        let c = CONFLICTS[mode as usize];
        let tag = tags[0];
        for &(h, m) in tags
            .iter()
            .filter_map(|t| map.get(t))
            .flat_map(|e| &e.granted)
        {
            if m & c != 0
                && holders.contains(&h)
                && let Some(to) = pid_of(&h).filter(|&p| p != pid)
            {
                let edge = Edge {
                    to,
                    to_owner: h,
                    hard: true,
                };
                g.edges.entry(pid).or_default().push(edge);
            }
        }
        let tag = LockTag::Rel(tag);
        g.waits.insert(pid, Waiting { tag, mode });
    }
    for (tag, e) in map {
        for (pos, &(o, mode)) in e.waiting.iter().enumerate() {
            let Some(pid) = pid_of(&o) else { continue };
            let c = CONFLICTS[mode as usize];
            let mut add = |to_owner: u64, hard: bool| {
                if let Some(to) = pid_of(&to_owner).filter(|&p| p != pid) {
                    g.edges
                        .entry(pid)
                        .or_default()
                        .push(Edge { to, to_owner, hard });
                }
            };
            for &(h, m) in &e.granted {
                if m & c != 0 {
                    add(h, true);
                }
            }
            // a backend already holding a lock here went ahead of the
            // queue ([`Entry::blocked`])
            if !e.granted.iter().any(|g| pid_of(&g.0) == Some(pid)) {
                for &(w, m) in &e.waiting[..pos] {
                    if bit(m) & c != 0 {
                        add(w, false);
                    }
                }
            }
            let tag = LockTag::Rel(*tag);
            g.waits.insert(pid, Waiting { tag, mode });
        }
    }
    for &(pid, w, e) in xids {
        g.waits.insert(pid, w);
        g.edges.entry(pid).or_default().push(e);
    }
    g
}

impl Graph {
    /// A cycle from `me` back to itself as the `(pid, edge)` steps taken,
    /// over hard edges only unless `soft` (`FindLockCycle`).
    fn cycle(&self, me: i32, soft: bool) -> Option<Vec<(i32, Edge)>> {
        let mut path = Vec::new();
        let mut seen = HashSet::new();
        self.dfs(me, me, soft, &mut path, &mut seen).then_some(path)
    }

    fn dfs(
        &self,
        at: i32,
        me: i32,
        soft: bool,
        path: &mut Vec<(i32, Edge)>,
        seen: &mut HashSet<i32>,
    ) -> bool {
        for &e in self.edges.get(&at).into_iter().flatten() {
            if !e.hard && !soft {
                continue;
            }
            path.push((at, e));
            if e.to == me || (seen.insert(e.to) && self.dfs(e.to, me, soft, path, seen)) {
                return true;
            }
            path.pop();
        }
        false
    }

    fn report(&self, cycle: &[(i32, Edge)]) -> PgError {
        let lines = cycle.iter().map(|&(pid, e)| {
            let w = self.waits[&pid];
            (pid, w.tag, w.mode, e.to)
        });
        deadlock_report(lines)
    }
}

/// `DeadLockReport`: one line per backend of the cycle,
/// `(pid, awaited tag, mode, blocking pid)`.
pub(super) fn deadlock_report(lines: impl Iterator<Item = (i32, LockTag, i32, i32)>) -> PgError {
    let detail = lines
        .map(|(pid, tag, mode, next)| Msg {
            id: "Process %d waits for %s on %s; blocked by process %d.",
            args: errors::args![pid, mode_name(mode), describe(tag), next],
        })
        .reduce(|a, b| Msg {
            id: "%s\n%s",
            args: errors::args![a, b],
        });
    let mut e = error!(sqlstate::T_R_DEADLOCK_DETECTED, "deadlock detected")
        .hint("See server log for query details.", vec![]);
    e.detail = detail;
    e
}

impl Cluster {
    /// `CheckDeadLock` for lock owner `owner`, which waits: a deadlock
    /// error if it is on a cycle of waits that reordering wait queues
    /// can't break.
    pub(super) fn check_deadlock(&self, owner: u64) -> Result<()> {
        let procs = self.locks.procs().clone();
        let Some(&(me, _)) = procs.get(&owner) else {
            return Ok(());
        };
        let xids = xid_waits(self, &procs);
        let lockers = self.locks.lockers_waits().clone();
        let mut map = self.locks.lock();
        let g = graph(&procs, &map, &xids, &lockers);
        if let Some(c) = g.cycle(me, false) {
            return Err(g.report(&c));
        }
        let Some(c) = g.cycle(me, true) else {
            return Ok(());
        };
        // stock collects soft edges as the search unwinds: deepest first
        for &(pid, e) in c.iter().rev().filter(|s| !s.1.hard) {
            let w = g.waits[&pid];
            let LockTag::Rel(tag) = w.tag else { continue };
            let q = &mut map.get_mut(&tag).unwrap().waiting;
            let saved = q.clone();
            // the whole lock group (a leader's parallel workers wait under
            // its pid) moves, in its order, before the other's first waiter
            // (deadlock.c TopoSort keeps lock group members together)
            let pid_of = |o: &u64| procs.get(o).map(|p| p.0);
            let (moved, rest): (Vec<_>, Vec<_>) =
                q.drain(..).partition(|x| pid_of(&x.0) == Some(pid));
            *q = rest;
            let to = (q.iter().position(|x| pid_of(&x.0) == Some(e.to)))
                .or_else(|| q.iter().position(|x| x.0 == e.to_owner))
                .unwrap_or(0);
            q.splice(to..to, moved);
            if graph(&procs, &map, &xids, &lockers)
                .cycle(me, true)
                .is_none()
            {
                drop(map);
                self.locks.changed.notify_all();
                return Ok(());
            }
            map.get_mut(&tag).unwrap().waiting = saved;
        }
        Err(g.report(&c))
    }

    /// The waits-for graph now.
    pub(super) fn waits_for(&self) -> Graph {
        let procs = self.locks.procs().clone();
        let xids = xid_waits(self, &procs);
        let lockers = self.locks.lockers_waits().clone();
        graph(&procs, &self.locks.lock(), &xids, &lockers)
    }
}

/// proc.c `JoinWaitQueue`'s early deadlock: `owner` must wait for `mode`
/// on `tag` while holding locks there that the first waiter they block
/// needs, and that waiter holds a lock `mode` needs
/// (`RememberSimpleDeadLock`). Upgrades that would wait for each other
/// fail at once, without waiting for `deadlock_timeout`.
pub(super) fn simple_deadlock(
    lt: &LockTable,
    e: &Entry,
    owner: u64,
    own: &[u64],
    tag: RelTag,
    mode: i32,
) -> Option<PgError> {
    let held = e.held_by(owner);
    let &(o, m) = (e.waiting.iter())
        .filter(|w| !own.contains(&w.0))
        .find(|w| CONFLICTS[w.1 as usize] & held != 0)?;
    if CONFLICTS[mode as usize] & e.held_by(o) == 0 {
        return None;
    }
    let procs = lt.procs();
    let (me, them) = (procs.get(&owner)?.0, procs.get(&o)?.0);
    let tag = LockTag::Rel(tag);
    Some(deadlock_report(
        [(me, tag, mode, them), (them, tag, m, me)].into_iter(),
    ))
}
