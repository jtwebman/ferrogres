//! NFA representation and optimization; matches src/backend/regex/regc_nfa.c
//! (plus the arc/state parts of regguts.h).
//!
//! States and arcs live in per-NFA arenas (`Vec`s) addressed by index, with
//! LIFO free lists exactly like upstream's, so slot reuse, state numbers and
//! chain orders come out the same. Upstream's recursive traversals that can
//! go as deep as the NFA is long are explicit-stack loops here, with the
//! same visiting order; [`MAX_DEPTH`] stands in for `check_stack_depth`.

use crate::color::{ColorMap, PSEUDO};
use crate::{Error, R};

pub(crate) type Color = i16;
pub(crate) const COLORLESS: Color = -1;
pub(crate) const RAINBOW: Color = -2;
pub(crate) const WHITE: Color = 0;
pub(crate) const MAX_COLOR: Color = 32767;

pub(crate) const NIL: usize = usize::MAX;

// Arc types (also token types, see lex.rs).
pub(crate) const EMPTY: u8 = b'n';
pub(crate) const PLAIN: u8 = b'p';
pub(crate) const AHEAD: u8 = b'a';
pub(crate) const BEHIND: u8 = b'r';
pub(crate) const LACON: u8 = b'L';
pub(crate) const CANTMATCH: u8 = b'x';

// NFA / cNFA flags.
pub(crate) const HASLACONS: i32 = 0o1;
pub(crate) const MATCHALL: i32 = 0o2;
pub(crate) const HASCANTMATCH: i32 = 0o4;

pub(crate) const DUPMAX: i32 = 255;
pub(crate) const DUPINF: i32 = DUPMAX + 1;

pub(crate) const CNFA_NOPROGRESS: u8 = 0o1;

const FREESTATE: i32 = -1;

/// Recursion depth at which upstream's `check_stack_depth` would give up
/// with "regular expression is too complex".
// ponytail: a fixed depth, not a stack measurement; stock's limit depends
// on max_stack_depth (2MB) and C frame sizes. Tune if a test disagrees.
pub(crate) const MAX_DEPTH: usize = 26_124;
/// The same for `findconstraintloop`, whose C frame is bigger.
const MAX_CONSTRAINT_DEPTH: usize = 18_655;

// Compile-space accounting (REG_MAX_COMPILE_SPACE): sizes of upstream's
// structs on a 64-bit build, so ETOOBIG triggers at the same NFA size.
const STATE_SIZE: usize = 56;
const ARC_SIZE: usize = 72;
const BATCH_HDR: usize = 16;
const MAX_COMPILE_SPACE: usize = 500_000 * (STATE_SIZE + 4 * ARC_SIZE);

#[derive(Clone, Debug)]
pub(crate) struct State {
    pub no: i32,
    pub flag: u8,
    pub nins: i32,
    pub nouts: i32,
    pub ins: usize,
    pub outs: usize,
    pub tmp: usize,
    pub next: usize,
    pub prev: usize,
}

const BLANK_STATE: State = State {
    no: 0,
    flag: 0,
    nins: 0,
    nouts: 0,
    ins: NIL,
    outs: NIL,
    tmp: NIL,
    next: NIL,
    prev: NIL,
};

#[derive(Clone, Debug)]
pub(crate) struct Arc {
    /// 0 when free.
    pub typ: u8,
    pub co: Color,
    pub from: usize,
    pub to: usize,
    /// Also the free-list link.
    pub outchain: usize,
    pub outchain_rev: usize,
    pub inchain: usize,
    pub inchain_rev: usize,
    pub colorchain: usize,
    pub colorchain_rev: usize,
}

const BLANK_ARC: Arc = Arc {
    typ: 0,
    co: 0,
    from: NIL,
    to: NIL,
    outchain: NIL,
    outchain_rev: NIL,
    inchain: NIL,
    inchain_rev: NIL,
    colorchain: NIL,
    colorchain_rev: NIL,
};

/// A compacted NFA arc: color (or `ncolors + lacon number`) and target.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Carc {
    pub co: Color,
    to: u32,
}

impl Carc {
    #[inline]
    pub fn to(&self) -> usize {
        self.to as usize
    }
}

/// Compacted NFA (`struct cnfa`). Each state's out-arcs are
/// `arcs[states[s]..]`, terminated by a `COLORLESS` arc.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cnfa {
    pub nstates: usize,
    pub ncolors: usize,
    pub flags: i32,
    pub pre: usize,
    pub post: usize,
    pub bos: [Color; 2],
    pub eos: [Color; 2],
    pub stflags: Vec<u8>,
    pub states: Vec<usize>,
    pub arcs: Vec<Carc>,
    pub minmatchall: i32,
    pub maxmatchall: i32,
}

pub(crate) struct Nfa {
    pub s: Vec<State>,
    pub a: Vec<Arc>,
    pub pre: usize,
    pub init: usize,
    pub final_: usize,
    pub post: usize,
    pub nstates: i32,
    /// Head and tail of the live-state chain.
    pub states: usize,
    slast: usize,
    freestates: usize,
    freearcs: usize,
    pub bos: [Color; 2],
    pub eos: [Color; 2],
    pub flags: i32,
    pub minmatchall: i32,
    pub maxmatchall: i32,
    /// Primary NFA (`parent == NULL`): its colored arcs sit on color chains.
    main: bool,
    /// Color chain heads (`colordesc.arcs`), indexed by color.
    pub color_arcs: Vec<usize>,
    // Batch bookkeeping for the compile-space limit.
    sb_size: usize,
    sb_used: usize,
    ab_size: usize,
    ab_used: usize,
    space: usize,
    base_space: usize,
}

/// `COLORED(a)`: belongs on a color chain.
fn colored(a: &Arc) -> bool {
    a.co >= 0 && (a.typ == PLAIN || a.typ == AHEAD || a.typ == BEHIND)
}

pub(crate) fn isconstraintarc(a: &Arc) -> bool {
    matches!(a.typ, b'^' | b'$' | BEHIND | AHEAD | LACON)
}

// combine() results
const INCOMPATIBLE: u8 = 1;
const SATISFIED: u8 = 2;
const COMPATIBLE: u8 = 3;
const REPLACEARC: u8 = 4;

impl Nfa {
    /// `newnfa`. `main` is the primary NFA (no parent); `parent_space` is
    /// the compile space the parent already uses.
    pub fn new(main: bool, parent_space: usize) -> R<Nfa> {
        let mut n = Nfa {
            s: Vec::new(),
            a: Vec::new(),
            pre: NIL,
            init: NIL,
            final_: NIL,
            post: NIL,
            nstates: 0,
            states: NIL,
            slast: NIL,
            freestates: NIL,
            freearcs: NIL,
            bos: [COLORLESS; 2],
            eos: [COLORLESS; 2],
            flags: 0,
            minmatchall: -1,
            maxmatchall: -1,
            main,
            color_arcs: Vec::new(),
            sb_size: 0,
            sb_used: 0,
            ab_size: 0,
            ab_used: 0,
            space: 0,
            base_space: parent_space,
        };
        n.post = n.newfstate(b'@')?;
        n.pre = n.newfstate(b'>')?;
        n.init = n.newstate()?;
        n.final_ = n.newstate()?;
        let (pre, init, final_, post) = (n.pre, n.init, n.final_, n.post);
        n.newarc(PLAIN, RAINBOW, pre, init)?;
        n.newarc(b'^', 1, pre, init)?;
        n.newarc(b'^', 0, pre, init)?;
        n.newarc(PLAIN, RAINBOW, final_, post)?;
        n.newarc(b'$', 1, final_, post)?;
        n.newarc(b'$', 0, final_, post)?;
        Ok(n)
    }

    pub fn space_used(&self) -> usize {
        self.base_space + self.space
    }

