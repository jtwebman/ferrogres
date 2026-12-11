//! Match execution; matches src/backend/regex/regexec.c.

use crate::comp::{SHORTER, latype_is_ahead, latype_is_pos};
use crate::dfa::{Dfa, longest, matchuntil, shortest};
use crate::locale;
use crate::nfa::{Cnfa, Color, DUPINF, NIL};
use crate::*;

/// Dissection/lookaround recursion limit (upstream: stack depth check in
/// cdissect and lacon); deep regexes run on a big stack (`Regex::deep`).
const MAX_EXEC_DEPTH: usize = 20_000;

/// Execution state (`struct vars` of regexec.c).
pub(crate) struct Vars<'a> {
    pub re: &'a Regex,
    pub s: &'a [Chr],
    pub eflags: i32,
    pub nmatch: usize,
    pub pmatch: Vec<RegMatch>,
    search_start: usize,
    details: Option<RegMatch>,
    subdfas: Vec<Option<Dfa<'a>>>,
    ladfas: Vec<Option<Dfa<'a>>>,
    lblastcss: Vec<Option<usize>>,
    lblastcp: Vec<Option<usize>>,
    depth: usize,
    cancel: Option<CancelFn<'a>>,
}

impl Vars<'_> {
    /// `INTERRUPT`: fail once the caller's cancel check is set.
    pub fn interrupt(&self) -> R<()> {
        match self.cancel {
            Some(c) if c() => Err(Error::Canceled),
            _ => Ok(()),
        }
    }
}

impl Vars<'_> {
    /// `g->compare`: do the `len` chrs at `a` and `b` match?
    pub fn compare(&self, a: usize, b: usize, len: usize) -> bool {
        let (x, y) = (&self.s[a..a + len], &self.s[b..b + len]);
        if self.re.cflags & REG_ICASE != 0 {
            locale::caseeq(&self.re.ct, x, y)
        } else {
            x == y
        }
    }
}

/// `pg_regexec`.
pub(crate) fn exec(
    re: &Regex,
    string: &[Chr],
    search_start: usize,
    pmatch: &mut [RegMatch],
    eflags: i32,
    details: Option<&mut RegMatch>,
    cancel: Option<CancelFn>,
) -> R<bool> {
    if search_start > string.len() {
        return Ok(false);
    }
    if re.cflags & REG_EXPECT != 0 && details.is_none() {
        return Err(Error::InvArg);
    }
    if re.info & REG_UIMPOSSIBLE != 0 {
        return Ok(false);
    }
    let backref = re.info & REG_UBACKREF != 0;
    let mut nmatch = pmatch.len();
    let worklen = if backref && nmatch <= re.nsub {
        re.nsub + 1
    } else {
        for m in pmatch.iter_mut().skip(1) {
            *m = RegMatch::UNSET;
        }
        nmatch = nmatch.min(re.nsub + 1);
        nmatch
    };
    let mut v = Vars {
        re,
        s: string,
        eflags,
        nmatch: worklen,
        pmatch: vec![RegMatch::UNSET; worklen],
        search_start,
        details: None,
        subdfas: (0..re.ntree).map(|_| None).collect(),
        ladfas: (0..re.lacons.len()).map(|_| None).collect(),
        lblastcss: vec![None; re.lacons.len()],
        lblastcp: vec![None; re.lacons.len()],
        depth: 0,
        cancel,
    };
    let root = &re.tree[re.root];
    let ok = if backref {
        cfind(&mut v, &root.cnfa)?
    } else {
        find(&mut v, &root.cnfa)?
    };
    if let (Some(d), Some(out)) = (v.details, details) {
        *out = d;
    }
    if ok && nmatch > 0 {
        pmatch[..nmatch].copy_from_slice(&v.pmatch[..nmatch]);
        if re.cflags & REG_NOSUB != 0 {
            for m in pmatch.iter_mut().take(nmatch).skip(1) {
                *m = RegMatch::UNSET;
            }
        }
    }
    Ok(ok)
}

