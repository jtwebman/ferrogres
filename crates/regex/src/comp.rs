//! Parser and compiler driver; matches src/backend/regex/regcomp.c.

use crate::color::{self, ColorMap};
use crate::lex::*;
use crate::locale::{self, CC_WORD, NUM_CCLASSES};
use crate::nfa::*;
use crate::*;

// subre flags
pub(crate) const LONGER: u8 = 0o1;
pub(crate) const SHORTER: u8 = 0o2;
pub(crate) const MIXED: u8 = 0o4;
pub(crate) const CAP: u8 = 0o10;
pub(crate) const BACKR: u8 = 0o20;
pub(crate) const BRUSE: u8 = 0o40;
const UPPROP: u8 = MIXED | CAP | BACKR;

fn up(f: u8) -> u8 {
    let f = f as u32;
    ((f & UPPROP as u32) | ((f << 2) & (f << 1) & MIXED as u32)) as u8
}
fn messy(f: u8) -> u8 {
    f & (MIXED | CAP | BACKR)
}
fn pref(f: u8) -> u8 {
    f & (LONGER | SHORTER)
}
fn pref2(f1: u8, f2: u8) -> u8 {
    if pref(f1) != 0 { pref(f1) } else { pref(f2) }
}
fn combine(f1: u8, f2: u8) -> u8 {
    up(f1 | f2) | pref2(f1, f2)
}

pub(crate) fn latype_is_ahead(la: u8) -> bool {
    la & 0o2 != 0
}
pub(crate) fn latype_is_pos(la: u8) -> bool {
    la & 0o1 != 0
}

/// A node of the subexpression tree (`struct subre`). `op` is `=` (plain
/// DFA), `b` (backreference), `(` (capture wrapper), `.` (concatenation
/// of two children), `|` (alternation) or `*` (iteration).
#[derive(Clone, Debug)]
pub(crate) struct Subre {
    pub op: u8,
    pub flags: u8,
    pub latype: u8,
    pub id: usize,
    pub capno: usize,
    pub backno: usize,
    pub min: i32,
    pub max: i32,
    pub child: usize,
    pub sibling: usize,
    pub begin: usize,
    pub end: usize,
    pub cnfa: Cnfa,
}

/// Parse recursion deeper than this is "too complex" (upstream: stack
/// depth check in `subre`). In stock, NFA traversal depth
/// (`nfa::MAX_DEPTH`) runs out first for every shape we measured, so this
/// only guards our own stack (see `on_big_stack`).
const MAX_PARSE_DEPTH: usize = 20_000;

/// Subexpression tree depth above which matching runs on a big stack.
const DEEP_TREE: usize = 32;

/// Compile-time state (`struct vars`).
pub(crate) struct Compiler<'a> {
    cancel: Option<CancelFn<'a>>,
    pub pat: &'a [Chr],
    pub now: usize,
    pub stop: usize,
    pub cflags: i32,
    pub ct: locale::Ctype,
    pub info: i64,
    pub lasttype: u8,
    pub nexttype: u8,
    pub nextvalue: Chr,
    pub lexcon: u8,
    pub nsubexp: usize,
    subs: Vec<usize>,
    nfa: Nfa,
    cm: ColorMap,
    nlcolor: Color,
    wordchrs: usize,
    tree: Vec<Subre>,
    lacons: Vec<Subre>,
    depth: usize,
}

/// `pg_regcomp`.
pub(crate) fn compile(
    pattern: &[Chr],
    flags: i32,
    ct: locale::Ctype,
    cancel: Option<CancelFn>,
) -> R<Regex> {
    if flags & REG_QUOTE != 0 && flags & (REG_ADVANCED | REG_EXPANDED | REG_NEWLINE) != 0 {
        return Err(Error::InvArg);
    }
    if flags & REG_EXTENDED == 0 && flags & REG_ADVF != 0 {
        return Err(Error::InvArg);
    }
    let mut v = Compiler {
        cancel,
        pat: pattern,
        now: 0,
        stop: pattern.len(),
        cflags: flags,
        ct,
        info: 0,
        lasttype: 0,
        nexttype: 0,
        nextvalue: 0,
        lexcon: 0,
        nsubexp: 0,
        subs: vec![NIL; 10],
        nfa: Nfa::new(true, 0)?,
        cm: ColorMap::new(ct),
        nlcolor: COLORLESS,
        wordchrs: NIL,
        tree: Vec::new(),
        lacons: Vec::new(),
        depth: 0,
    };
    let lexed = v.lexstart();
    if v.cflags & (REG_NLSTOP | REG_NLANCH) != 0 {
        v.nlcolor = v.cm.subcolor(b'\n' as Chr)?;
        color::okcolors(&mut v.nfa, &mut v.cm)?;
    }
    lexed?;
    let (init, final_) = (v.nfa.init, v.nfa.final_);
    let root = v.parse(EOS, PLAIN, init, final_)?;
    v.nfa.specialcolors(&mut v.cm, None)?;
    if v.cflags & REG_NOSUB != 0 {
        v.removecaptures(root);
    }
    let ntree = v.numst(root, 1);
    v.info |= v.nfatree(root)?;
    for i in 1..v.lacons.len() {
        let ahead = latype_is_ahead(v.lacons[i].latype);
        let (begin, end) = (v.lacons[i].begin, v.lacons[i].end);
        let (cnfa, _) = v.nfanode(begin, end, !ahead)?;
        v.lacons[i].cnfa = cnfa;
    }
    if v.tree[root].flags & SHORTER != 0 {
        v.note(REG_USHORTEST);
    }
    v.nfa.optimize(&v.cm)?;
    makesearch(&mut v.nfa)?;
    let search = v.nfa.compact(&v.cm)?;
    let deep = v.treedepth(root) > DEEP_TREE || v.lacons.len() > DEEP_TREE;
    Ok(Regex {
        nsub: v.nsubexp,
        info: v.info,
        cflags: v.cflags,
        ct,
        tree: v.tree,
        root,
        search,
        ntree,
        cm: v.cm,
        lacons: v.lacons,
        deep,
    })
}