    pub fn newstate(&mut self) -> R<usize> {
        let s = if self.freestates != NIL {
            let s = self.freestates;
            self.freestates = self.s[s].next;
            s
        } else {
            if self.sb_used < self.sb_size {
                self.sb_used += 1;
            } else {
                if self.space_used() >= MAX_COMPILE_SPACE {
                    return Err(Error::ETooBig);
                }
                let n = if self.sb_size == 0 {
                    32
                } else {
                    (self.sb_size * 2).min(1024)
                };
                self.space += BATCH_HDR + n * STATE_SIZE;
                self.sb_size = n;
                self.sb_used = 1;
            }
            self.s.push(BLANK_STATE);
            self.s.len() - 1
        };
        let slast = self.slast;
        let st = &mut self.s[s];
        st.no = self.nstates;
        self.nstates += 1;
        st.flag = 0;
        st.nins = 0;
        st.ins = NIL;
        st.nouts = 0;
        st.outs = NIL;
        st.tmp = NIL;
        st.next = NIL;
        st.prev = slast;
        if self.states == NIL {
            self.states = s;
        }
        if slast != NIL {
            self.s[slast].next = s;
        }
        self.slast = s;
        Ok(s)
    }

    pub fn newfstate(&mut self, flag: u8) -> R<usize> {
        let s = self.newstate()?;
        self.s[s].flag = flag;
        Ok(s)
    }

    /// Delete a state's arcs and free it.
    pub fn dropstate(&mut self, s: usize) {
        while self.s[s].ins != NIL {
            self.freearc(self.s[s].ins);
        }
        while self.s[s].outs != NIL {
            self.freearc(self.s[s].outs);
        }
        self.freestate(s);
    }

    /// Free a state that has no arcs.
    pub fn freestate(&mut self, s: usize) {
        debug_assert!(self.s[s].nins == 0 && self.s[s].nouts == 0);
        let (next, prev) = (self.s[s].next, self.s[s].prev);
        self.s[s].no = FREESTATE;
        self.s[s].flag = 0;
        if next != NIL {
            self.s[next].prev = prev;
        } else {
            self.slast = prev;
        }
        if prev != NIL {
            self.s[prev].next = next;
        } else {
            self.states = next;
        }
        self.s[s].prev = NIL;
        self.s[s].next = self.freestates;
        self.freestates = s;
    }

    /// Add an arc unless an identical one exists.
    pub fn newarc(&mut self, t: u8, co: Color, from: usize, to: usize) -> R<()> {
        if self.s[from].nouts <= self.s[to].nins {
            let mut a = self.s[from].outs;
            while a != NIL {
                let x = &self.a[a];
                if x.to == to && x.co == co && x.typ == t {
                    return Ok(());
                }
                a = x.outchain;
            }
        } else {
            let mut a = self.s[to].ins;
            while a != NIL {
                let x = &self.a[a];
                if x.from == from && x.co == co && x.typ == t {
                    return Ok(());
                }
                a = x.inchain;
            }
        }
        self.createarc(t, co, from, to)
    }

    /// Add an arc known not to duplicate an existing one.
    fn createarc(&mut self, t: u8, co: Color, from: usize, to: usize) -> R<()> {
        let a = self.allocarc()?;
        let (to_ins, from_outs) = (self.s[to].ins, self.s[from].outs);
        let x = &mut self.a[a];
        x.typ = t;
        x.co = co;
        x.to = to;
        x.from = from;
        x.inchain = to_ins;
        x.inchain_rev = NIL;
        x.outchain = from_outs;
        x.outchain_rev = NIL;
        if to_ins != NIL {
            self.a[to_ins].inchain_rev = a;
        }
        self.s[to].ins = a;
        if from_outs != NIL {
            self.a[from_outs].outchain_rev = a;
        }
        self.s[from].outs = a;
        self.s[from].nouts += 1;
        self.s[to].nins += 1;
        if self.main && colored(&self.a[a]) {
            self.colorchain(a);
        }
        Ok(())
    }

    fn allocarc(&mut self) -> R<usize> {
        if self.freearcs != NIL {
            let a = self.freearcs;
            self.freearcs = self.a[a].outchain;
            return Ok(a);
        }
        if self.ab_used < self.ab_size {
            self.ab_used += 1;
        } else {
            if self.space_used() >= MAX_COMPILE_SPACE {
                return Err(Error::ETooBig);
            }
            let n = if self.ab_size == 0 {
                64
            } else {
                (self.ab_size * 2).min(1024)
            };
            self.space += BATCH_HDR + n * ARC_SIZE;
            self.ab_size = n;
            self.ab_used = 1;
        }
        self.a.push(BLANK_ARC);
        Ok(self.a.len() - 1)
    }

    pub fn freearc(&mut self, victim: usize) {
        debug_assert!(self.a[victim].typ != 0);
        if self.main && colored(&self.a[victim]) {
            self.uncolorchain(victim);
        }
        let Arc {
            from,
            to,
            outchain,
            outchain_rev,
            inchain,
            inchain_rev,
            ..
        } = self.a[victim];
        if outchain_rev == NIL {
            self.s[from].outs = outchain;
        } else {
            self.a[outchain_rev].outchain = outchain;
        }
        if outchain != NIL {
            self.a[outchain].outchain_rev = outchain_rev;
        }
        self.s[from].nouts -= 1;
        if inchain_rev == NIL {
            self.s[to].ins = inchain;
        } else {
            self.a[inchain_rev].inchain = inchain;
        }
        if inchain != NIL {
            self.a[inchain].inchain_rev = inchain_rev;
        }
        self.s[to].nins -= 1;
        let freearcs = self.freearcs;
        let x = &mut self.a[victim];
        x.typ = 0;
        x.from = NIL;
        x.to = NIL;
        x.inchain = NIL;
        x.inchain_rev = NIL;
        x.outchain = freearcs;
        x.outchain_rev = NIL;
        self.freearcs = victim;
    }

    /// `colorchain` (regc_color.c): put an arc on its color's chain.
    pub fn colorchain(&mut self, a: usize) {
        let co = self.a[a].co as usize;
        if self.color_arcs.len() <= co {
            self.color_arcs.resize(co + 1, NIL);
        }
        let head = self.color_arcs[co];
        if head != NIL {
            self.a[head].colorchain_rev = a;
        }
        self.a[a].colorchain = head;
        self.a[a].colorchain_rev = NIL;
        self.color_arcs[co] = a;
    }

    /// `uncolorchain` (regc_color.c).
    pub fn uncolorchain(&mut self, a: usize) {
        let co = self.a[a].co as usize;
        let aa = self.a[a].colorchain_rev;
        let next = self.a[a].colorchain;
        if aa == NIL {
            self.color_arcs[co] = next;
        } else {
            self.a[aa].colorchain = next;
        }
        if next != NIL {
            self.a[next].colorchain_rev = aa;
        }
        self.a[a].colorchain = NIL;
        self.a[a].colorchain_rev = NIL;
    }

    fn changearcsource(&mut self, a: usize, newfrom: usize) {
        let Arc {
            from: oldfrom,
            outchain,
            outchain_rev,
            ..
        } = self.a[a];
        if outchain_rev == NIL {
            self.s[oldfrom].outs = outchain;
        } else {
            self.a[outchain_rev].outchain = outchain;
        }
        if outchain != NIL {
            self.a[outchain].outchain_rev = outchain_rev;
        }
        self.s[oldfrom].nouts -= 1;
        let head = self.s[newfrom].outs;
        self.a[a].from = newfrom;
        self.a[a].outchain = head;
        self.a[a].outchain_rev = NIL;
        if head != NIL {
            self.a[head].outchain_rev = a;
        }
        self.s[newfrom].outs = a;
        self.s[newfrom].nouts += 1;
    }