fn set_details(v: &mut Vars, cold: Option<usize>) {
    if v.re.cflags & REG_EXPECT != 0 {
        let stop = v.s.len() as i64;
        v.details = Some(RegMatch {
            so: cold.map_or(stop, |c| c as i64),
            eo: stop,
        });
    }
}

/// `find`: the no-backreference case.
fn find<'a>(v: &mut Vars<'a>, cnfa: &'a Cnfa) -> R<bool> {
    let re = v.re;
    let shorter = re.tree[re.root].flags & SHORTER != 0;
    let stop = v.s.len();
    let mut s = Dfa::new(&re.search, v.eflags)?;
    let mut cold = None;
    let start = v.search_start;
    let close = shortest(v, &mut s, start, start, stop, Some(&mut cold), None)?;
    set_details(v, cold);
    let Some(close) = close else {
        return Ok(false);
    };
    if v.nmatch == 0 {
        return Ok(true);
    }
    let open = cold.unwrap();
    let mut cold = None;
    let mut d = Dfa::new(cnfa, v.eflags)?;
    let mut found = None;
    for begin in open..=close {
        let mut hitend = false;
        let end = if shorter {
            shortest(v, &mut d, begin, begin, stop, None, Some(&mut hitend))?
        } else {
            longest(v, &mut d, begin, stop, Some(&mut hitend))?
        };
        if hitend && cold.is_none() {
            cold = Some(begin);
        }
        if let Some(end) = end {
            found = Some((begin, end));
            break;
        }
    }
    let Some((begin, end)) = found else {
        return Err(Error::Assert);
    };
    v.pmatch[0] = RegMatch {
        so: begin as i64,
        eo: end as i64,
    };
    set_details(v, cold);
    if v.nmatch == 1 {
        return Ok(true);
    }
    cdissect(v, re.root, begin, end)
}

/// `cfind`: with backreferences.
fn cfind<'a>(v: &mut Vars<'a>, cnfa: &'a Cnfa) -> R<bool> {
    let re = v.re;
    let mut s = Dfa::new(&re.search, v.eflags)?;
    let mut d = Dfa::new(cnfa, v.eflags)?;
    let mut cold = None;
    let r = cfindloop(v, &mut d, &mut s, &mut cold)?;
    set_details(v, cold);
    Ok(r)
}

fn cfindloop(v: &mut Vars, d: &mut Dfa, s: &mut Dfa, coldp: &mut Option<usize>) -> R<bool> {
    let re = v.re;
    let shorter = re.tree[re.root].flags & SHORTER != 0;
    let stop = v.s.len();
    let mut cold = None;
    let mut close = v.search_start;
    loop {
        let c = shortest(v, s, close, close, stop, Some(&mut cold), None);
        let c = match c {
            Ok(c) => c,
            Err(e) => {
                *coldp = cold;
                return Err(e);
            }
        };
        let Some(c) = c else { break };
        close = c;
        let open = cold.unwrap();
        cold = None;
        for begin in open..=close {
            let mut estart = begin;
            let mut estop = stop;
            loop {
                let mut hitend = false;
                let end = if shorter {
                    shortest(v, d, begin, estart, estop, None, Some(&mut hitend))
                } else {
                    longest(v, d, begin, estop, Some(&mut hitend))
                };
                let end = match end {
                    Ok(e) => e,
                    Err(e) => {
                        *coldp = cold;
                        return Err(e);
                    }
                };
                if hitend && cold.is_none() {
                    cold = Some(begin);
                }
                let Some(end) = end else { break };
                match cdissect(v, re.root, begin, end) {
                    Ok(true) => {
                        if v.nmatch > 0 {
                            v.pmatch[0] = RegMatch {
                                so: begin as i64,
                                eo: end as i64,
                            };
                        }
                        *coldp = cold;
                        return Ok(true);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        *coldp = cold;
                        return Err(e);
                    }
                }
                if shorter {
                    if end == estop {
                        break;
                    }
                    estart = end + 1;
                } else {
                    if end == begin {
                        break;
                    }
                    estop = end - 1;
                }
            }
        }
        close += 1;
        if close >= stop {
            break;
        }
    }
    *coldp = cold;
    Ok(false)
}