/// `makesearch`: turn an optimized NFA into a search NFA (implicit
/// leading `.*?`).
fn makesearch(nfa: &mut Nfa) -> R<()> {
    let pre = nfa.pre;
    let mut a = nfa.s[pre].outs;
    while a != NIL {
        let co = nfa.a[a].co;
        if co != nfa.bos[0] && co != nfa.bos[1] {
            break;
        }
        a = nfa.a[a].outchain;
    }
    if a != NIL {
        nfa.newarc(PLAIN, RAINBOW, pre, pre)?;
        let (b0, b1) = (nfa.bos[0], nfa.bos[1]);
        nfa.newarc(PLAIN, b0, pre, pre)?;
        nfa.newarc(PLAIN, b1, pre, pre)?;
        if nfa.flags & MATCHALL != 0 {
            nfa.maxmatchall = DUPINF;
        }
    }
    // States reachable from pre that are also reachable from elsewhere get
    // split into progress and no-progress versions.
    let mut slist = NIL;
    let mut a = nfa.s[pre].outs;
    while a != NIL {
        let s = nfa.a[a].to;
        let mut b = nfa.s[s].ins;
        while b != NIL && nfa.a[b].from == pre {
            b = nfa.a[b].inchain;
        }
        if b != NIL && nfa.s[s].tmp == NIL {
            nfa.s[s].tmp = if slist != NIL { slist } else { s };
            slist = s;
        }
        a = nfa.a[a].outchain;
    }
    let mut s = slist;
    while s != NIL {
        let s2 = nfa.newstate()?;
        nfa.copyouts(s, s2)?;
        let mut a = nfa.s[s].ins;
        while a != NIL {
            let b = nfa.a[a].inchain;
            let from = nfa.a[a].from;
            if from != pre {
                nfa.cparc(a, from, s2)?;
                nfa.freearc(a);
            }
            a = b;
        }
        let t = nfa.s[s].tmp;
        nfa.s[s].tmp = NIL;
        s = if t != s { t } else { NIL };
    }
    Ok(())
}