    fn changearctarget(&mut self, a: usize, newto: usize) {
        let Arc {
            to: oldto,
            inchain,
            inchain_rev,
            ..
        } = self.a[a];
        if inchain_rev == NIL {
            self.s[oldto].ins = inchain;
        } else {
            self.a[inchain_rev].inchain = inchain;
        }
        if inchain != NIL {
            self.a[inchain].inchain_rev = inchain_rev;
        }
        self.s[oldto].nins -= 1;
        let head = self.s[newto].ins;
        self.a[a].to = newto;
        self.a[a].inchain = head;
        self.a[a].inchain_rev = NIL;
        if head != NIL {
            self.a[head].inchain_rev = a;
        }
        self.s[newto].ins = a;
        self.s[newto].nins += 1;
    }

    fn hasnonemptyout(&self, s: usize) -> bool {
        let mut a = self.s[s].outs;
        while a != NIL {
            if self.a[a].typ != EMPTY {
                return true;
            }
            a = self.a[a].outchain;
        }
        false
    }

    pub fn findarc(&self, s: usize, typ: u8, co: Color) -> usize {
        let mut a = self.s[s].outs;
        while a != NIL {
            if self.a[a].typ == typ && self.a[a].co == co {
                return a;
            }
            a = self.a[a].outchain;
        }
        NIL
    }

    /// `cparc`: copy arc `oa`'s type and color onto a new arc.
    pub fn cparc(&mut self, oa: usize, from: usize, to: usize) -> R<()> {
        let (t, co) = (self.a[oa].typ, self.a[oa].co);
        self.newarc(t, co, from, to)
    }

    fn sortins_cmp(&self, x: usize, y: usize) -> std::cmp::Ordering {
        let (a, b) = (&self.a[x], &self.a[y]);
        (self.s[a.from].no, a.co, a.typ).cmp(&(self.s[b.from].no, b.co, b.typ))
    }

    fn sortouts_cmp(&self, x: usize, y: usize) -> std::cmp::Ordering {
        let (a, b) = (&self.a[x], &self.a[y]);
        (self.s[a.to].no, a.co, a.typ).cmp(&(self.s[b.to].no, b.co, b.typ))
    }

    fn sortins(&mut self, s: usize) {
        if self.s[s].nins <= 1 {
            return;
        }
        let mut v = Vec::with_capacity(self.s[s].nins as usize);
        let mut a = self.s[s].ins;
        while a != NIL {
            v.push(a);
            a = self.a[a].inchain;
        }
        v.sort_by(|&x, &y| self.sortins_cmp(x, y));
        self.s[s].ins = v[0];
        for (i, &a) in v.iter().enumerate() {
            self.a[a].inchain_rev = if i == 0 { NIL } else { v[i - 1] };
            self.a[a].inchain = v.get(i + 1).copied().unwrap_or(NIL);
        }
    }

    fn sortouts(&mut self, s: usize) {
        if self.s[s].nouts <= 1 {
            return;
        }
        let mut v = Vec::with_capacity(self.s[s].nouts as usize);
        let mut a = self.s[s].outs;
        while a != NIL {
            v.push(a);
            a = self.a[a].outchain;
        }
        v.sort_by(|&x, &y| self.sortouts_cmp(x, y));
        self.s[s].outs = v[0];
        for (i, &a) in v.iter().enumerate() {
            self.a[a].outchain_rev = if i == 0 { NIL } else { v[i - 1] };
            self.a[a].outchain = v.get(i + 1).copied().unwrap_or(NIL);
        }
    }

    /// `moveins`: move all in-arcs of `old` to `new`.
    pub fn moveins(&mut self, old: usize, new: usize) -> R<()> {
        debug_assert!(old != new);
        if self.s[new].nins == 0 {
            while self.s[old].ins != NIL {
                let a = self.s[old].ins;
                let (t, co, from) = (self.a[a].typ, self.a[a].co, self.a[a].from);
                self.createarc(t, co, from, new)?;
                self.freearc(a);
            }
        } else if !bulk_arc_op_use_sort(self.s[old].nins, self.s[new].nins) {
            while self.s[old].ins != NIL {
                let a = self.s[old].ins;
                let from = self.a[a].from;
                self.cparc(a, from, new)?;
                self.freearc(a);
            }
        } else {
            self.sortins(old);
            self.sortins(new);
            let (mut oa, mut na) = (self.s[old].ins, self.s[new].ins);
            while oa != NIL && na != NIL {
                let a = oa;
                match self.sortins_cmp(oa, na) {
                    std::cmp::Ordering::Less => {
                        oa = self.a[oa].inchain;
                        self.changearctarget(a, new);
                    }
                    std::cmp::Ordering::Equal => {
                        oa = self.a[oa].inchain;
                        na = self.a[na].inchain;
                        self.freearc(a);
                    }
                    std::cmp::Ordering::Greater => na = self.a[na].inchain,
                }
            }
            while oa != NIL {
                let a = oa;
                oa = self.a[oa].inchain;
                self.changearctarget(a, new);
            }
        }
        Ok(())
    }

    /// `copyins`; only ever called with a brand-new target.
    pub fn copyins(&mut self, old: usize, new: usize) -> R<()> {
        debug_assert!(self.s[new].nins == 0);
        let mut a = self.s[old].ins;
        while a != NIL {
            let (t, co, from) = (self.a[a].typ, self.a[a].co, self.a[a].from);
            self.createarc(t, co, from, new)?;
            a = self.a[a].inchain;
        }
        Ok(())
    }

    /// `mergeins`: merge arcs (not necessarily unique) into `s`'s in-arcs.
    fn mergeins(&mut self, s: usize, arcs: &mut Vec<usize>) -> R<()> {
        if arcs.is_empty() {
            return Ok(());
        }
        self.sortins(s);
        arcs.sort_by(|&x, &y| self.sortins_cmp(x, y));
        arcs.dedup_by(|x, y| self.sortins_cmp(*y, *x).is_eq());
        let mut i = 0;
        let mut na = self.s[s].ins;
        while i < arcs.len() && na != NIL {
            let a = arcs[i];
            match self.sortins_cmp(a, na) {
                std::cmp::Ordering::Less => {
                    let (t, co, from) = (self.a[a].typ, self.a[a].co, self.a[a].from);
                    self.createarc(t, co, from, s)?;
                    i += 1;
                }
                std::cmp::Ordering::Equal => {
                    i += 1;
                    na = self.a[na].inchain;
                }
                std::cmp::Ordering::Greater => na = self.a[na].inchain,
            }
        }
        for &a in &arcs[i..] {
            let (t, co, from) = (self.a[a].typ, self.a[a].co, self.a[a].from);
            self.createarc(t, co, from, s)?;
        }
        Ok(())
    }

    /// `moveouts`: move all out-arcs of `old` to `new`.
    pub fn moveouts(&mut self, old: usize, new: usize) -> R<()> {
        debug_assert!(old != new);
        if self.s[new].nouts == 0 {
            while self.s[old].outs != NIL {
                let a = self.s[old].outs;
                let (t, co, to) = (self.a[a].typ, self.a[a].co, self.a[a].to);
                self.createarc(t, co, new, to)?;
                self.freearc(a);
            }
        } else if !bulk_arc_op_use_sort(self.s[old].nouts, self.s[new].nouts) {
            while self.s[old].outs != NIL {
                let a = self.s[old].outs;
                let to = self.a[a].to;
                self.cparc(a, new, to)?;
                self.freearc(a);
            }
        } else {
            self.sortouts(old);
            self.sortouts(new);
            let (mut oa, mut na) = (self.s[old].outs, self.s[new].outs);
            while oa != NIL && na != NIL {
                let a = oa;
                match self.sortouts_cmp(oa, na) {
                    std::cmp::Ordering::Less => {
                        oa = self.a[oa].outchain;
                        self.changearcsource(a, new);
                    }
                    std::cmp::Ordering::Equal => {
                        oa = self.a[oa].outchain;
                        na = self.a[na].outchain;
                        self.freearc(a);
                    }
                    std::cmp::Ordering::Greater => na = self.a[na].outchain,
                }
            }
            while oa != NIL {
                let a = oa;
                oa = self.a[oa].outchain;
                self.changearcsource(a, new);
            }
        }
        Ok(())
    }