/// `zaptreesubs`: clear the subexpression matches within a subtree.
fn zaptreesubs(v: &mut Vars, t: usize) {
    let re = v.re;
    let n = re.tree[t].capno;
    if n > 0 && n < v.nmatch {
        v.pmatch[n] = RegMatch::UNSET;
    }
    let mut t2 = re.tree[t].child;
    while t2 != NIL {
        zaptreesubs(v, t2);
        t2 = re.tree[t2].sibling;
    }
}

/// `getsubdfa`, taking the DFA out of the cache for the call (it goes back
/// with [`putsubdfa`]).
fn getsubdfa<'a>(v: &mut Vars<'a>, t: usize) -> R<Dfa<'a>> {
    let re = v.re;
    let id = re.tree[t].id;
    if let Some(d) = v.subdfas[id].take() {
        return Ok(d);
    }
    let sub = &re.tree[t];
    let mut d = Dfa::new(&sub.cnfa, v.eflags)?;
    if sub.op == b'b' {
        d.backno = sub.backno as i32;
        d.backmin = sub.min;
        d.backmax = sub.max;
    }
    Ok(d)
}

fn putsubdfa<'a>(v: &mut Vars<'a>, t: usize, d: Dfa<'a>) {
    let id = v.re.tree[t].id;
    v.subdfas[id] = Some(d);
}

/// `longest` on a tree node's DFA.
fn sub_longest(v: &mut Vars, t: usize, start: usize, stop: usize) -> R<Option<usize>> {
    let mut d = getsubdfa(v, t)?;
    let r = longest(v, &mut d, start, stop, None);
    putsubdfa(v, t, d);
    r
}

/// `shortest` on a tree node's DFA.
fn sub_shortest(v: &mut Vars, t: usize, start: usize, min: usize, max: usize) -> R<Option<usize>> {
    let mut d = getsubdfa(v, t)?;
    let r = shortest(v, &mut d, start, min, max, None, None);
    putsubdfa(v, t, d);
    r
}

/// `cdissect`: check backrefs and place subexpression matches for the
/// proposed match `begin..end` of node `t` (whose DFA already accepted
/// it). `Ok(false)` is REG_NOMATCH.
fn cdissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    v.interrupt()?;
    if v.depth >= MAX_EXEC_DEPTH {
        return Err(Error::ETooBig);
    }
    v.depth += 1;
    let r = cdissect_inner(v, t, begin, end);
    v.depth -= 1;
    let ok = r?;
    let n = v.re.tree[t].capno;
    if ok && n > 0 && n < v.nmatch {
        v.pmatch[n] = RegMatch {
            so: begin as i64,
            eo: end as i64,
        };
    }
    Ok(ok)
}

fn cdissect_inner(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let re = v.re;
    let node = &re.tree[t];
    match node.op {
        b'=' => Ok(true),
        b'b' => Ok(cbrdissect(v, t, begin, end)),
        b'.' => {
            if re.tree[node.child].flags & SHORTER != 0 {
                crevcondissect(v, t, begin, end)
            } else {
                ccondissect(v, t, begin, end)
            }
        }
        b'|' => caltdissect(v, t, begin, end),
        b'*' => {
            if re.tree[node.child].flags & SHORTER != 0 {
                creviterdissect(v, t, begin, end)
            } else {
                citerdissect(v, t, begin, end)
            }
        }
        b'(' => cdissect(v, node.child, begin, end),
        _ => Err(Error::Assert),
    }
}

/// `ccondissect`: concatenation, left child longest-first.
fn ccondissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let left = v.re.tree[t].child;
    let right = v.re.tree[left].sibling;
    let Some(mut mid) = sub_longest(v, left, begin, end)? else {
        return Ok(false);
    };
    loop {
        if sub_longest(v, right, mid, end)? == Some(end) && cdissect(v, left, begin, mid)? {
            if cdissect(v, right, mid, end)? {
                return Ok(true);
            }
            zaptreesubs(v, left);
        }
        if mid == begin {
            return Ok(false);
        }
        match sub_longest(v, left, begin, mid - 1)? {
            Some(m) => mid = m,
            None => return Ok(false),
        }
    }
}

