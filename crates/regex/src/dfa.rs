//! Lazy DFA over a compacted NFA; matches src/backend/regex/rege_dfa.c.
//!
//! State sets ("ssets") are built on demand in a cache of `2 * nstates`
//! entries; positions are indexes into the subject string (`None` for
//! upstream's NULL pointers, which order before every position).

use crate::REG_NOTBOL;
use crate::REG_NOTEOL;
use crate::REG_SMALL;
use crate::exec::Vars;
use crate::nfa::{
    CNFA_NOPROGRESS, COLORLESS, Cnfa, Color, DUPINF, HASLACONS, MATCHALL, NIL, RAINBOW, WHITE,
};
use crate::{Error, R};

const STARTER: u8 = 0o1;
const POSTSTATE: u8 = 0o2;
const LOCKED: u8 = 0o4;
const NOPROGRESS: u8 = 0o10;

const UBITS: usize = 32;

#[derive(Clone, Copy, Debug)]
struct Arcp {
    ss: usize,
    co: Color,
}

const NOARC: Arcp = Arcp { ss: NIL, co: WHITE };

#[derive(Clone, Debug)]
struct Sset {
    hash: u32,
    flags: u8,
    ins: Arcp,
    lastseen: Option<usize>,
}

pub(crate) struct Dfa<'a> {
    nssets: usize,
    nssused: usize,
    nstates: usize,
    ncolors: usize,
    wordsper: usize,
    ssets: Vec<Sset>,
    /// Bit vectors, `wordsper` words per sset.
    states: Vec<u32>,
    work: Vec<u32>,
    /// Out-arc target per (sset, color); NIL if not built yet.
    outs: Vec<usize>,
    /// In-arc chain links per (sset, color).
    inchain: Vec<Arcp>,
    pub cnfa: &'a Cnfa,
    lastpost: Option<usize>,
    lastnopr: Option<usize>,
    search: usize,
    pub backno: i32,
    pub backmin: i32,
    pub backmax: i32,
}

fn hash(bv: &[u32]) -> u32 {
    bv.iter().fold(0, |h, &w| h ^ w)
}

fn isbset(bv: &[u32], n: usize) -> bool {
    bv[n / UBITS] & (1 << (n % UBITS)) != 0
}

fn bset(bv: &mut [u32], n: usize) {
    bv[n / UBITS] |= 1 << (n % UBITS);
}