    /// `copyouts`; only ever called with a brand-new target.
    pub fn copyouts(&mut self, old: usize, new: usize) -> R<()> {
        debug_assert!(self.s[new].nouts == 0);
        let mut a = self.s[old].outs;
        while a != NIL {
            let (t, co, to) = (self.a[a].typ, self.a[a].co, self.a[a].to);
            self.createarc(t, co, new, to)?;
            a = self.a[a].outchain;
        }
        Ok(())
    }

    /// `cloneouts`: copy `old`'s PLAIN out-arcs onto `from`→`to` as `typ`.
    pub fn cloneouts(&mut self, old: usize, from: usize, to: usize, typ: u8) -> R<()> {
        let mut a = self.s[old].outs;
        while a != NIL {
            let co = self.a[a].co;
            self.newarc(typ, co, from, to)?;
            a = self.a[a].outchain;
        }
        Ok(())
    }

    /// `delsub`: delete the sub-NFA from `lp` to `rp` (exclusive).
    pub fn delsub(&mut self, lp: usize, rp: usize) -> R<()> {
        self.s[rp].tmp = rp;
        self.deltraverse(lp)?;
        self.s[rp].tmp = NIL;
        self.s[lp].tmp = NIL;
        Ok(())
    }

    /// `deltraverse`: destroy all out-arcs of `s0` and, recursively, of
    /// everything reachable that becomes unreachable.
    fn deltraverse(&mut self, s0: usize) -> R<()> {
        // frame: (state, arc whose target we are visiting)
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let enter = |n: &mut Nfa, stack: &mut Vec<(usize, usize)>, s: usize| -> R<()> {
            if stack.len() >= MAX_DEPTH {
                return Err(Error::ETooBig);
            }
            if n.s[s].nouts == 0 || n.s[s].tmp != NIL {
                return Ok(());
            }
            n.s[s].tmp = s;
            stack.push((s, NIL));
            Ok(())
        };
        enter(self, &mut stack, s0)?;
        while let Some(&(s, a)) = stack.last() {
            if a != NIL {
                let to = self.a[a].to;
                self.freearc(a);
                if self.s[to].nins == 0 && self.s[to].tmp == NIL {
                    self.freestate(to);
                }
            }
            let next = self.s[s].outs;
            if next == NIL {
                self.s[s].tmp = NIL;
                stack.pop();
                continue;
            }
            stack.last_mut().unwrap().1 = next;
            let to = self.a[next].to;
            enter(self, &mut stack, to)?;
        }
        Ok(())
    }

    /// `dupnfa`: duplicate the sub-NFA from `start` to `stop` as a new
    /// sub-NFA from `from` to `to`, within this NFA.
    pub fn dupnfa(&mut self, start: usize, stop: usize, from: usize, to: usize) -> R<()> {
        if start == stop {
            return self.newarc(EMPTY, 0, from, to);
        }
        self.s[stop].tmp = to;
        let r = self.duptraverse(start, from);
        self.s[stop].tmp = NIL;
        r?;
        self.cleartraverse(start)
    }

    fn duptraverse(&mut self, s0: usize, stmp0: usize) -> R<()> {
        // frame: (state, current out-arc or NIL before the first)
        let mut stack: Vec<(usize, usize, bool)> = Vec::new();
        if self.s[s0].tmp != NIL {
            return Ok(());
        }
        self.s[s0].tmp = if stmp0 == NIL {
            self.newstate()?
        } else {
            stmp0
        };
        stack.push((s0, NIL, false));
        while let Some(&(s, a, started)) = stack.last() {
            let next = if !started {
                self.s[s].outs
            } else {
                let (from, to) = (self.s[s].tmp, self.s[self.a[a].to].tmp);
                self.cparc(a, from, to)?;
                self.a[a].outchain
            };
            if next == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = (s, next, true);
            let to = self.a[next].to;
            if self.s[to].tmp == NIL {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[to].tmp = self.newstate()?;
                stack.push((to, NIL, false));
            }
        }
        Ok(())
    }

    /// `dupnfa` across NFAs (nfanode): copy `self`'s sub-NFA from `start`
    /// to `stop` into `dst` between `from` and `to`.
    pub fn dup_into(
        &mut self,
        dst: &mut Nfa,
        start: usize,
        stop: usize,
        from: usize,
        to: usize,
    ) -> R<()> {
        if start == stop {
            return dst.newarc(EMPTY, 0, from, to);
        }
        self.s[stop].tmp = to;
        let r = self.duptraverse_into(dst, start, from);
        self.s[stop].tmp = NIL;
        r?;
        self.cleartraverse(start)
    }

    fn duptraverse_into(&mut self, dst: &mut Nfa, s0: usize, stmp0: usize) -> R<()> {
        let mut stack: Vec<(usize, usize, bool)> = Vec::new();
        if self.s[s0].tmp != NIL {
            return Ok(());
        }
        self.s[s0].tmp = if stmp0 == NIL { dst.newstate()? } else { stmp0 };
        stack.push((s0, NIL, false));
        while let Some(&(s, a, started)) = stack.last() {
            let next = if !started {
                self.s[s].outs
            } else {
                let (from, to) = (self.s[s].tmp, self.s[self.a[a].to].tmp);
                dst.newarc(self.a[a].typ, self.a[a].co, from, to)?;
                self.a[a].outchain
            };
            if next == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = (s, next, true);
            let to = self.a[next].to;
            if self.s[to].tmp == NIL {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[to].tmp = dst.newstate()?;
                stack.push((to, NIL, false));
            }
        }
        Ok(())
    }

    /// `removeconstraints`: replace constraint arcs in the sub-NFA from
    /// `start` to `stop` with EMPTY arcs.
    pub fn removeconstraints(&mut self, start: usize, stop: usize) -> R<()> {
        if start == stop {
            return Ok(());
        }
        self.s[stop].tmp = stop;
        let r = self.removetraverse(start);
        self.s[stop].tmp = NIL;
        r?;
        self.cleartraverse(start)
    }

    fn removetraverse(&mut self, s0: usize) -> R<()> {
        let mut stack: Vec<(usize, usize, bool)> = Vec::new();
        if self.s[s0].tmp != NIL {
            return Ok(());
        }
        self.s[s0].tmp = s0;
        stack.push((s0, NIL, false));
        while let Some(&(s, a, started)) = stack.last() {
            let next = if !started {
                self.s[s].outs
            } else {
                let oa = self.a[a].outchain;
                match self.a[a].typ {
                    PLAIN | EMPTY | CANTMATCH => {}
                    AHEAD | BEHIND | b'^' | b'$' | LACON => {
                        let to = self.a[a].to;
                        self.newarc(EMPTY, 0, s, to)?;
                        self.freearc(a);
                    }
                    _ => return Err(Error::Assert),
                }
                oa
            };
            if next == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = (s, next, true);
            let to = self.a[next].to;
            if self.s[to].tmp == NIL {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[to].tmp = to;
                stack.push((to, NIL, false));
            }
        }
        Ok(())
    }

    /// `cleartraverse`: reset the tmp fields set by a traversal from `s0`.
    pub fn cleartraverse(&mut self, s0: usize) -> R<()> {
        let mut stack: Vec<usize> = Vec::new();
        if self.s[s0].tmp == NIL {
            return Ok(());
        }
        self.s[s0].tmp = NIL;
        stack.push(self.s[s0].outs);
        while let Some(&a) = stack.last() {
            if a == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = self.a[a].outchain;
            let to = self.a[a].to;
            if self.s[to].tmp != NIL {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[to].tmp = NIL;
                stack.push(self.s[to].outs);
            }
        }
        Ok(())
    }