/// `crevcondissect`: concatenation, left child shortest-first.
fn crevcondissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let left = v.re.tree[t].child;
    let right = v.re.tree[left].sibling;
    let Some(mut mid) = sub_shortest(v, left, begin, begin, end)? else {
        return Ok(false);
    };
    loop {
        if sub_longest(v, right, mid, end)? == Some(end) && cdissect(v, left, begin, mid)? {
            if cdissect(v, right, mid, end)? {
                return Ok(true);
            }
            zaptreesubs(v, left);
        }
        if mid == end {
            return Ok(false);
        }
        match sub_shortest(v, left, begin, mid + 1, end)? {
            Some(m) => mid = m,
            None => return Ok(false),
        }
    }
}

/// `cbrdissect`: a backreference.
fn cbrdissect(v: &Vars, t: usize, begin: usize, end: usize) -> bool {
    let node = &v.re.tree[t];
    let n = node.backno;
    let (min, max) = (node.min, node.max);
    let m = v.pmatch[n];
    if m.so == -1 {
        return false;
    }
    let (bs, brlen) = (m.so as usize, (m.eo - m.so) as usize);
    if brlen == 0 {
        return begin == end && min <= max;
    }
    if begin == end {
        return min == 0;
    }
    let tlen = end - begin;
    if !tlen.is_multiple_of(brlen) {
        return false;
    }
    let numreps = tlen / brlen;
    if numreps < min as usize || (numreps > max as usize && max != DUPINF) {
        return false;
    }
    (0..numreps).all(|i| v.compare(bs, begin + i * brlen, brlen))
}

/// `caltdissect`: alternation.
fn caltdissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let mut t = v.re.tree[t].child;
    while t != NIL {
        if sub_longest(v, t, begin, end)? == Some(end) && cdissect(v, t, begin, end)? {
            return Ok(true);
        }
        t = v.re.tree[t].sibling;
    }
    Ok(false)
}

/// `citerdissect`: iteration, child longest-first.
fn citerdissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let node = &v.re.tree[t];
    let child = node.child;
    let (tmin, tmax) = (node.min, node.max);
    let min_matches = tmin.max(1) as usize;
    let mut max_matches = end - begin;
    if tmax != DUPINF && max_matches > tmax as usize {
        max_matches = tmax as usize;
    }
    if max_matches < min_matches {
        max_matches = min_matches;
    }
    let mut endpts: Vec<usize> = vec![0; max_matches + 1];
    endpts[0] = begin;
    let mut d = getsubdfa(v, child)?;
    let r = (|| -> R<bool> {
        let mut nverified = 0;
        let mut k = 1;
        let mut limit = end;
        'outer: while k > 0 {
            match longest(v, &mut d, endpts[k - 1], limit, None)? {
                None => {
                    k -= 1;
                }
                Some(e) => {
                    endpts[k] = e;
                    if nverified >= k {
                        nverified = k - 1;
                    }
                    if e != end {
                        // Another iteration if allowed, rejecting a
                        // zero-length one unless needed to reach min.
                        if k < max_matches
                            && !(e == endpts[k - 1]
                                && (k >= min_matches || min_matches - k < end - e))
                        {
                            k += 1;
                            limit = end;
                            continue 'outer;
                        }
                        if k >= max_matches {
                            k -= 1;
                        }
                    } else if k >= min_matches {
                        let mut i = nverified + 1;
                        while i <= k {
                            zaptreesubs(v, child);
                            // cdissect(child) never needs the child's own DFA.
                            if cdissect(v, child, endpts[i - 1], endpts[i])? {
                                nverified = i;
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        if i > k {
                            return Ok(true);
                        }
                        k = i;
                    }
                }
            }
            // backtrack: consider shorter versions of the k'th sub-match.
            while k > 0 {
                let prev_end = endpts[k - 1];
                if endpts[k] > prev_end {
                    limit = endpts[k] - 1;
                    if limit > prev_end || (k < min_matches && min_matches - k >= end - prev_end) {
                        break;
                    }
                }
                k -= 1;
            }
        }
        Ok(false)
    })();
    putsubdfa(v, child, d);
    if r? {
        return Ok(true);
    }
    Ok(tmin == 0 && begin == end)
}