impl<'a> Dfa<'a> {
    /// `newdfa`.
    pub fn new(cnfa: &'a Cnfa, eflags: i32) -> R<Dfa<'a>> {
        let nss = cnfa.nstates * 2;
        let wordsper = cnfa.nstates.div_ceil(UBITS);
        if wordsper >= i32::MAX as usize / (nss + 1) || cnfa.ncolors >= i32::MAX as usize / nss {
            return Err(Error::ETooBig);
        }
        let nssets = if eflags & REG_SMALL != 0 { 7 } else { nss };
        // Upstream's preallocated small DFA has room for 40 ssets.
        let alloc = nss.max(nssets);
        Ok(Dfa {
            nssets,
            nssused: 0,
            nstates: cnfa.nstates,
            ncolors: cnfa.ncolors,
            wordsper,
            // Grown one sset at a time by pickss, as upstream initializes
            // them lazily.
            ssets: Vec::with_capacity(alloc.min(16)),
            states: Vec::with_capacity(alloc.min(16) * wordsper),
            work: vec![0; wordsper],
            outs: Vec::with_capacity(alloc.min(16) * cnfa.ncolors),
            inchain: Vec::with_capacity(alloc.min(16) * cnfa.ncolors),
            cnfa,
            lastpost: None,
            lastnopr: None,
            search: 0,
            backno: -1,
            backmin: 0,
            backmax: 0,
        })
    }

    fn st(&self, ss: usize) -> &[u32] {
        &self.states[ss * self.wordsper..(ss + 1) * self.wordsper]
    }
    fn out(&self, ss: usize, co: Color) -> usize {
        self.outs[ss * self.ncolors + co as usize]
    }
}

fn startcolor(v: &Vars, d: &Dfa, cp: usize) -> Color {
    if cp == 0 {
        d.cnfa.bos[if v.eflags & REG_NOTBOL != 0 { 0 } else { 1 }]
    } else {
        v.re.cm.getcolor(v.s[cp - 1])
    }
}

fn eoscolor(v: &Vars, d: &Dfa) -> Color {
    d.cnfa.eos[if v.eflags & REG_NOTEOL != 0 { 0 } else { 1 }]
}

/// `longest`: longest-preferred match from `start` ending at or before
/// `stop`. `hitstop` records whether the scan reached the string's end.
pub(crate) fn longest(
    v: &mut Vars,
    d: &mut Dfa,
    start: usize,
    stop: usize,
    mut hitstop: Option<&mut bool>,
) -> R<Option<usize>> {
    let vstop = v.s.len();
    let realstop = if stop == vstop { stop } else { stop + 1 };
    if let Some(h) = hitstop.as_deref_mut() {
        *h = false;
    }
    if d.backno >= 0 && v.pmatch[d.backno as usize].so >= 0 {
        let cp = dfa_backref(v, d, start, start, stop, false);
        if cp == Some(vstop)
            && stop == vstop
            && let Some(h) = hitstop
        {
            *h = true;
        }
        return Ok(cp);
    }
    if d.cnfa.flags & MATCHALL != 0 {
        let nchr = stop - start;
        let maxmatchall = d.cnfa.maxmatchall;
        if (nchr as i64) < d.cnfa.minmatchall as i64 {
            return Ok(None);
        }
        if maxmatchall == DUPINF {
            if stop == vstop
                && let Some(h) = hitstop
            {
                *h = true;
            }
        } else {
            if stop == vstop
                && nchr as i64 <= maxmatchall as i64 + 1
                && let Some(h) = hitstop
            {
                *h = true;
            }
            if nchr as i64 > maxmatchall as i64 {
                return Ok(Some(start + maxmatchall as usize));
            }
        }
        return Ok(Some(stop));
    }

    let mut css = initialize(v, d, start)?;
    let mut cp = start;
    let co = startcolor(v, d, cp);
    css = match miss(v, d, css, co, cp, start)? {
        Some(s) => s,
        None => return Ok(None),
    };
    d.ssets[css].lastseen = Some(cp);
    while cp < realstop {
        let co = v.re.cm.getcolor(v.s[cp]);
        let mut ss = d.out(css, co);
        if ss == NIL {
            match miss(v, d, css, co, cp + 1, start)? {
                Some(s) => ss = s,
                None => break,
            }
        }
        cp += 1;
        d.ssets[ss].lastseen = Some(cp);
        css = ss;
    }

    if cp == vstop && stop == vstop {
        if let Some(h) = hitstop {
            *h = true;
        }
        let co = eoscolor(v, d);
        let ss = miss(v, d, css, co, cp, start)?;
        if let Some(ss) = ss {
            if d.ssets[ss].flags & POSTSTATE != 0 {
                return Ok(Some(cp));
            }
            d.ssets[ss].lastseen = Some(cp);
        }
    }

    let mut post = d.lastpost;
    for ss in &d.ssets[..d.nssused] {
        if ss.flags & POSTSTATE != 0
            && post != ss.lastseen
            && (post.is_none() || post < ss.lastseen)
        {
            post = ss.lastseen;
        }
    }
    Ok(post.map(|p| p - 1))
}

/// `shortest`: shortest-preferred match from `start` ending between `min`
/// and `max`. `coldp` gets the last no-progress position.
pub(crate) fn shortest(
    v: &mut Vars,
    d: &mut Dfa,
    start: usize,
    mut min: usize,
    max: usize,
    mut coldp: Option<&mut Option<usize>>,
    mut hitstop: Option<&mut bool>,
) -> R<Option<usize>> {
    let vstop = v.s.len();
    let realmin = if min == vstop { min } else { min + 1 };
    let realmax = if max == vstop { max } else { max + 1 };
    if let Some(c) = coldp.as_deref_mut() {
        *c = None;
    }
    if let Some(h) = hitstop.as_deref_mut() {
        *h = false;
    }
    if d.backno >= 0 && v.pmatch[d.backno as usize].so >= 0 {
        let cp = dfa_backref(v, d, start, min, max, true);
        if cp.is_some()
            && let Some(c) = coldp
        {
            *c = Some(start);
        }
        return Ok(cp);
    }
    if d.cnfa.flags & MATCHALL != 0 {
        let nchr = (min - start) as i64;
        if d.cnfa.maxmatchall != DUPINF && nchr > d.cnfa.maxmatchall as i64 {
            return Ok(None);
        }
        if ((max - start) as i64) < d.cnfa.minmatchall as i64 {
            return Ok(None);
        }
        if nchr < d.cnfa.minmatchall as i64 {
            min = start + d.cnfa.minmatchall as usize;
        }
        if let Some(c) = coldp {
            *c = Some(start);
        }
        return Ok(Some(min));
    }

    let mut css = initialize(v, d, start)?;
    let mut cp = start;
    let co = startcolor(v, d, cp);
    css = match miss(v, d, css, co, cp, start)? {
        Some(s) => s,
        None => return Ok(None),
    };
    d.ssets[css].lastseen = Some(cp);
    let mut ss = Some(css);
    while cp < realmax {
        let co = v.re.cm.getcolor(v.s[cp]);
        let mut s = d.out(css, co);
        if s == NIL {
            match miss(v, d, css, co, cp + 1, start)? {
                Some(x) => s = x,
                None => {
                    ss = None;
                    break;
                }
            }
        }
        ss = Some(s);
        cp += 1;
        d.ssets[s].lastseen = Some(cp);
        css = s;
        if d.ssets[s].flags & POSTSTATE != 0 && cp >= realmin {
            break;
        }
    }
    let Some(mut s) = ss else {
        return Ok(None);
    };
    if let Some(c) = coldp {
        *c = Some(lastcold(d));
    }
    if d.ssets[s].flags & POSTSTATE != 0 && cp > min {
        cp -= 1;
    } else if cp == vstop && max == vstop {
        let co = eoscolor(v, d);
        let r = miss(v, d, css, co, cp, start)?;
        let post = r.is_some_and(|x| d.ssets[x].flags & POSTSTATE != 0);
        if !post {
            if let Some(h) = hitstop {
                *h = true;
            }
            return Ok(None);
        }
        s = r.unwrap();
    }
    if d.ssets[s].flags & POSTSTATE == 0 {
        return Ok(None);
    }
    Ok(Some(cp))
}

/// `matchuntil`: incremental search-NFA matching for lookbehinds: is there
/// a match from the string start ending at `probe`? State carries over
/// between calls with nondecreasing probes.
pub(crate) fn matchuntil(
    v: &mut Vars,
    d: &mut Dfa,
    probe: usize,
    lastcss: &mut Option<usize>,
    lastcp: &mut Option<usize>,
) -> R<bool> {
    let vstop = v.s.len();
    if d.cnfa.flags & MATCHALL != 0 {
        return Ok(probe as i64 >= d.cnfa.minmatchall as i64);
    }
    let mut cp;
    let mut css;
    match (*lastcp, *lastcss) {
        (Some(c), _) if c <= probe => {
            cp = c;
            match *lastcss {
                Some(s) => css = s,
                None => return Ok(false),
            }
        }
        _ => {
            cp = 0;
            css = initialize(v, d, cp)?;
            let co = d.cnfa.bos[if v.eflags & REG_NOTBOL != 0 { 0 } else { 1 }];
            css = match miss(v, d, css, co, cp, 0)? {
                Some(s) => s,
                None => return Ok(false),
            };
            d.ssets[css].lastseen = Some(cp);
        }
    }
    let mut ss = Some(css);
    while cp < probe {
        let co = v.re.cm.getcolor(v.s[cp]);
        let mut s = d.out(css, co);
        if s == NIL {
            match miss(v, d, css, co, cp + 1, 0)? {
                Some(x) => s = x,
                None => {
                    ss = None;
                    break;
                }
            }
        }
        ss = Some(s);
        cp += 1;
        d.ssets[s].lastseen = Some(cp);
        css = s;
    }
    *lastcss = ss;
    *lastcp = Some(cp);
    if ss.is_none() {
        return Ok(false);
    }
    let r = if cp < vstop {
        let co = v.re.cm.getcolor(v.s[cp]);
        let s = d.out(css, co);
        if s == NIL {
            miss(v, d, css, co, cp + 1, 0)?
        } else {
            Some(s)
        }
    } else {
        let co = eoscolor(v, d);
        miss(v, d, css, co, cp, 0)?
    };
    Ok(r.is_some_and(|s| d.ssets[s].flags & POSTSTATE != 0))
}

/// `dfa_backref`: best match end for a backreference whose referent is
/// known.
fn dfa_backref(
    v: &Vars,
    d: &Dfa,
    start: usize,
    min: usize,
    max: usize,
    shortest: bool,
) -> Option<usize> {
    let n = d.backno as usize;
    let (backmin, backmax) = (d.backmin as usize, d.backmax);
    let m = v.pmatch[n];
    if m.so == -1 {
        return None;
    }
    let (bs, brlen) = (m.so as usize, (m.eo - m.so) as usize);
    if brlen == 0 {
        if min == start && d.backmin <= d.backmax {
            return Some(start);
        }
        return None;
    }
    let mut minreps = if min <= start {
        0
    } else {
        (min - start - 1) / brlen + 1
    };
    let mut maxreps = (max - start) / brlen;
    if minreps < backmin {
        minreps = backmin;
    }
    if backmax != DUPINF && maxreps > backmax as usize {
        maxreps = backmax as usize;
    }
    if maxreps < minreps {
        return None;
    }
    if shortest && minreps == 0 {
        return Some(start);
    }
    let mut p = start;
    let mut numreps = 0;
    while numreps < maxreps {
        if !v.compare(bs, p, brlen) {
            break;
        }
        p += brlen;
        numreps += 1;
        if shortest && numreps >= minreps {
            break;
        }
    }
    if numreps >= minreps { Some(p) } else { None }
}

/// `lastcold`: last point at which no progress had been made.
fn lastcold(d: &Dfa) -> usize {
    let mut nopr = d.lastnopr.unwrap_or(0);
    for ss in &d.ssets[..d.nssused] {
        if ss.flags & NOPROGRESS != 0 && Some(nopr) < ss.lastseen {
            nopr = ss.lastseen.unwrap();
        }
    }
    nopr
}

/// `initialize`: the starting state set.
fn initialize(v: &mut Vars, d: &mut Dfa, start: usize) -> R<usize> {
    let ss = if d.nssused > 0 && d.ssets[0].flags & STARTER != 0 {
        0
    } else {
        let ss = getvacant(v, d, start, start)?;
        let w = d.wordsper;
        let bv = &mut d.states[ss * w..(ss + 1) * w];
        bv.fill(0);
        bset(bv, d.cnfa.pre);
        d.ssets[ss].hash = hash(bv);
        d.ssets[ss].flags = STARTER | LOCKED | NOPROGRESS;
        ss
    };
    for s in &mut d.ssets[..d.nssused] {
        s.lastseen = None;
    }
    d.ssets[ss].lastseen = Some(start);
    d.lastpost = None;
    d.lastnopr = None;
    Ok(ss)
}

/// `miss`: the state set after consuming color `co` from `css` (cache
/// miss path). `cp` is the position after that character.
fn miss(
    v: &mut Vars,
    d: &mut Dfa,
    css: usize,
    co: Color,
    cp: usize,
    start: usize,
) -> R<Option<usize>> {
    v.interrupt()?;
    let o = d.out(css, co);
    if o != NIL {
        return Ok(Some(o));
    }
    let cnfa = d.cnfa;
    d.work.fill(0);
    let ispseudocolor = v.re.cm.is_pseudo(co);
    let mut ispost = false;
    let mut noprogress = true;
    let mut gotstate = false;
    for i in 0..d.nstates {
        if isbset(d.st(css), i) {
            let mut k = cnfa.states[i];
            while cnfa.arcs[k].co != COLORLESS {
                let ca = cnfa.arcs[k];
                if ca.co == co || (ca.co == RAINBOW && !ispseudocolor) {
                    bset(&mut d.work, ca.to());
                    gotstate = true;
                    if ca.to() == cnfa.post {
                        ispost = true;
                    }
                    if cnfa.stflags[ca.to()] & CNFA_NOPROGRESS == 0 {
                        noprogress = false;
                    }
                }
                k += 1;
            }
        }
    }
    if !gotstate {
        return Ok(None);
    }
    let mut dolacons = cnfa.flags & HASLACONS != 0;
    let mut sawlacons = false;
    while dolacons {
        dolacons = false;
        for i in 0..d.nstates {
            if isbset(&d.work, i) {
                let mut k = cnfa.states[i];
                while cnfa.arcs[k].co != COLORLESS {
                    let ca = cnfa.arcs[k];
                    k += 1;
                    if (ca.co as i32) < cnfa.ncolors as i32 || isbset(&d.work, ca.to()) {
                        continue;
                    }
                    sawlacons = true;
                    if !crate::exec::lacon(v, cnfa, cp, ca.co)? {
                        continue;
                    }
                    bset(&mut d.work, ca.to());
                    dolacons = true;
                    if ca.to() == cnfa.post {
                        ispost = true;
                    }
                    if cnfa.stflags[ca.to()] & CNFA_NOPROGRESS == 0 {
                        noprogress = false;
                    }
                }
            }
        }
    }
    let h = hash(&d.work);
    let mut found = None;
    for p in 0..d.nssused {
        if d.ssets[p].hash == h && d.st(p) == &d.work[..] {
            found = Some(p);
            break;
        }
    }
    let p = match found {
        Some(p) => p,
        None => {
            let p = getvacant(v, d, cp, start)?;
            let w = d.wordsper;
            let (states, work) = (&mut d.states, &d.work);
            states[p * w..(p + 1) * w].copy_from_slice(work);
            d.ssets[p].hash = h;
            d.ssets[p].flags = if ispost { POSTSTATE } else { 0 };
            if noprogress {
                d.ssets[p].flags |= NOPROGRESS;
            }
            p
        }
    };
    if !sawlacons {
        let idx = css * d.ncolors + co as usize;
        d.outs[idx] = p;
        d.inchain[idx] = d.ssets[p].ins;
        d.ssets[p].ins = Arcp { ss: css, co };
    }
    Ok(Some(p))
}

/// `getvacant`: a free state set, unlinked from the arc graph.
fn getvacant(v: &mut Vars, d: &mut Dfa, cp: usize, start: usize) -> R<usize> {
    let _ = v;
    let ss = pickss(d, cp, start)?;
    let nc = d.ncolors;
    let mut ap = d.ssets[ss].ins;
    while ap.ss != NIL {
        let idx = ap.ss * nc + ap.co as usize;
        d.outs[idx] = NIL;
        ap = d.inchain[idx];
        d.inchain[idx].ss = NIL;
    }
    d.ssets[ss].ins.ss = NIL;
    for i in 0..nc {
        let p = d.outs[ss * nc + i];
        if p == NIL {
            continue;
        }
        let pins = d.ssets[p].ins;
        if pins.ss == ss && pins.co as usize == i {
            d.ssets[p].ins = d.inchain[ss * nc + i];
        } else {
            let mut lastap = NOARC;
            let mut ap = pins;
            while ap.ss != NIL && !(ap.ss == ss && ap.co as usize == i) {
                lastap = ap;
                ap = d.inchain[ap.ss * nc + ap.co as usize];
            }
            d.inchain[lastap.ss * nc + lastap.co as usize] = d.inchain[ss * nc + i];
        }
        d.outs[ss * nc + i] = NIL;
        d.inchain[ss * nc + i].ss = NIL;
    }
    let s = &d.ssets[ss];
    if s.flags & POSTSTATE != 0
        && s.lastseen != d.lastpost
        && (d.lastpost.is_none() || d.lastpost < s.lastseen)
    {
        d.lastpost = s.lastseen;
    }
    if s.flags & NOPROGRESS != 0
        && s.lastseen != d.lastnopr
        && (d.lastnopr.is_none() || d.lastnopr < s.lastseen)
    {
        d.lastnopr = s.lastseen;
    }
    Ok(ss)
}

/// `pickss`: the next state set to (re)use.
fn pickss(d: &mut Dfa, cp: usize, start: usize) -> R<usize> {
    if d.nssused < d.nssets {
        let i = d.nssused;
        d.nssused += 1;
        d.ssets.push(Sset {
            hash: 0,
            flags: 0,
            ins: NOARC,
            lastseen: None,
        });
        let (nc, w) = (d.ncolors, d.wordsper);
        d.states.resize((i + 1) * w, 0);
        d.outs.resize((i + 1) * nc, NIL);
        d.inchain.resize((i + 1) * nc, NOARC);
        return Ok(i);
    }
    let k = d.nssets * 2 / 3;
    let ancient = if cp.saturating_sub(start) > k {
        cp - k
    } else {
        start
    };
    let old =
        |s: &Sset| (s.lastseen.is_none() || s.lastseen < Some(ancient)) && s.flags & LOCKED == 0;
    for ss in (d.search..d.nssets).chain(0..d.search) {
        if old(&d.ssets[ss]) {
            d.search = ss + 1;
            return Ok(ss);
        }
    }
    Err(Error::Assert)
}