    /// `single_color_transition`: does going from `s1` to `s2` take exactly
    /// one PLAIN arc (of a set of colors)? Returns the state owning those
    /// arcs, or NIL.
    pub fn single_color_transition(&self, mut s1: usize, mut s2: usize) -> usize {
        if self.s[s1].nouts == 1 && self.a[self.s[s1].outs].typ == EMPTY {
            s1 = self.a[self.s[s1].outs].to;
        }
        if self.s[s2].nins == 1 && self.a[self.s[s2].ins].typ == EMPTY {
            s2 = self.a[self.s[s2].ins].from;
        }
        if s1 == s2 || self.s[s1].outs == NIL {
            return NIL;
        }
        let mut a = self.s[s1].outs;
        while a != NIL {
            if self.a[a].typ != PLAIN || self.a[a].to != s2 {
                return NIL;
            }
            a = self.a[a].outchain;
        }
        s1
    }

    /// `specialcolors`: pseudocolors for BOS, BOL, EOS, EOL; a sub-NFA
    /// shares its parent's (`parent` = parent's bos and eos).
    pub fn specialcolors(
        &mut self,
        cm: &mut ColorMap,
        parent: Option<([Color; 2], [Color; 2])>,
    ) -> R<()> {
        match parent {
            None => {
                self.bos[0] = cm.pseudocolor()?;
                self.bos[1] = cm.pseudocolor()?;
                self.eos[0] = cm.pseudocolor()?;
                self.eos[1] = cm.pseudocolor()?;
            }
            Some((bos, eos)) => {
                self.bos = bos;
                self.eos = eos;
            }
        }
        Ok(())
    }

    /// `optimize`: reduce the NFA to PLAIN and LACON arcs; returns the
    /// `re_info` bits from `analyze`.
    pub fn optimize(&mut self, cm: &ColorMap) -> R<i64> {
        if self.flags & HASCANTMATCH != 0 {
            self.removecantmatch();
            self.flags &= !HASCANTMATCH;
        }
        self.cleanup()?;
        self.fixempties()?;
        self.fixconstraintloops()?;
        self.pullback(cm)?;
        self.pushfwd(cm)?;
        self.cleanup()?;
        Ok(self.analyze(cm))
    }

    fn pullback(&mut self, cm: &ColorMap) -> R<()> {
        loop {
            let mut progress = false;
            let mut s = self.states;
            while s != NIL {
                let nexts = self.s[s].next;
                let mut intermediates = NIL;
                let mut a = self.s[s].outs;
                while a != NIL {
                    let nexta = self.a[a].outchain;
                    let t = self.a[a].typ;
                    if (t == b'^' || t == BEHIND) && self.pull(cm, a, &mut intermediates)? {
                        progress = true;
                    }
                    a = nexta;
                }
                while intermediates != NIL {
                    let ns = self.s[intermediates].tmp;
                    self.s[intermediates].tmp = NIL;
                    intermediates = ns;
                }
                if (self.s[s].nins == 0 || self.s[s].nouts == 0) && self.s[s].flag == 0 {
                    self.dropstate(s);
                }
                s = nexts;
            }
            if !progress {
                break;
            }
        }
        // ^ constraints pulled back to the pre state become BOS/BOL arcs.
        let mut a = self.s[self.pre].outs;
        while a != NIL {
            let nexta = self.a[a].outchain;
            if self.a[a].typ == b'^' {
                let (co, from, to) = (self.a[a].co, self.a[a].from, self.a[a].to);
                self.newarc(PLAIN, self.bos[co as usize], from, to)?;
                self.freearc(a);
            }
            a = nexta;
        }
        Ok(())
    }

    /// `pull`: pull a back constraint backward past its source state.
    fn pull(&mut self, cm: &ColorMap, mut con: usize, intermediates: &mut usize) -> R<bool> {
        let mut from = self.a[con].from;
        let to = self.a[con].to;
        if self.s[from].flag != 0 {
            return Ok(false);
        }
        if self.s[from].nins == 0 {
            self.freearc(con);
            return Ok(true);
        }
        if self.s[from].nouts > 1 {
            let s = self.newstate()?;
            self.copyins(from, s)?;
            self.cparc(con, s, to)?;
            self.freearc(con);
            from = s;
            con = self.s[from].outs;
        }
        let mut a = self.s[from].ins;
        while a != NIL {
            let nexta = self.a[a].inchain;
            match self.combine(cm, con, a) {
                INCOMPATIBLE => self.freearc(a),
                SATISFIED => {}
                COMPATIBLE => {
                    let afrom = self.a[a].from;
                    let mut s = *intermediates;
                    while s != NIL {
                        let st = &self.s[s];
                        if self.a[st.ins].from == afrom && self.a[st.outs].to == to {
                            break;
                        }
                        s = st.tmp;
                    }
                    if s == NIL {
                        s = self.newstate()?;
                        self.s[s].tmp = *intermediates;
                        *intermediates = s;
                    }
                    self.cparc(con, afrom, s)?;
                    self.cparc(a, s, to)?;
                    self.freearc(a);
                }
                REPLACEARC => {
                    let (t, afrom, co) = (self.a[a].typ, self.a[a].from, self.a[con].co);
                    self.newarc(t, co, afrom, to)?;
                    self.freearc(a);
                }
                _ => return Err(Error::Assert),
            }
            a = nexta;
        }
        self.moveins(from, to)?;
        self.freearc(con);
        Ok(true)
    }

    fn pushfwd(&mut self, cm: &ColorMap) -> R<()> {
        loop {
            let mut progress = false;
            let mut s = self.states;
            while s != NIL {
                let nexts = self.s[s].next;
                let mut intermediates = NIL;
                let mut a = self.s[s].ins;
                while a != NIL {
                    let nexta = self.a[a].inchain;
                    let t = self.a[a].typ;
                    if (t == b'$' || t == AHEAD) && self.push(cm, a, &mut intermediates)? {
                        progress = true;
                    }
                    a = nexta;
                }
                while intermediates != NIL {
                    let ns = self.s[intermediates].tmp;
                    self.s[intermediates].tmp = NIL;
                    intermediates = ns;
                }
                if (self.s[s].nins == 0 || self.s[s].nouts == 0) && self.s[s].flag == 0 {
                    self.dropstate(s);
                }
                s = nexts;
            }
            if !progress {
                break;
            }
        }
        let mut a = self.s[self.post].ins;
        while a != NIL {
            let nexta = self.a[a].inchain;
            if self.a[a].typ == b'$' {
                let (co, from, to) = (self.a[a].co, self.a[a].from, self.a[a].to);
                self.newarc(PLAIN, self.eos[co as usize], from, to)?;
                self.freearc(a);
            }
            a = nexta;
        }
        Ok(())
    }

    /// `push`: push a forward constraint forward past its target state.
    fn push(&mut self, cm: &ColorMap, mut con: usize, intermediates: &mut usize) -> R<bool> {
        let from = self.a[con].from;
        let mut to = self.a[con].to;
        if self.s[to].flag != 0 {
            return Ok(false);
        }
        if self.s[to].nouts == 0 {
            self.freearc(con);
            return Ok(true);
        }
        if self.s[to].nins > 1 {
            let s = self.newstate()?;
            self.copyouts(to, s)?;
            self.cparc(con, from, s)?;
            self.freearc(con);
            to = s;
            con = self.s[to].ins;
        }
        let mut a = self.s[to].outs;
        while a != NIL {
            let nexta = self.a[a].outchain;
            match self.combine(cm, con, a) {
                INCOMPATIBLE => self.freearc(a),
                SATISFIED => {}
                COMPATIBLE => {
                    let ato = self.a[a].to;
                    let mut s = *intermediates;
                    while s != NIL {
                        let st = &self.s[s];
                        if self.a[st.ins].from == from && self.a[st.outs].to == ato {
                            break;
                        }
                        s = st.tmp;
                    }
                    if s == NIL {
                        s = self.newstate()?;
                        self.s[s].tmp = *intermediates;
                        *intermediates = s;
                    }
                    self.cparc(con, s, ato)?;
                    self.cparc(a, from, s)?;
                    self.freearc(a);
                }
                REPLACEARC => {
                    let (t, ato, co) = (self.a[a].typ, self.a[a].to, self.a[con].co);
                    self.newarc(t, co, from, ato)?;
                    self.freearc(a);
                }
                _ => return Err(Error::Assert),
            }
            a = nexta;
        }
        self.moveouts(to, from)?;
        self.freearc(con);
        Ok(true)
    }