/// `creviterdissect`: iteration, child shortest-first.
fn creviterdissect(v: &mut Vars, t: usize, begin: usize, end: usize) -> R<bool> {
    let node = &v.re.tree[t];
    let child = node.child;
    let (tmin, tmax) = (node.min, node.max);
    let mut min_matches = tmin as usize;
    if tmin <= 0 {
        if begin == end {
            return Ok(true);
        }
        min_matches = 1;
    }
    let mut max_matches = end - begin;
    if tmax != DUPINF && max_matches > tmax as usize {
        max_matches = tmax as usize;
    }
    if max_matches < min_matches {
        max_matches = min_matches;
    }
    let mut endpts: Vec<usize> = vec![0; max_matches + 1];
    endpts[0] = begin;
    let mut d = getsubdfa(v, child)?;
    let r = (|| -> R<bool> {
        let mut nverified = 0;
        let mut k = 1;
        let mut limit = begin;
        'outer: while k > 0 {
            if limit == endpts[k - 1]
                && limit != end
                && (k >= min_matches || min_matches - k < end - limit)
            {
                limit += 1;
            }
            if k >= max_matches {
                limit = end;
            }
            match shortest(v, &mut d, endpts[k - 1], limit, end, None, None)? {
                None => {
                    k -= 1;
                }
                Some(e) => {
                    endpts[k] = e;
                    if nverified >= k {
                        nverified = k - 1;
                    }
                    if e != end {
                        if k >= max_matches {
                            k -= 1;
                        } else {
                            k += 1;
                            limit = endpts[k - 1];
                            continue 'outer;
                        }
                    } else if k >= min_matches {
                        let mut i = nverified + 1;
                        while i <= k {
                            zaptreesubs(v, child);
                            // cdissect(child) never needs the child's own DFA.
                            if cdissect(v, child, endpts[i - 1], endpts[i])? {
                                nverified = i;
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        if i > k {
                            return Ok(true);
                        }
                        k = i;
                    }
                }
            }
            // backtrack: consider longer versions of the k'th sub-match.
            while k > 0 {
                if endpts[k] < end {
                    limit = endpts[k] + 1;
                    break;
                }
                k -= 1;
            }
        }
        Ok(false)
    })();
    putsubdfa(v, child, d);
    r
}

/// `lacon`: is lookaround constraint `co` (a LACON "color" of `pcnfa`)
/// satisfied at `cp`?
pub(crate) fn lacon(v: &mut Vars, pcnfa: &Cnfa, cp: usize, co: Color) -> R<bool> {
    if v.depth >= MAX_EXEC_DEPTH {
        return Err(Error::ETooBig);
    }
    let re = v.re;
    let n = (co as i32 - pcnfa.ncolors as i32) as usize;
    let sub = &re.lacons[n];
    let mut d = match v.ladfas[n].take() {
        Some(d) => d,
        None => Dfa::new(&sub.cnfa, v.eflags)?,
    };
    v.depth += 1;
    let r = if latype_is_ahead(sub.latype) {
        let stop = v.s.len();
        shortest(v, &mut d, cp, cp, stop, None, None)
            .map(|end| end.is_some() == latype_is_pos(sub.latype))
    } else {
        let (mut css, mut lcp) = (v.lblastcss[n], v.lblastcp[n]);
        let r = matchuntil(v, &mut d, cp, &mut css, &mut lcp);
        v.lblastcss[n] = css;
        v.lblastcp[n] = lcp;
        r.map(|m| m == latype_is_pos(sub.latype))
    };
    v.depth -= 1;
    v.ladfas[n] = Some(d);
    r
}