impl Compiler<'_> {
    fn see(&self, t: u8) -> bool {
        self.nexttype == t
    }
    /// `EAT`: if the next token is `t`, swallow it.
    fn eat(&mut self, t: u8) -> R<bool> {
        if self.see(t) {
            self.next()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    fn emptyarc(&mut self, x: usize, y: usize) -> R<()> {
        self.nfa.newarc(EMPTY, 0, x, y)
    }
    fn newstate(&mut self) -> R<usize> {
        self.nfa.newstate()
    }

    /// `subre`: allocate a tree node.
    fn subre(&mut self, op: u8, flags: u8, begin: usize, end: usize) -> R<usize> {
        if self.depth > MAX_PARSE_DEPTH {
            return Err(Error::ETooBig);
        }
        self.tree.push(Subre {
            op,
            flags,
            latype: u8::MAX,
            id: 0,
            capno: 0,
            backno: 0,
            min: 1,
            max: 1,
            child: NIL,
            sibling: NIL,
            begin,
            end,
            cnfa: Cnfa::default(),
        });
        Ok(self.tree.len() - 1)
    }

    /// `moresubs`.
    fn moresubs(&mut self, wanted: usize) {
        let n = wanted * 3 / 2 + 1;
        self.subs.resize(n, NIL);
    }

    /// `parse`: branches separated by `|`.
    fn parse(&mut self, stopper: u8, typ: u8, init: usize, final_: usize) -> R<usize> {
        self.depth += 1;
        let r = self.parse_inner(stopper, typ, init, final_);
        self.depth -= 1;
        r
    }

    fn parse_inner(&mut self, stopper: u8, typ: u8, init: usize, final_: usize) -> R<usize> {
        let mut branches = self.subre(b'|', LONGER, init, final_)?;
        let mut lastbranch = NIL;
        loop {
            let left = self.newstate()?;
            let right = self.newstate()?;
            self.emptyarc(init, left)?;
            self.emptyarc(right, final_)?;
            let branch = self.parsebranch(stopper, typ, left, right, false)?;
            if lastbranch != NIL {
                self.tree[lastbranch].sibling = branch;
            } else {
                self.tree[branches].child = branch;
            }
            let f = self.tree[branches].flags | self.tree[branch].flags;
            self.tree[branches].flags |= up(f);
            lastbranch = branch;
            if !self.eat(b'|')? {
                break;
            }
        }
        if !self.see(stopper) {
            return Err(Error::EParen);
        }
        if lastbranch == self.tree[branches].child {
            branches = lastbranch;
        } else if messy(self.tree[branches].flags) == 0 {
            self.tree[branches].child = NIL;
            self.tree[branches].op = b'=';
        }
        Ok(branches)
    }

    /// `parsebranch`: one branch, mostly concatenation.
    fn parsebranch(
        &mut self,
        stopper: u8,
        typ: u8,
        left: usize,
        right: usize,
        partial: bool,
    ) -> R<usize> {
        self.depth += 1;
        let r = self.parsebranch_inner(stopper, typ, left, right, partial);
        self.depth -= 1;
        r
    }

    /// `INTERRUPT`: fail once the caller's cancel check is set.
    fn interrupt(&self) -> R<()> {
        match self.cancel {
            Some(c) if c() => Err(Error::Canceled),
            _ => Ok(()),
        }
    }

    fn parsebranch_inner(
        &mut self,
        stopper: u8,
        typ: u8,
        left: usize,
        right: usize,
        partial: bool,
    ) -> R<usize> {
        let mut lp = left;
        let mut seencontent = false;
        let mut t = self.subre(b'=', 0, left, right)?;
        while !self.see(b'|') && !self.see(stopper) && !self.see(EOS) {
            if seencontent {
                lp = self.newstate()?;
                self.nfa.moveins(right, lp)?;
            }
            seencontent = true;
            self.interrupt()?;
            t = self.parseqatom(stopper, typ, lp, right, t)?;
        }
        if !seencontent {
            if !partial {
                self.note(REG_UUNSPEC);
            }
            self.emptyarc(left, right)?;
        }
        Ok(t)
    }

    /// `parseqatom`: one quantified atom or constraint; may parse the rest
    /// of the branch too.
    fn parseqatom(
        &mut self,
        stopper: u8,
        typ: u8,
        lp: usize,
        rp: usize,
        mut top: usize,
    ) -> R<usize> {
        let mut atom = NIL;
        let mut subno = 0;
        let mut atomtype = self.nexttype;
        match atomtype {
            b'^' => {
                self.nfa.newarc(b'^', 1, lp, rp)?;
                if self.cflags & REG_NLANCH != 0 {
                    self.nfa.newarc(BEHIND, self.nlcolor, lp, rp)?;
                }
                self.next()?;
                return Ok(top);
            }
            b'$' => {
                self.nfa.newarc(b'$', 1, lp, rp)?;
                if self.cflags & REG_NLANCH != 0 {
                    self.nfa.newarc(AHEAD, self.nlcolor, lp, rp)?;
                }
                self.next()?;
                return Ok(top);
            }
            SBEGIN => {
                self.nfa.newarc(b'^', 1, lp, rp)?;
                self.nfa.newarc(b'^', 0, lp, rp)?;
                self.next()?;
                return Ok(top);
            }
            SEND => {
                self.nfa.newarc(b'$', 1, lp, rp)?;
                self.nfa.newarc(b'$', 0, lp, rp)?;
                self.next()?;
                return Ok(top);
            }
            b'<' => {
                self.wordchrs()?;
                let s = self.newstate()?;
                self.nonword(BEHIND, lp, s)?;
                self.word(AHEAD, s, rp)?;
                self.next()?;
                return Ok(top);
            }
            b'>' => {
                self.wordchrs()?;
                let s = self.newstate()?;
                self.word(BEHIND, lp, s)?;
                self.nonword(AHEAD, s, rp)?;
                self.next()?;
                return Ok(top);
            }
            WBDRY => {
                self.wordchrs()?;
                let s = self.newstate()?;
                self.nonword(BEHIND, lp, s)?;
                self.word(AHEAD, s, rp)?;
                let s = self.newstate()?;
                self.word(BEHIND, lp, s)?;
                self.nonword(AHEAD, s, rp)?;
                self.next()?;
                return Ok(top);
            }
            NWBDRY => {
                self.wordchrs()?;
                let s = self.newstate()?;
                self.word(BEHIND, lp, s)?;
                self.word(AHEAD, s, rp)?;
                let s = self.newstate()?;
                self.nonword(BEHIND, lp, s)?;
                self.nonword(AHEAD, s, rp)?;
                self.next()?;
                return Ok(top);
            }
            LACON => {
                let latype = self.nextvalue as u8;
                self.next()?;
                let s = self.newstate()?;
                let s2 = self.newstate()?;
                self.parse(b')', LACON, s, s2)?;
                self.next()?;
                self.processlacon(s, s2, latype, lp, rp)?;
                return Ok(top);
            }
            b'*' | b'+' | b'?' | b'{' => return Err(Error::BadRpt),
            b')' | PLAIN => {
                if atomtype == b')' {
                    if self.cflags & REG_ADVANCED != REG_EXTENDED {
                        return Err(Error::EParen);
                    }
                    self.note(REG_UPBOTCH);
                }
                self.onechr(self.nextvalue, lp, rp)?;
                color::okcolors(&mut self.nfa, &mut self.cm)?;
                self.next()?;
            }
            b'[' => {
                if self.nextvalue == 1 {
                    self.bracket(lp, rp)?;
                } else {
                    self.cbracket(lp, rp)?;
                }
                self.next()?;
            }
            CCLASSS => {
                self.charclass(self.nextvalue as usize, lp, rp)?;
                color::okcolors(&mut self.nfa, &mut self.cm)?;
                self.next()?;
            }
            CCLASSC => {
                self.charclasscomplement(self.nextvalue as usize, lp, rp)?;
                self.next()?;
            }
            b'.' => {
                let but = if self.cflags & REG_NLSTOP != 0 {
                    self.nlcolor
                } else {
                    COLORLESS
                };
                color::rainbow(&mut self.nfa, &self.cm, PLAIN, but, lp, rp)?;
                self.next()?;
            }
            b'(' => {
                let cap = typ != LACON && self.nextvalue != 0;
                if cap {
                    self.nsubexp += 1;
                    subno = self.nsubexp;
                    if subno >= self.subs.len() {
                        self.moresubs(subno);
                    }
                } else {
                    atomtype = PLAIN;
                }
                self.next()?;
                let s = self.newstate()?;
                let s2 = self.newstate()?;
                self.emptyarc(lp, s)?;
                self.emptyarc(s2, rp)?;
                atom = self.parse(b')', typ, s, s2)?;
                self.next()?;
                if cap {
                    if self.tree[atom].capno == 0 {
                        self.tree[atom].flags |= CAP;
                        self.tree[atom].capno = subno;
                    } else {
                        let f = self.tree[atom].flags | CAP;
                        let t = self.subre(b'(', f, s, s2)?;
                        self.tree[t].capno = subno;
                        self.tree[t].child = atom;
                        atom = t;
                    }
                    self.subs[subno] = atom;
                }
            }
            BACKREF => {
                if typ == LACON {
                    return Err(Error::ESubreg);
                }
                subno = self.nextvalue as usize;
                if subno >= self.subs.len() || self.subs[subno] == NIL {
                    return Err(Error::ESubreg);
                }
                atom = self.subre(b'b', BACKR, lp, rp)?;
                self.tree[atom].backno = subno;
                let target = self.subs[subno];
                self.tree[target].flags |= BRUSE;
                self.emptyarc(lp, rp)?;
                self.next()?;
            }
            _ => return Err(Error::Assert),
        }

        // ...and an atom may be followed by a quantifier.
        let (m, n, qprefer);
        match self.nexttype {
            b'*' | b'+' | b'?' => {
                (m, n) = match self.nexttype {
                    b'*' => (0, DUPINF),
                    b'+' => (1, DUPINF),
                    _ => (0, 1),
                };
                qprefer = if self.nextvalue != 0 { LONGER } else { SHORTER };
                self.next()?;
            }
            b'{' => {
                self.next()?;
                m = self.scannum()?;
                if self.eat(b',')? {
                    n = if self.see(DIGIT) {
                        self.scannum()?
                    } else {
                        DUPINF
                    };
                    if m > n {
                        return Err(Error::BadBr);
                    }
                    qprefer = if self.nextvalue != 0 { LONGER } else { SHORTER };
                } else {
                    n = m;
                    qprefer = 0;
                }
                if !self.see(b'}') {
                    return Err(Error::BadBr);
                }
                self.next()?;
            }
            _ => {
                (m, n) = (1, 1);
                qprefer = 0;
            }
        }

        // {0} or {0,0} cancels everything.
        if m == 0 && n == 0 {
            if atom != NIL && self.tree[atom].flags & CAP != 0 {
                let (b, e) = (self.tree[atom].begin, self.tree[atom].end);
                self.nfa.delsub(lp, b)?;
                self.nfa.delsub(e, rp)?;
            } else {
                self.nfa.delsub(lp, rp)?;
            }
            self.emptyarc(lp, rp)?;
            return Ok(top);
        }

        // If not a messy case, avoid the hard part.
        let f = self.tree[top].flags
            | qprefer
            | if atom != NIL {
                self.tree[atom].flags
            } else {
                0
            };
        if atomtype != b'(' && atomtype != BACKREF && messy(up(f)) == 0 {
            if !(m == 1 && n == 1) {
                self.repeat(lp, rp, m, n)?;
            }
            self.tree[top].flags = f;
            return Ok(top);
        }

        // Hard part: capturing parens, backref, greediness clash, or an atom
        // with substructure containing one of those.
        if atom == NIL {
            atom = self.subre(b'=', 0, lp, rp)?;
        }
        if self.tree[atom].begin == lp || self.tree[atom].end == rp {
            let s = self.newstate()?;
            let s2 = self.newstate()?;
            self.nfa.moveouts(lp, s)?;
            self.nfa.moveins(rp, s2)?;
            self.tree[atom].begin = s;
            self.tree[atom].end = s2;
        } else {
            let (b, e) = (self.tree[atom].begin, self.tree[atom].end);
            self.nfa.delsub(lp, b)?;
            self.nfa.delsub(e, rp)?;
        }

        // [lp] ---> [s] ---prefix/iterator---> [s2] ---rest---> [rp]
        let s = self.newstate()?;
        self.emptyarc(lp, s)?;
        let t = self.subre(b'.', combine(qprefer, self.tree[atom].flags), lp, rp)?;
        self.tree[t].child = atom;
        // atomp: where the pointer to atom lives (t.child).
        let tb = self.tree[top].begin;
        let tf = self.tree[top].flags;
        let c = self.subre(b'=', tf, tb, lp)?;
        self.tree[top].child = c;
        self.tree[top].op = b'.';
        self.tree[c].sibling = t;

        if atomtype == BACKREF {
            let (ab, ae) = (self.tree[atom].begin, self.tree[atom].end);
            self.nfa.delsub(ab, ae)?;
            let target = self.subs[subno];
            let (sb, se) = (self.tree[target].begin, self.tree[target].end);
            self.nfa.dupnfa(sb, se, ab, ae)?;
            self.nfa.removeconstraints(ab, ae)?;
        }

        let s2;
        if atomtype == BACKREF {
            let (ab, ae) = (self.tree[atom].begin, self.tree[atom].end);
            self.emptyarc(s, ab)?;
            self.repeat(ab, ae, m, n)?;
            self.tree[atom].min = m;
            self.tree[atom].max = n;
            let af = self.tree[atom].flags;
            self.tree[atom].flags |= combine(qprefer, af);
            s2 = ae;
        } else if m == 1
            && n == 1
            && (qprefer == 0
                || self.tree[atom].flags & (LONGER | SHORTER | MIXED) == 0
                || qprefer == self.tree[atom].flags & (LONGER | SHORTER | MIXED))
        {
            let ab = self.tree[atom].begin;
            self.emptyarc(s, ab)?;
            s2 = self.tree[atom].end;
        } else if self.tree[atom].flags & (CAP | BACKR) == 0 {
            // No captures or backrefs inside: a plain DFA node will do.
            let (ab, ae) = (self.tree[atom].begin, self.tree[atom].end);
            self.emptyarc(s, ab)?;
            self.repeat(ab, ae, m, n)?;
            let f = combine(qprefer, self.tree[atom].flags);
            let nt = self.subre(b'=', f, ab, ae)?;
            self.tree[t].child = nt;
            s2 = ae;
        } else if m > 0 && self.tree[atom].flags & BACKR == 0 {
            // x{m,n} becomes x{m-1,n-1}x, capturing only in the second x.
            let (ab, ae) = (self.tree[atom].begin, self.tree[atom].end);
            self.nfa.dupnfa(ab, ae, s, ab)?;
            self.repeat(s, ab, m - 1, if n == DUPINF { n } else { n - 1 })?;
            let f = combine(qprefer, self.tree[atom].flags);
            let nt = self.subre(b'.', f, s, ae)?;
            let c = self.subre(b'=', pref(f), s, ab)?;
            self.tree[nt].child = c;
            self.tree[c].sibling = atom;
            self.tree[t].child = nt;
            s2 = ae;
        } else {
            // General case: an iteration node.
            let (ab, ae) = (self.tree[atom].begin, self.tree[atom].end);
            s2 = self.newstate()?;
            self.nfa.moveouts(ae, s2)?;
            self.nfa.dupnfa(ab, ae, s, s2)?;
            self.repeat(s, s2, m, n)?;
            let f = combine(qprefer, self.tree[atom].flags);
            let nt = self.subre(b'*', f, s, s2)?;
            self.tree[nt].min = m;
            self.tree[nt].max = n;
            self.tree[nt].child = atom;
            self.tree[t].child = nt;
        }

        // The postponed recursion.
        let topchild = self.tree[top].child;
        let t = self.tree[topchild].sibling;
        if !(self.see(b'|') || self.see(stopper) || self.see(EOS)) {
            let rest = self.parsebranch(stopper, typ, s2, rp, true)?;
            let tc = self.tree[t].child;
            self.tree[tc].sibling = rest;
            let tf = self.tree[t].flags;
            self.tree[t].flags |= combine(tf, self.tree[rest].flags);
            let topf = self.tree[top].flags;
            self.tree[top].flags |= combine(topf, self.tree[t].flags);
            let topchild = self.tree[top].child;
            if self.tree[topchild].begin == self.tree[topchild].end {
                // The messy atom was first in the branch: drop a level.
                self.tree[top].child = self.tree[t].child;
            } else {
                let tc = self.tree[t].child;
                let tcs = self.tree[tc].sibling;
                if self.tree[tc].op == b'='
                    && self.tree[tcs].op == b'='
                    && messy(up(self.tree[tc].flags | self.tree[tcs].flags)) == 0
                {
                    self.tree[t].op = b'=';
                    self.tree[t].flags = combine(self.tree[tc].flags, self.tree[tcs].flags);
                    self.tree[t].child = NIL;
                }
            }
        } else {
            self.emptyarc(s2, rp)?;
            let tc = self.tree[t].child;
            let topchild = self.tree[top].child;
            self.tree[topchild].sibling = tc;
            let topf = self.tree[top].flags;
            self.tree[top].flags |= combine(topf, self.tree[tc].flags);
            if self.tree[topchild].begin == self.tree[topchild].end {
                self.tree[topchild].sibling = NIL;
                top = tc;
            }
        }
        Ok(top)
    }

    /// `nonword`: arcs for a non-word character ahead or behind.
    fn nonword(&mut self, dir: u8, lp: usize, rp: usize) -> R<()> {
        let anchor = if dir == AHEAD { b'$' } else { b'^' };
        self.nfa.newarc(anchor, 1, lp, rp)?;
        self.nfa.newarc(anchor, 0, lp, rp)?;
        color::colorcomplement(&mut self.nfa, &mut self.cm, dir, self.wordchrs, lp, rp)
    }

    /// `word`: arcs for a word character ahead or behind.
    fn word(&mut self, dir: u8, lp: usize, rp: usize) -> R<()> {
        self.nfa.cloneouts(self.wordchrs, lp, rp, dir)
    }

    /// `charclass`: arcs for a character class.
    fn charclass(&mut self, cls: usize, lp: usize, rp: usize) -> R<()> {
        self.note(REG_ULOCALE);
        let cv = locale::cclasscvec(&self.ct, cls, self.cflags & REG_ICASE != 0);
        color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, lp, rp)
    }

    /// `charclasscomplement`: arcs for a complemented class (`\W` etc.).
    fn charclasscomplement(&mut self, cls: usize, lp: usize, rp: usize) -> R<()> {
        let cstate = self.newstate()?;
        self.note(REG_ULOCALE);
        let cv = locale::cclasscvec(&self.ct, cls, self.cflags & REG_ICASE != 0);
        color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, cstate, cstate)?;
        color::okcolors(&mut self.nfa, &mut self.cm)?;
        color::colorcomplement(&mut self.nfa, &mut self.cm, PLAIN, cstate, lp, rp)?;
        self.nfa.dropstate(cstate);
        Ok(())
    }

    /// `scannum`: a bound, at most `DUPMAX`.
    fn scannum(&mut self) -> R<i32> {
        let mut n: i32 = 0;
        while self.see(DIGIT) && n < DUPMAX {
            n = n * 10 + self.nextvalue as i32;
            self.next()?;
        }
        if self.see(DIGIT) || n > DUPMAX {
            return Err(Error::BadBr);
        }
        Ok(n)
    }

    /// `repeat`: turn the sub-NFA `lp`..`rp` into `m` to `n` repetitions.
    fn repeat(&mut self, lp: usize, rp: usize, m: i32, n: i32) -> R<()> {
        const SOME: i32 = 2;
        const INF: i32 = 3;
        let reduce = |x: i32| {
            if x == DUPINF {
                INF
            } else if x > 1 {
                SOME
            } else {
                x
            }
        };
        match (reduce(m), reduce(n)) {
            (0, 0) => {
                self.nfa.delsub(lp, rp)?;
                self.emptyarc(lp, rp)?;
            }
            (0, 1) => self.emptyarc(lp, rp)?,
            (0, SOME) => {
                self.repeat(lp, rp, 1, n)?;
                self.emptyarc(lp, rp)?;
            }
            (0, INF) => {
                let s = self.newstate()?;
                self.nfa.moveouts(lp, s)?;
                self.nfa.moveins(rp, s)?;
                self.emptyarc(lp, s)?;
                self.emptyarc(s, rp)?;
            }
            (1, 1) => {}
            (1, SOME) => {
                let s = self.newstate()?;
                self.nfa.moveouts(lp, s)?;
                self.nfa.dupnfa(s, rp, lp, s)?;
                self.repeat(lp, s, 1, n - 1)?;
                self.emptyarc(lp, s)?;
            }
            (1, INF) => {
                let s = self.newstate()?;
                let s2 = self.newstate()?;
                self.nfa.moveouts(lp, s)?;
                self.nfa.moveins(rp, s2)?;
                self.emptyarc(lp, s)?;
                self.emptyarc(s2, rp)?;
                self.emptyarc(s2, s)?;
            }
            (SOME, SOME) => {
                let s = self.newstate()?;
                self.nfa.moveouts(lp, s)?;
                self.nfa.dupnfa(s, rp, lp, s)?;
                self.repeat(lp, s, m - 1, n - 1)?;
            }
            (SOME, INF) => {
                let s = self.newstate()?;
                self.nfa.moveouts(lp, s)?;
                self.nfa.dupnfa(s, rp, lp, s)?;
                self.repeat(lp, s, m - 1, n)?;
            }
            _ => return Err(Error::Assert),
        }
        Ok(())
    }

    /// `bracket`: a non-complemented bracket expression.
    fn bracket(&mut self, lp: usize, rp: usize) -> R<()> {
        let mut have_cclassc = [false; NUM_CCLASSES];
        self.next()?;
        while !self.see(b']') && !self.see(EOS) {
            self.brackpart(lp, rp, &mut have_cclassc)?;
        }
        color::okcolors(&mut self.nfa, &mut self.cm)?;
        let mut any = false;
        for (i, &h) in have_cclassc.iter().enumerate() {
            if h {
                self.charclasscomplement(i, lp, rp)?;
                any = true;
            }
        }
        if any {
            self.optimizebracket(lp, rp)?;
        }
        Ok(())
    }

    /// `cbracket`: a complemented bracket expression.
    fn cbracket(&mut self, lp: usize, rp: usize) -> R<()> {
        let left = self.newstate()?;
        let right = self.newstate()?;
        self.bracket(left, right)?;
        if self.cflags & REG_NLSTOP != 0 {
            self.nfa.newarc(PLAIN, self.nlcolor, left, right)?;
        }
        color::colorcomplement(&mut self.nfa, &mut self.cm, PLAIN, left, lp, rp)?;
        self.nfa.dropstate(left);
        self.nfa.freestate(right);
        Ok(())
    }

    /// `brackpart`: one item or range inside brackets.
    fn brackpart(
        &mut self,
        lp: usize,
        rp: usize,
        have_cclassc: &mut [bool; NUM_CCLASSES],
    ) -> R<()> {
        let icase = self.cflags & REG_ICASE != 0;
        let startc;
        match self.nexttype {
            RANGE => return Err(Error::ERange),
            PLAIN => {
                startc = self.nextvalue;
                self.next()?;
                if !self.see(RANGE) {
                    return self.onechr(startc, lp, rp);
                }
            }
            COLLEL => {
                let sp = self.now;
                let ep = self.scanplain()?;
                if sp >= ep {
                    return Err(Error::ECollate);
                }
                startc = locale::element(&self.pat[sp..ep], &mut self.info)?;
            }
            ECLASS => {
                let sp = self.now;
                let ep = self.scanplain()?;
                if sp >= ep {
                    return Err(Error::ECollate);
                }
                let c = locale::element(&self.pat[sp..ep], &mut self.info)?;
                let cv = locale::eclass(&self.ct, c, icase, self.cflags & REG_FAKE != 0);
                return color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, lp, rp);
            }
            CCLASS => {
                let sp = self.now;
                let ep = self.scanplain()?;
                if sp >= ep {
                    return Err(Error::ECtype);
                }
                let cls = locale::lookupcclass(&self.pat[sp..ep])?;
                return self.charclass(cls, lp, rp);
            }
            CCLASSS => {
                self.charclass(self.nextvalue as usize, lp, rp)?;
                return self.next();
            }
            CCLASSC => {
                have_cclassc[self.nextvalue as usize] = true;
                return self.next();
            }
            _ => return Err(Error::Assert),
        }
        let endc = if self.see(RANGE) {
            self.next()?;
            match self.nexttype {
                PLAIN | RANGE => {
                    let c = self.nextvalue;
                    self.next()?;
                    c
                }
                COLLEL => {
                    let sp = self.now;
                    let ep = self.scanplain()?;
                    if sp >= ep {
                        return Err(Error::ECollate);
                    }
                    locale::element(&self.pat[sp..ep], &mut self.info)?
                }
                _ => return Err(Error::ERange),
            }
        } else {
            startc
        };
        if startc != endc {
            self.note(REG_UUNPORT);
        }
        let cv = locale::range(&self.ct, startc, endc, icase)?;
        color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, lp, rp)
    }

    /// `scanplain`: skip the PLAIN contents of `[.` etc.; returns the
    /// pattern index just past them (the start is `now` before the call).
    fn scanplain(&mut self) -> R<usize> {
        self.next()?;
        let mut endp = self.now;
        while self.see(PLAIN) {
            endp = self.now;
            self.next()?;
        }
        self.next()?;
        Ok(endp)
    }

    /// `onechr`: arcs for a plain character (and its case counterparts).
    fn onechr(&mut self, c: Chr, lp: usize, rp: usize) -> R<()> {
        if self.cflags & REG_ICASE == 0 {
            let mut last = COLORLESS;
            return color::subcoloronechr(&mut self.cm, &mut self.nfa, c, lp, rp, &mut last);
        }
        let cv = locale::allcases(&self.ct, c);
        color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, lp, rp)
    }

    /// `optimizebracket`: replace arcs of all colors with one RAINBOW arc.
    fn optimizebracket(&mut self, lp: usize, rp: usize) -> R<()> {
        if !color::covers_all_colors(&self.nfa, &mut self.cm, lp) {
            return Ok(());
        }
        while self.nfa.s[lp].outs != NIL {
            self.nfa.freearc(self.nfa.s[lp].outs);
        }
        self.nfa.newarc(PLAIN, RAINBOW, lp, rp)
    }

    /// `wordchrs`: set up the word-character state for `\m`, `\y` etc.
    fn wordchrs(&mut self) -> R<()> {
        if self.wordchrs != NIL {
            return Ok(());
        }
        let cstate = self.newstate()?;
        self.note(REG_ULOCALE);
        let cv = locale::cclasscvec(&self.ct, CC_WORD, self.cflags & REG_ICASE != 0);
        color::subcolorcvec(&mut self.cm, &mut self.nfa, &cv, cstate, cstate)?;
        color::okcolors(&mut self.nfa, &mut self.cm)?;
        self.wordchrs = cstate;
        Ok(())
    }

    /// `processlacon`: NFA for a lookaround constraint, simplified to
    /// AHEAD/BEHIND color arcs when the constraint is a single color set.
    fn processlacon(
        &mut self,
        begin: usize,
        end: usize,
        latype: u8,
        lp: usize,
        rp: usize,
    ) -> R<()> {
        let s1 = self.nfa.single_color_transition(begin, end);
        if s1 != NIL {
            match latype {
                LATYPE_AHEAD_POS => return self.nfa.cloneouts(s1, lp, rp, AHEAD),
                LATYPE_AHEAD_NEG => {
                    color::colorcomplement(&mut self.nfa, &mut self.cm, AHEAD, s1, lp, rp)?;
                    self.nfa.newarc(b'$', 1, lp, rp)?;
                    return self.nfa.newarc(b'$', 0, lp, rp);
                }
                LATYPE_BEHIND_POS => return self.nfa.cloneouts(s1, lp, rp, BEHIND),
                LATYPE_BEHIND_NEG => {
                    color::colorcomplement(&mut self.nfa, &mut self.cm, BEHIND, s1, lp, rp)?;
                    self.nfa.newarc(b'^', 1, lp, rp)?;
                    return self.nfa.newarc(b'^', 0, lp, rp);
                }
                _ => return Err(Error::Assert),
            }
        }
        let n = self.newlacon(begin, end, latype);
        self.nfa.newarc(LACON, n as Color, lp, rp)
    }

    /// `newlacon`.
    fn newlacon(&mut self, begin: usize, end: usize, latype: u8) -> usize {
        let blank = |begin, end, latype| Subre {
            op: b'=',
            flags: 0,
            latype,
            id: 0,
            capno: 0,
            backno: 0,
            min: 1,
            max: 1,
            child: NIL,
            sibling: NIL,
            begin,
            end,
            cnfa: Cnfa::default(),
        };
        if self.lacons.is_empty() {
            self.lacons.push(blank(NIL, NIL, u8::MAX));
        }
        self.lacons.push(blank(begin, end, latype));
        self.lacons.len() - 1
    }

    /// `removecaptures`: with REG_NOSUB, drop captures nothing refers to.
    fn removecaptures(&mut self, t: usize) {
        if self.tree[t].flags & BRUSE == 0 {
            self.tree[t].capno = 0;
            self.tree[t].flags &= !CAP;
        }
        let mut t2 = self.tree[t].child;
        while t2 != NIL {
            self.removecaptures(t2);
            if self.tree[t2].flags & CAP != 0 {
                self.tree[t].flags |= CAP;
            }
            t2 = self.tree[t2].sibling;
        }
        if self.tree[t].flags & (CAP | BACKR) == 0 {
            self.tree[t].child = NIL;
            self.tree[t].op = b'=';
            self.tree[t].flags &= !MIXED;
        }
    }

    fn treedepth(&self, t: usize) -> usize {
        let mut d = 0;
        let mut t2 = self.tree[t].child;
        while t2 != NIL {
            d = d.max(self.treedepth(t2));
            t2 = self.tree[t2].sibling;
        }
        d + 1
    }

    /// `numst`: number the tree nodes.
    fn numst(&mut self, t: usize, start: usize) -> usize {
        let mut i = start;
        self.tree[t].id = i;
        i += 1;
        let mut t2 = self.tree[t].child;
        while t2 != NIL {
            i = self.numst(t2, i);
            t2 = self.tree[t2].sibling;
        }
        i
    }

    /// `nfatree`: compact NFAs for the whole tree; returns the top node's
    /// `optimize` result.
    fn nfatree(&mut self, t: usize) -> R<i64> {
        let mut t2 = self.tree[t].child;
        while t2 != NIL {
            self.nfatree(t2)?;
            t2 = self.tree[t2].sibling;
        }
        let (begin, end) = (self.tree[t].begin, self.tree[t].end);
        let (cnfa, ret) = self.nfanode(begin, end, false)?;
        self.tree[t].cnfa = cnfa;
        Ok(ret)
    }

    /// `nfanode`: one compacted NFA for the sub-NFA `begin`..`end`.
    fn nfanode(&mut self, begin: usize, end: usize, converttosearch: bool) -> R<(Cnfa, i64)> {
        self.interrupt()?;
        let mut nfa = Nfa::new(false, self.nfa.space_used())?;
        let (init, final_) = (nfa.init, nfa.final_);
        self.nfa.dup_into(&mut nfa, begin, end, init, final_)?;
        nfa.flags = self.nfa.flags;
        nfa.specialcolors(&mut self.cm, Some((self.nfa.bos, self.nfa.eos)))?;
        let ret = nfa.optimize(&self.cm)?;
        if converttosearch {
            makesearch(&mut nfa)?;
        }
        Ok((nfa.compact(&self.cm)?, ret))
    }
}