    /// `combine`: what happens when constraint `con` lands on arc `a`.
    fn combine(&self, cm: &ColorMap, con: usize, a: usize) -> u8 {
        let (c, x) = (&self.a[con], &self.a[a]);
        let pseudo = |co: Color| cm.cd[co as usize].flags & PSEUDO != 0;
        match (c.typ, x.typ) {
            (b'^' | b'$', PLAIN) => INCOMPATIBLE,
            (AHEAD, PLAIN) | (BEHIND, PLAIN) | (AHEAD, AHEAD) | (BEHIND, BEHIND) => {
                if c.co == x.co {
                    return SATISFIED;
                }
                if c.co == RAINBOW {
                    if !pseudo(x.co) {
                        return SATISFIED;
                    }
                } else if x.co == RAINBOW {
                    if pseudo(c.co) {
                        return INCOMPATIBLE;
                    }
                    return REPLACEARC;
                }
                INCOMPATIBLE
            }
            (b'^', b'^') | (b'$', b'$') => {
                if c.co == x.co {
                    SATISFIED
                } else {
                    INCOMPATIBLE
                }
            }
            (b'^', BEHIND) | (BEHIND, b'^') | (b'$', AHEAD) | (AHEAD, b'$') => INCOMPATIBLE,
            (b'^', b'$')
            | (b'^', AHEAD)
            | (BEHIND, b'$')
            | (BEHIND, AHEAD)
            | (b'$', b'^')
            | (b'$', BEHIND)
            | (AHEAD, b'^')
            | (AHEAD, BEHIND)
            | (b'^', LACON)
            | (BEHIND, LACON)
            | (b'$', LACON)
            | (AHEAD, LACON) => COMPATIBLE,
            _ => INCOMPATIBLE,
        }
    }

