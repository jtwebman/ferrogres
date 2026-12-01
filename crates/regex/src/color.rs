//! Character colors (equivalence classes); matches
//! src/backend/regex/regc_color.c.
//!
//! Characters up to [`MAX_SIMPLE_CHR`] map through a flat array; higher
//! ones through sorted ranges (rows) times locale classes (columns). Color
//! chains of arcs live in the primary NFA (`Nfa::color_arcs`).

use crate::locale::{self, Cvec};
use crate::nfa::{
    CANTMATCH, COLORLESS, Color, HASCANTMATCH, MAX_COLOR, NIL, Nfa, PLAIN, RAINBOW, WHITE,
};
use crate::{Chr, Error, R};

pub(crate) const MAX_SIMPLE_CHR: Chr = 0x7FF;
const NOSUB: Color = COLORLESS;

pub(crate) const FREECOL: u8 = 0o1;
pub(crate) const PSEUDO: u8 = 0o2;
const COLMARK: u8 = 0o4;

const NINLINECDS: usize = 10;

#[derive(Clone, Debug)]
pub(crate) struct ColorDesc {
    pub nschrs: i32,
    pub nuchrs: i32,
    /// Open subcolor, or free-list link.
    pub sub: Color,
    pub firstchr: Chr,
    pub flags: u8,
}

const BLANK_CD: ColorDesc = ColorDesc {
    nschrs: 0,
    nuchrs: 0,
    sub: NOSUB,
    firstchr: 0,
    flags: 0,
};

#[derive(Clone, Copy, Debug)]
struct CmRange {
    cmin: Chr,
    cmax: Chr,
    rownum: usize,
}

pub(crate) struct ColorMap {
    /// `ncds` entries; those past `max` are garbage.
    pub cd: Vec<ColorDesc>,
    pub max: usize,
    free: Color,
    locolormap: Vec<Color>,
    classbits: [usize; locale::NUM_CCLASSES],
    cmranges: Vec<CmRange>,
    hicolormap: Vec<Color>,
    hiarrayrows: usize,
    hiarraycols: usize,
}

fn unused(cd: &ColorDesc) -> bool {
    cd.flags & FREECOL != 0
}

impl ColorMap {
    /// `initcm`.
    pub fn new() -> ColorMap {
        let mut cd = vec![BLANK_CD; NINLINECDS];
        cd[0] = ColorDesc {
            nschrs: MAX_SIMPLE_CHR as i32 + 1,
            nuchrs: 1,
            sub: NOSUB,
            firstchr: 0,
            flags: 0,
        };
        ColorMap {
            cd,
            max: 0,
            free: 0,
            locolormap: vec![WHITE; MAX_SIMPLE_CHR as usize + 1],
            classbits: [0; locale::NUM_CCLASSES],
            cmranges: Vec::new(),
            hicolormap: vec![WHITE],
            hiarrayrows: 1,
            hiarraycols: 1,
        }
    }

    /// `GETCOLOR`.
    #[inline]
    pub fn getcolor(&self, c: Chr) -> Color {
        if c <= MAX_SIMPLE_CHR {
            self.locolormap[c as usize]
        } else {
            self.getcolor_hi(c)
        }
    }