    /// `fixempties`: get rid of EMPTY arcs.
    fn fixempties(&mut self) -> R<()> {
        // States whose sole out-arc is an EMPTY are aliases of the target.
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            if self.s[s].flag == 0 && self.s[s].nouts == 1 {
                let a = self.s[s].outs;
                if self.a[a].typ == EMPTY {
                    let to = self.a[a].to;
                    if s != to {
                        self.moveins(s, to)?;
                    }
                    self.dropstate(s);
                }
            }
            s = nexts;
        }
        // Likewise states with a single EMPTY in-arc.
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            if self.s[s].flag == 0 && self.s[s].nins == 1 {
                let a = self.s[s].ins;
                if self.a[a].typ == EMPTY {
                    let from = self.a[a].from;
                    if s != from {
                        self.moveouts(s, from)?;
                    }
                    self.dropstate(s);
                }
            }
            s = nexts;
        }

        // Remember each state's first original in-arc.
        let mut inarcsorig = vec![NIL; self.nstates as usize];
        let mut s = self.states;
        while s != NIL {
            inarcsorig[self.s[s].no as usize] = self.s[s].ins;
            s = self.s[s].next;
        }
        let mut arcarray: Vec<usize> = Vec::new();
        let mut s = self.states;
        while s != NIL {
            if self.s[s].flag != 0 || self.hasnonemptyout(s) {
                arcarray.clear();
                let mut s2 = self.emptyreachable(s, &inarcsorig)?;
                while s2 != s {
                    let mut a = inarcsorig[self.s[s2].no as usize];
                    while a != NIL {
                        if self.a[a].typ != EMPTY {
                            arcarray.push(a);
                        }
                        a = self.a[a].inchain;
                    }
                    let nexts = self.s[s2].tmp;
                    self.s[s2].tmp = NIL;
                    s2 = nexts;
                }
                self.s[s].tmp = NIL;
                let prevnins = self.s[s].nins;
                self.mergeins(s, &mut arcarray)?;
                let mut nskip = self.s[s].nins - prevnins;
                let mut a = self.s[s].ins;
                while nskip > 0 {
                    a = self.a[a].inchain;
                    nskip -= 1;
                }
                inarcsorig[self.s[s].no as usize] = a;
            }
            s = self.s[s].next;
        }

        // Drop the EMPTY arcs.
        let mut s = self.states;
        while s != NIL {
            let mut a = self.s[s].outs;
            while a != NIL {
                let nexta = self.a[a].outchain;
                if self.a[a].typ == EMPTY {
                    self.freearc(a);
                }
                a = nexta;
            }
            s = self.s[s].next;
        }
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            if (self.s[s].nins == 0 || self.s[s].nouts == 0) && self.s[s].flag == 0 {
                self.dropstate(s);
            }
            s = nexts;
        }
        Ok(())
    }

    /// `emptyreachable`: find all states that reach `s0` by EMPTY arcs.
    /// Returns the last one found; tmp fields link back to `s0`.
    fn emptyreachable(&mut self, s0: usize, inarcsorig: &[usize]) -> R<usize> {
        let mut lastfound = s0;
        self.s[s0].tmp = s0;
        let mut stack = vec![inarcsorig[self.s[s0].no as usize]];
        while let Some(&a0) = stack.last() {
            let mut a = a0;
            while a != NIL && !(self.a[a].typ == EMPTY && self.s[self.a[a].from].tmp == NIL) {
                a = self.a[a].inchain;
            }
            if a == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = self.a[a].inchain;
            if stack.len() >= MAX_DEPTH {
                return Err(Error::ETooBig);
            }
            let from = self.a[a].from;
            self.s[from].tmp = lastfound;
            lastfound = from;
            stack.push(inarcsorig[self.s[from].no as usize]);
        }
        Ok(lastfound)
    }

    fn hasconstraintout(&self, s: usize) -> bool {
        let mut a = self.s[s].outs;
        while a != NIL {
            if isconstraintarc(&self.a[a]) {
                return true;
            }
            a = self.a[a].outchain;
        }
        false
    }

    /// `fixconstraintloops`: remove loops made only of constraint arcs.
    fn fixconstraintloops(&mut self) -> R<()> {
        let mut hasconstraints = false;
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            let mut a = self.s[s].outs;
            while a != NIL {
                let nexta = self.a[a].outchain;
                if isconstraintarc(&self.a[a]) {
                    if self.a[a].to == s {
                        self.freearc(a);
                    } else {
                        hasconstraints = true;
                    }
                }
                a = nexta;
            }
            if self.s[s].nouts == 0 && self.s[s].flag == 0 {
                self.dropstate(s);
            }
            s = nexts;
        }
        if !hasconstraints {
            return Ok(());
        }
        'restart: loop {
            let mut s = self.states;
            while s != NIL {
                if self.findconstraintloop(s)? {
                    continue 'restart;
                }
                s = self.s[s].next;
            }
            break;
        }
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            self.s[s].tmp = NIL;
            if (self.s[s].nins == 0 || self.s[s].nouts == 0) && self.s[s].flag == 0 {
                self.dropstate(s);
            }
            s = nexts;
        }
        Ok(())
    }

    /// `findconstraintloop`: find (and break) a constraint-arc loop
    /// reachable from `s0`. tmp == self marks states known loop-free.
    fn findconstraintloop(&mut self, s0: usize) -> R<bool> {
        // Upstream recurses with s->tmp = next state on the path.
        let mut stack: Vec<(usize, usize)> = Vec::new();
        let tmp = self.s[s0].tmp;
        if tmp != NIL {
            if tmp == s0 {
                return Ok(false);
            }
            self.breakconstraintloop(s0)?;
            return Ok(true);
        }
        stack.push((s0, self.s[s0].outs));
        while let Some(&(s, mut a)) = stack.last() {
            while a != NIL && !isconstraintarc(&self.a[a]) {
                a = self.a[a].outchain;
            }
            if a == NIL {
                self.s[s].tmp = s;
                stack.pop();
                continue;
            }
            stack.last_mut().unwrap().1 = self.a[a].outchain;
            let sto = self.a[a].to;
            self.s[s].tmp = sto;
            if stack.len() >= MAX_CONSTRAINT_DEPTH {
                return Err(Error::ETooBig);
            }
            let t = self.s[sto].tmp;
            if t != NIL {
                if t == sto {
                    continue;
                }
                self.breakconstraintloop(sto)?;
                return Ok(true);
            }
            stack.push((sto, self.s[sto].outs));
        }
        Ok(false)
    }

    /// `breakconstraintloop`: break the loop through `sinitial` (members
    /// linked by tmp).
    fn breakconstraintloop(&mut self, sinitial: usize) -> R<()> {
        let mut refarc = NIL;
        let mut s = sinitial;
        loop {
            let nexts = self.s[s].tmp;
            if refarc == NIL {
                let mut narcs = 0;
                let mut a = self.s[s].outs;
                while a != NIL {
                    if self.a[a].to == nexts && isconstraintarc(&self.a[a]) {
                        refarc = a;
                        narcs += 1;
                    }
                    a = self.a[a].outchain;
                }
                if narcs > 1 {
                    refarc = NIL;
                }
            }
            s = nexts;
            if s == sinitial {
                break;
            }
        }
        let (shead, stail) = if refarc != NIL {
            (self.a[refarc].from, self.a[refarc].to)
        } else {
            (sinitial, self.s[sinitial].tmp)
        };
        let mut s = self.states;
        while s != NIL {
            self.s[s].tmp = NIL;
            s = self.s[s].next;
        }
        let mut sclone = self.newstate()?;
        let nstates = self.nstates as usize;
        self.clonesuccessorstates(stail, sclone, shead, refarc, None, None, nstates, 0)?;
        if self.s[sclone].nouts == 0 {
            self.freestate(sclone);
            sclone = NIL;
        }
        let mut a = self.s[shead].outs;
        while a != NIL {
            let nexta = self.a[a].outchain;
            if self.a[a].to == stail && isconstraintarc(&self.a[a]) {
                if sclone != NIL {
                    self.cparc(a, shead, sclone)?;
                }
                self.freearc(a);
            }
            a = nexta;
        }
        Ok(())
    }

    /// `clonesuccessorstates`: build a tree of clone states for the
    /// constraint-arc successors of `ssource` (see upstream's long comment).
    #[allow(clippy::too_many_arguments)]
    fn clonesuccessorstates(
        &mut self,
        ssource: usize,
        sclone: usize,
        spredecessor: usize,
        refarc: usize,
        curdonemap: Option<&mut Vec<bool>>,
        outerdonemap: Option<&[bool]>,
        nstates: usize,
        depth: usize,
    ) -> R<()> {
        if depth >= MAX_DEPTH / 8 {
            return Err(Error::ETooBig);
        }
        let mut own;
        let outermost = curdonemap.is_none();
        let donemap: &mut Vec<bool> = match curdonemap {
            Some(d) => d,
            None => {
                own = match outerdonemap {
                    Some(o) => o.to_vec(),
                    None => {
                        let mut d = vec![false; nstates];
                        d[self.s[spredecessor].no as usize] = true;
                        d
                    }
                };
                &mut own
            }
        };
        donemap[self.s[ssource].no as usize] = true;

        let mut a = self.s[ssource].outs;
        while a != NIL {
            let sto = self.a[a].to;
            if isconstraintarc(&self.a[a]) && self.hasconstraintout(sto) {
                if donemap[self.s[sto].no as usize] {
                    a = self.a[a].outchain;
                    continue;
                }
                let mut prevclone = NIL;
                let mut a2 = self.s[sclone].outs;
                while a2 != NIL {
                    if self.s[self.a[a2].to].tmp == sto {
                        prevclone = self.a[a2].to;
                        break;
                    }
                    a2 = self.a[a2].outchain;
                }
                let (at, aco) = (self.a[a].typ, self.a[a].co);
                let mut canmerge = false;
                if refarc != NIL && at == self.a[refarc].typ && aco == self.a[refarc].co {
                    canmerge = true;
                } else {
                    let mut s = sclone;
                    while self.s[s].ins != NIL {
                        let ins = self.s[s].ins;
                        if self.s[s].nins == 1 && at == self.a[ins].typ && aco == self.a[ins].co {
                            canmerge = true;
                            break;
                        }
                        s = self.a[ins].from;
                    }
                }
                if canmerge {
                    if prevclone != NIL {
                        self.dropstate(prevclone);
                    }
                    self.clonesuccessorstates(
                        sto,
                        sclone,
                        spredecessor,
                        refarc,
                        Some(donemap),
                        outerdonemap,
                        nstates,
                        depth + 1,
                    )?;
                } else if prevclone != NIL {
                    self.cparc(a, sclone, prevclone)?;
                } else {
                    let stoclone = self.newstate()?;
                    self.s[stoclone].tmp = sto;
                    self.cparc(a, sclone, stoclone)?;
                }
            } else {
                self.cparc(a, sclone, sto)?;
            }
            a = self.a[a].outchain;
        }

        if outermost {
            let mut a = self.s[sclone].outs;
            while a != NIL {
                let stoclone = self.a[a].to;
                let sto = self.s[stoclone].tmp;
                if sto != NIL {
                    self.s[stoclone].tmp = NIL;
                    self.clonesuccessorstates(
                        sto,
                        stoclone,
                        spredecessor,
                        refarc,
                        None,
                        Some(donemap),
                        nstates,
                        depth + 1,
                    )?;
                }
                a = self.a[a].outchain;
            }
        }
        Ok(())
    }

    fn removecantmatch(&mut self) {
        let mut s = self.states;
        while s != NIL {
            let mut a = self.s[s].outs;
            while a != NIL {
                let nexta = self.a[a].outchain;
                if self.a[a].typ == CANTMATCH {
                    self.freearc(a);
                }
                a = nexta;
            }
            s = self.s[s].next;
        }
    }

    /// `cleanup`: drop unreachable and dead-end states, renumber.
    fn cleanup(&mut self) -> R<()> {
        let (pre, post) = (self.pre, self.post);
        self.markreachable(pre, NIL, pre)?;
        self.markcanreach(post, pre, post)?;
        let mut s = self.states;
        while s != NIL {
            let nexts = self.s[s].next;
            if self.s[s].tmp != post && self.s[s].flag == 0 {
                self.dropstate(s);
            }
            s = nexts;
        }
        self.cleartraverse(pre)?;
        let mut n = 0;
        let mut s = self.states;
        while s != NIL {
            self.s[s].no = n;
            n += 1;
            s = self.s[s].next;
        }
        self.nstates = n;
        Ok(())
    }

    fn markreachable(&mut self, s0: usize, okay: usize, mark: usize) -> R<()> {
        if self.s[s0].tmp != okay {
            return Ok(());
        }
        self.s[s0].tmp = mark;
        let mut stack = vec![self.s[s0].outs];
        while let Some(&a) = stack.last() {
            if a == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = self.a[a].outchain;
            let to = self.a[a].to;
            if self.s[to].tmp == okay {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[to].tmp = mark;
                stack.push(self.s[to].outs);
            }
        }
        Ok(())
    }

    fn markcanreach(&mut self, s0: usize, okay: usize, mark: usize) -> R<()> {
        if self.s[s0].tmp != okay {
            return Ok(());
        }
        self.s[s0].tmp = mark;
        let mut stack = vec![self.s[s0].ins];
        while let Some(&a) = stack.last() {
            if a == NIL {
                stack.pop();
                continue;
            }
            *stack.last_mut().unwrap() = self.a[a].inchain;
            let from = self.a[a].from;
            if self.s[from].tmp == okay {
                if stack.len() >= MAX_DEPTH {
                    return Err(Error::ETooBig);
                }
                self.s[from].tmp = mark;
                stack.push(self.s[from].ins);
            }
        }
        Ok(())
    }

    /// `analyze`: `REG_UIMPOSSIBLE` / `REG_UEMPTYMATCH`, and MATCHALL.
    fn analyze(&mut self, cm: &ColorMap) -> i64 {
        if self.s[self.pre].outs == NIL {
            return crate::REG_UIMPOSSIBLE;
        }
        self.checkmatchall(cm);
        let mut a = self.s[self.pre].outs;
        while a != NIL {
            let mut aa = self.s[self.a[a].to].outs;
            while aa != NIL {
                if self.a[aa].to == self.post {
                    return crate::REG_UEMPTYMATCH;
                }
                aa = self.a[aa].outchain;
            }
            a = self.a[a].outchain;
        }
        0
    }

    /// `checkmatchall`: is the NFA just a string-length test?
    fn checkmatchall(&mut self, cm: &ColorMap) {
        if self.nstates > DUPINF * 2 {
            return;
        }
        let mut s = self.states;
        while s != NIL {
            let mut a = self.s[s].outs;
            while a != NIL {
                let x = &self.a[a];
                if x.typ != PLAIN {
                    return;
                }
                if x.co != RAINBOW {
                    if cm.cd[x.co as usize].flags & PSEUDO != 0 {
                        let ok_bos = s == self.pre && (x.co == self.bos[0] || x.co == self.bos[1]);
                        let ok_eos =
                            x.to == self.post && (x.co == self.eos[0] || x.co == self.eos[1]);
                        if !ok_bos && !ok_eos {
                            return;
                        }
                    } else {
                        return;
                    }
                }
                a = x.outchain;
            }
            s = self.s[s].next;
        }
        let (pre, post) = (self.pre, self.post);
        if !self.check_colors_match(pre, true, RAINBOW, self.bos[0])
            || !self.check_colors_match(pre, true, RAINBOW, self.bos[1])
            || !self.check_colors_match(post, false, RAINBOW, self.eos[0])
            || !self.check_colors_match(post, false, RAINBOW, self.eos[1])
        {
            return;
        }
        let mut haspaths: Vec<Option<Vec<bool>>> = vec![None; self.nstates as usize];
        if self.checkmatchall_recurse(pre, &mut haspaths, 0) {
            let haspath = haspaths[self.s[pre].no as usize].as_ref().unwrap();
            let inf = (DUPINF + 1) as usize;
            let mut minmatch = 0;
            while minmatch <= inf && !haspath[minmatch] {
                minmatch += 1;
            }
            let mut maxmatch = minmatch;
            while maxmatch < inf && haspath[maxmatch + 1] {
                maxmatch += 1;
            }
            if !haspath[(maxmatch + 1).min(inf + 1)..=inf]
                .iter()
                .any(|&b| b)
            {
                self.minmatchall = minmatch as i32 - 1;
                self.maxmatchall = maxmatch as i32 - 1;
                self.flags |= MATCHALL;
            }
        }
    }

    fn checkmatchall_recurse(
        &mut self,
        s: usize,
        haspaths: &mut [Option<Vec<bool>>],
        depth: usize,
    ) -> bool {
        if depth >= MAX_DEPTH / 8 {
            return false;
        }
        let inf = DUPINF as usize;
        let mut result = false;
        let mut foundloop = false;
        let mut haspath = vec![false; inf + 2];
        self.s[s].tmp = s;
        let mut a = self.s[s].outs;
        while a != NIL {
            let (co, to) = (self.a[a].co, self.a[a].to);
            a = self.a[a].outchain;
            if co != RAINBOW {
                continue;
            }
            if to == self.post {
                result = true;
                haspath[0] = true;
            } else if to == s {
                foundloop = true;
            } else if self.s[to].tmp != NIL {
                result = false;
                break;
            } else {
                let tno = self.s[to].no as usize;
                if haspaths[tno].is_none() {
                    result = self.checkmatchall_recurse(to, haspaths, depth + 1);
                    if !result {
                        break;
                    }
                } else {
                    result = true;
                }
                let next = haspaths[tno].as_ref().unwrap();
                if next[inf] != next[inf + 1] {
                    result = false;
                    break;
                }
                for i in 0..inf {
                    haspath[i + 1] |= next[i];
                }
                haspath[inf + 1] |= next[inf + 1];
            }
        }
        if result && foundloop {
            let mut i = 0;
            while i <= inf && !haspath[i] {
                i += 1;
            }
            for h in haspath.iter_mut().skip(i + 1) {
                *h = true;
            }
        }
        haspaths[self.s[s].no as usize] = Some(haspath);
        self.s[s].tmp = NIL;
        result
    }

    /// `check_out_colors_match` (`outs`) / `check_in_colors_match`.
    fn check_colors_match(&mut self, s: usize, outs: bool, co1: Color, co2: Color) -> bool {
        let mut list = Vec::new();
        let mut a = if outs { self.s[s].outs } else { self.s[s].ins };
        while a != NIL {
            let other = if outs { self.a[a].to } else { self.a[a].from };
            list.push((self.a[a].co, other));
            a = if outs {
                self.a[a].outchain
            } else {
                self.a[a].inchain
            };
        }
        let mut result = true;
        for &(co, t) in &list {
            if co == co1 {
                self.s[t].tmp = t;
            }
        }
        for &(co, t) in &list {
            if co == co2 {
                if self.s[t].tmp != NIL {
                    self.s[t].tmp = NIL;
                } else {
                    result = false;
                }
            }
        }
        for &(co, t) in &list {
            if co == co1 && self.s[t].tmp != NIL {
                result = false;
                self.s[t].tmp = NIL;
            }
        }
        result
    }

    /// `compact`: build the compacted NFA.
    pub fn compact(&self, cm: &ColorMap) -> R<Cnfa> {
        let mut nstates = 0;
        let mut narcs = 0;
        let mut s = self.states;
        while s != NIL {
            nstates += 1;
            narcs += self.s[s].nouts as usize + 1;
            s = self.s[s].next;
        }
        let ncolors = cm.maxcolor() as usize + 1;
        let mut c = Cnfa {
            nstates,
            ncolors,
            flags: self.flags,
            pre: self.s[self.pre].no as usize,
            post: self.s[self.post].no as usize,
            bos: self.bos,
            eos: self.eos,
            stflags: vec![0; nstates],
            states: vec![0; nstates],
            arcs: Vec::with_capacity(narcs),
            minmatchall: self.minmatchall,
            maxmatchall: self.maxmatchall,
        };
        let mut s = self.states;
        while s != NIL {
            let no = self.s[s].no as usize;
            c.states[no] = c.arcs.len();
            let first = c.arcs.len();
            let mut a = self.s[s].outs;
            while a != NIL {
                let x = &self.a[a];
                match x.typ {
                    PLAIN => c.arcs.push(Carc {
                        co: x.co,
                        to: self.s[x.to].no as u32,
                    }),
                    LACON => {
                        if x.co as i32 > MAX_COLOR as i32 - ncolors as i32 {
                            return Err(Error::EColors);
                        }
                        c.arcs.push(Carc {
                            co: (ncolors + x.co as usize) as Color,
                            to: self.s[x.to].no as u32,
                        });
                        c.flags |= HASLACONS;
                    }
                    _ => return Err(Error::Assert),
                }
                a = x.outchain;
            }
            c.arcs[first..].sort_by_key(|a| (a.co, a.to));
            c.arcs.push(Carc {
                co: COLORLESS,
                to: 0,
            });
            s = self.s[s].next;
        }
        let mut a = self.s[self.pre].outs;
        while a != NIL {
            c.stflags[self.s[self.a[a].to].no as usize] = CNFA_NOPROGRESS;
            a = self.a[a].outchain;
        }
        c.stflags[c.pre] = CNFA_NOPROGRESS;
        Ok(c)
    }
}

/// `BULK_ARC_OP_USE_SORT`.
fn bulk_arc_op_use_sort(nsrc: i32, ndst: i32) -> bool {
    if nsrc < 4 {
        false
    } else {
        nsrc > 32 || ndst > 32
    }
}