    /// `pg_reg_getcolor`.
    fn getcolor_hi(&self, c: Chr) -> Color {
        let rownum = match self.cmranges.binary_search_by(|r| {
            if c < r.cmin {
                std::cmp::Ordering::Greater
            } else if c > r.cmax {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        }) {
            Ok(i) => self.cmranges[i].rownum,
            Err(_) => 0,
        };
        if self.hiarraycols > 1 {
            let colnum = self.cclass_column_index(c);
            self.hicolormap[rownum * self.hiarraycols + colnum]
        } else {
            self.hicolormap[rownum]
        }
    }

    pub fn is_pseudo(&self, co: Color) -> bool {
        self.cd[co as usize].flags & PSEUDO != 0
    }

    pub fn maxcolor(&self) -> Color {
        self.max as Color
    }

    /// `newcolor`.
    fn newcolor(&mut self) -> R<Color> {
        let co = if self.free != 0 {
            let co = self.free;
            self.free = self.cd[co as usize].sub;
            co as usize
        } else if self.max < self.cd.len() - 1 {
            self.max += 1;
            self.max
        } else {
            if self.max == MAX_COLOR as usize {
                return Err(Error::EColors);
            }
            let n = (self.cd.len() * 2).min(MAX_COLOR as usize + 1);
            self.cd.resize(n, BLANK_CD);
            self.max += 1;
            self.max
        };
        self.cd[co] = BLANK_CD;
        Ok(co as Color)
    }

    /// `freecolor`: free a color with no arcs or subcolor.
    fn freecolor(&mut self, co: Color) {
        if co == WHITE {
            return;
        }
        self.cd[co as usize].flags = FREECOL;
        if co as usize == self.max {
            while self.max > WHITE as usize && unused(&self.cd[self.max]) {
                self.max -= 1;
            }
            while self.free as usize > self.max {
                self.free = self.cd[self.free as usize].sub;
            }
            if self.free > 0 {
                let mut pco = self.free;
                let mut nco = self.cd[pco as usize].sub;
                while nco > 0 {
                    if nco as usize > self.max {
                        nco = self.cd[nco as usize].sub;
                        self.cd[pco as usize].sub = nco;
                    } else {
                        pco = nco;
                        nco = self.cd[pco as usize].sub;
                    }
                }
            }
        } else {
            self.cd[co as usize].sub = self.free;
            self.free = co;
        }
    }

    /// `pseudocolor`: a color with no real characters.
    pub fn pseudocolor(&mut self) -> R<Color> {
        let co = self.newcolor()?;
        let cd = &mut self.cd[co as usize];
        cd.nschrs = 0;
        cd.nuchrs = 1;
        cd.sub = NOSUB;
        cd.firstchr = 0;
        cd.flags = PSEUDO;
        Ok(co)
    }

    /// `subcolor`: give a low character a subcolor, if needed.
    pub fn subcolor(&mut self, c: Chr) -> R<Color> {
        let co = self.locolormap[c as usize];
        let sco = self.newsub(co)?;
        if co == sco {
            return Ok(co);
        }
        self.cd[co as usize].nschrs -= 1;
        if self.cd[sco as usize].nschrs == 0 {
            self.cd[sco as usize].firstchr = c;
        }
        self.cd[sco as usize].nschrs += 1;
        self.locolormap[c as usize] = sco;
        Ok(sco)
    }

    /// `subcolorhi`: likewise for a high-colormap entry.
    fn subcolorhi(&mut self, idx: usize) -> R<Color> {
        let co = self.hicolormap[idx];
        let sco = self.newsub(co)?;
        if co == sco {
            return Ok(co);
        }
        self.cd[co as usize].nuchrs -= 1;
        self.cd[sco as usize].nuchrs += 1;
        self.hicolormap[idx] = sco;
        Ok(sco)
    }

    /// `newsub`.
    fn newsub(&mut self, co: Color) -> R<Color> {
        let mut sco = self.cd[co as usize].sub;
        if sco == NOSUB {
            let cd = &self.cd[co as usize];
            if cd.nschrs + cd.nuchrs == 1 {
                return Ok(co);
            }
            sco = self.newcolor()?;
            self.cd[co as usize].sub = sco;
            self.cd[sco as usize].sub = sco;
        }
        Ok(sco)
    }

    /// `newhicolorrow`: clone row `oldrow`, returning the new row's index.
    fn newhicolorrow(&mut self, oldrow: usize) -> usize {
        let newrow = self.hiarrayrows;
        let cols = self.hiarraycols;
        for i in 0..cols {
            let co = self.hicolormap[oldrow * cols + i];
            self.hicolormap.push(co);
            self.cd[co as usize].nuchrs += 1;
        }
        self.hiarrayrows += 1;
        newrow
    }

    /// `newhicolorcols`: double the columns, copying each row.
    fn newhicolorcols(&mut self) {
        let cols = self.hiarraycols;
        let mut n = Vec::with_capacity(self.hicolormap.len() * 2);
        for r in 0..self.hiarrayrows {
            let row = &self.hicolormap[r * cols..(r + 1) * cols];
            n.extend_from_slice(row);
            n.extend_from_slice(row);
            for &co in row {
                self.cd[co as usize].nuchrs += 1;
            }
        }
        self.hicolormap = n;
        self.hiarraycols *= 2;
    }

    /// `cclass_column_index` (regc_locale.c).
    fn cclass_column_index(&self, c: Chr) -> usize {
        use locale::*;
        let mut colnum = 0;
        type Probe = (usize, fn(Chr) -> bool);
        let probes: [Probe; 10] = [
            (CC_PRINT, isprint),
            (CC_ALNUM, isalnum),
            (CC_ALPHA, isalpha),
            (CC_WORD, isword),
            (CC_DIGIT, isdigit),
            (CC_PUNCT, ispunct),
            (CC_SPACE, isspace),
            (CC_LOWER, islower),
            (CC_UPPER, isupper),
            (CC_GRAPH, isgraph),
        ];
        for (cls, f) in probes {
            if self.classbits[cls] != 0 && f(c) {
                colnum |= self.classbits[cls];
            }
        }
        colnum
    }
}

/// `subcolorcvec`: make PLAIN arcs `lp`→`rp` for every character in `cv`,
/// subcoloring as needed.
pub(crate) fn subcolorcvec(
    cm: &mut ColorMap,
    nfa: &mut Nfa,
    cv: &Cvec,
    lp: usize,
    rp: usize,
) -> R<()> {
    let mut last = COLORLESS;
    for &ch in &cv.chrs {
        subcoloronechr(cm, nfa, ch, lp, rp, &mut last)?;
    }
    for &(mut from, to) in &cv.ranges {
        if from <= MAX_SIMPLE_CHR {
            let lim = to.min(MAX_SIMPLE_CHR);
            while from <= lim {
                let sco = cm.subcolor(from)?;
                if sco != last {
                    nfa.newarc(PLAIN, sco, lp, rp)?;
                    last = sco;
                }
                from += 1;
            }
        }
        if from < to {
            subcoloronerange(cm, nfa, from, to, lp, rp, &mut last)?;
        } else if from == to {
            subcoloronechr(cm, nfa, from, lp, rp, &mut last)?;
        }
    }
    if cv.cclasscode >= 0 {
        let code = cv.cclasscode as usize;
        if cm.classbits[code] == 0 {
            cm.classbits[code] = cm.hiarraycols;
            cm.newhicolorcols();
        }
        let classbit = cm.classbits[code];
        let cols = cm.hiarraycols;
        for r in 0..cm.hiarrayrows {
            for c in 0..cols {
                if c & classbit != 0 {
                    let sco = cm.subcolorhi(r * cols + c)?;
                    if sco != last {
                        nfa.newarc(PLAIN, sco, lp, rp)?;
                        last = sco;
                    }
                }
            }
        }
    }
    Ok(())
}

/// `subcoloronechr`.
pub(crate) fn subcoloronechr(
    cm: &mut ColorMap,
    nfa: &mut Nfa,
    ch: Chr,
    lp: usize,
    rp: usize,
    last: &mut Color,
) -> R<()> {
    if ch <= MAX_SIMPLE_CHR {
        let sco = cm.subcolor(ch)?;
        if sco != *last {
            nfa.newarc(PLAIN, sco, lp, rp)?;
            *last = sco;
        }
        return Ok(());
    }
    let old = std::mem::take(&mut cm.cmranges);
    let mut new = Vec::with_capacity(old.len() + 2);
    let mut i = 0;
    while i < old.len() && old[i].cmax < ch {
        new.push(old[i]);
        i += 1;
    }
    let newrow;
    if i >= old.len() || old[i].cmin > ch {
        newrow = cm.newhicolorrow(0);
        new.push(CmRange {
            cmin: ch,
            cmax: ch,
            rownum: newrow,
        });
    } else if old[i].cmin == old[i].cmax {
        new.push(old[i]);
        newrow = old[i].rownum;
        i += 1;
    } else {
        let o = old[i];
        if ch > o.cmin {
            new.push(CmRange {
                cmin: o.cmin,
                cmax: ch - 1,
                rownum: o.rownum,
            });
        }
        newrow = cm.newhicolorrow(o.rownum);
        new.push(CmRange {
            cmin: ch,
            cmax: ch,
            rownum: newrow,
        });
        if ch < o.cmax {
            let rownum = if ch > o.cmin {
                cm.newhicolorrow(o.rownum)
            } else {
                o.rownum
            };
            new.push(CmRange {
                cmin: ch + 1,
                cmax: o.cmax,
                rownum,
            });
        }
        i += 1;
    }
    let r = subcoloronerow(cm, nfa, newrow, lp, rp, last);
    new.extend_from_slice(&old[i..]);
    cm.cmranges = new;
    r
}

/// `subcoloronerange`: a range entirely above `MAX_SIMPLE_CHR`.
fn subcoloronerange(
    cm: &mut ColorMap,
    nfa: &mut Nfa,
    mut from: Chr,
    to: Chr,
    lp: usize,
    rp: usize,
    last: &mut Color,
) -> R<()> {
    let old = std::mem::take(&mut cm.cmranges);
    let mut new = Vec::with_capacity(old.len() * 2 + 1);
    let mut i = 0;
    let mut r = Ok(());
    while i < old.len() && old[i].cmax < from {
        new.push(old[i]);
        i += 1;
    }
    while r.is_ok() && i < old.len() && old[i].cmin <= to {
        let o = old[i];
        if from < o.cmin {
            let newrow = cm.newhicolorrow(0);
            new.push(CmRange {
                cmin: from,
                cmax: o.cmin - 1,
                rownum: newrow,
            });
            r = subcoloronerow(cm, nfa, newrow, lp, rp, last);
            if r.is_err() {
                break;
            }
            from = o.cmin;
        }
        let newrow;
        if from <= o.cmin && to >= o.cmax {
            new.push(o);
            newrow = o.rownum;
            from = o.cmax.wrapping_add(1);
        } else {
            if from > o.cmin {
                new.push(CmRange {
                    cmin: o.cmin,
                    cmax: from - 1,
                    rownum: o.rownum,
                });
            }
            newrow = cm.newhicolorrow(o.rownum);
            new.push(CmRange {
                cmin: from,
                cmax: to.min(o.cmax),
                rownum: newrow,
            });
            if to < o.cmax {
                let rownum = if from > o.cmin {
                    cm.newhicolorrow(o.rownum)
                } else {
                    o.rownum
                };
                new.push(CmRange {
                    cmin: to + 1,
                    cmax: o.cmax,
                    rownum,
                });
            }
            from = o.cmax.wrapping_add(1);
        }
        r = subcoloronerow(cm, nfa, newrow, lp, rp, last);
        i += 1;
    }
    if r.is_ok() && from <= to {
        let newrow = cm.newhicolorrow(0);
        new.push(CmRange {
            cmin: from,
            cmax: to,
            rownum: newrow,
        });
        r = subcoloronerow(cm, nfa, newrow, lp, rp, last);
    }
    new.extend_from_slice(&old[i..]);
    cm.cmranges = new;
    r
}

/// `subcoloronerow`.
fn subcoloronerow(
    cm: &mut ColorMap,
    nfa: &mut Nfa,
    row: usize,
    lp: usize,
    rp: usize,
    last: &mut Color,
) -> R<()> {
    let cols = cm.hiarraycols;
    for i in 0..cols {
        let sco = cm.subcolorhi(row * cols + i)?;
        if sco != *last {
            nfa.newarc(PLAIN, sco, lp, rp)?;
            *last = sco;
        }
    }
    Ok(())
}

/// `okcolors`: promote subcolors to full colors.
pub(crate) fn okcolors(nfa: &mut Nfa, cm: &mut ColorMap) -> R<()> {
    let end = cm.max;
    for co in 0..=end {
        let sco = cm.cd[co].sub;
        if unused(&cm.cd[co]) || sco == NOSUB || sco as usize == co {
            continue;
        }
        cm.cd[co].sub = NOSUB;
        cm.cd[sco as usize].sub = NOSUB;
        if cm.cd[co].nschrs == 0 && cm.cd[co].nuchrs == 0 {
            // Parent is empty: relabel its arcs to the subcolor.
            loop {
                let a = nfa.color_arcs.get(co).copied().unwrap_or(NIL);
                if a == NIL {
                    break;
                }
                nfa.uncolorchain(a);
                nfa.a[a].co = sco;
                nfa.colorchain(a);
            }
            cm.freecolor(co as Color);
        } else {
            // Parent's arcs gain parallel subcolor arcs.
            let mut a = nfa.color_arcs.get(co).copied().unwrap_or(NIL);
            while a != NIL {
                let (t, from, to) = (nfa.a[a].typ, nfa.a[a].from, nfa.a[a].to);
                nfa.newarc(t, sco, from, to)?;
                a = nfa.a[a].colorchain;
            }
        }
    }
    Ok(())
}

/// `rainbow`: arcs of all full colors except `but`.
pub(crate) fn rainbow(
    nfa: &mut Nfa,
    cm: &ColorMap,
    typ: u8,
    but: Color,
    from: usize,
    to: usize,
) -> R<()> {
    if but == COLORLESS {
        return nfa.newarc(typ, RAINBOW, from, to);
    }
    for co in 0..=cm.max {
        let cd = &cm.cd[co];
        if !unused(cd) && cd.sub as usize != co && co as Color != but && cd.flags & PSEUDO == 0 {
            nfa.newarc(typ, co as Color, from, to)?;
        }
    }
    Ok(())
}

/// `colorcomplement`: arcs of the colors not on `of`'s PLAIN out-arcs.
pub(crate) fn colorcomplement(
    nfa: &mut Nfa,
    cm: &mut ColorMap,
    typ: u8,
    of: usize,
    from: usize,
    to: usize,
) -> R<()> {
    if nfa.findarc(of, PLAIN, RAINBOW) != NIL {
        nfa.newarc(CANTMATCH, 0, from, to)?;
        nfa.flags |= HASCANTMATCH;
        return Ok(());
    }
    let mut a = nfa.s[of].outs;
    while a != NIL {
        if nfa.a[a].typ == PLAIN {
            cm.cd[nfa.a[a].co as usize].flags |= COLMARK;
        }
        a = nfa.a[a].outchain;
    }
    for co in 0..=cm.max {
        if cm.cd[co].flags & COLMARK != 0 {
            cm.cd[co].flags &= !COLMARK;
        } else if !unused(&cm.cd[co]) && cm.cd[co].flags & PSEUDO == 0 {
            nfa.newarc(typ, co as Color, from, to)?;
        }
    }
    Ok(())
}

/// `optimizebracket` helper (regcomp.c): do `lp`'s PLAIN out-arcs cover
/// every live real color?
pub(crate) fn covers_all_colors(nfa: &Nfa, cm: &mut ColorMap, lp: usize) -> bool {
    let mut a = nfa.s[lp].outs;
    while a != NIL {
        cm.cd[nfa.a[a].co as usize].flags |= COLMARK;
        a = nfa.a[a].outchain;
    }
    let mut israinbow = true;
    for co in 0..=cm.max {
        let cd = &mut cm.cd[co];
        if cd.flags & COLMARK != 0 {
            cd.flags &= !COLMARK;
        } else if !unused(cd) && cd.flags & PSEUDO == 0 {
            israinbow = false;
        }
    }
    israinbow
}
