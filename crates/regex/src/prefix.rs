//! Fixed-prefix extraction for the planner; matches
//! src/backend/regex/regprefix.c.

use crate::nfa::{COLORLESS, Color, MATCHALL, RAINBOW};
use crate::{Chr, REG_UIMPOSSIBLE, Regex};

/// What every match of a regex must start with (`pg_regprefix`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prefix {
    /// No fixed prefix (REG_NOMATCH).
    None,
    /// Matches start with these characters (REG_PREFIX).
    Prefix(Vec<Chr>),
    /// The regex matches exactly this string (REG_EXACT).
    Exact(Vec<Chr>),
}

/// `pg_regprefix` / `findprefix`, on the top node's NFA. Constraints such
/// as backrefs and lookarounds are not fully applied: some strings with the
/// prefix may not match, but every match has the prefix.
pub(crate) fn prefix(re: &Regex) -> Prefix {
    if re.info & REG_UIMPOSSIBLE != 0 {
        return Prefix::None;
    }
    let cnfa = &re.tree[re.root].cnfa;
    if cnfa.flags & MATCHALL != 0 {
        return Prefix::None;
    }
    let arcs = |st: usize| {
        cnfa.arcs[cnfa.states[st]..]
            .iter()
            .take_while(|a| a.co != COLORLESS)
    };
    let isbos = |co: Color| co == cnfa.bos[0] || co == cnfa.bos[1];
    let iseos = |co: Color| co == cnfa.eos[0] || co == cnfa.eos[1];

    // The pre state must have only BOS/BOL arcs, to one state.
    let mut nextst = None;
    for ca in arcs(cnfa.pre) {
        if !isbos(ca.co) || nextst.is_some_and(|n| n != ca.to()) {
            return Prefix::None;
        }
        nextst = Some(ca.to());
    }
    let Some(mut next) = nextst else {
        return Prefix::None;
    };
    let mut string = Vec::new();
    let mut st;
    loop {
        st = next;
        let mut nextst = None;
        let mut thiscolor = COLORLESS;
        for ca in arcs(st) {
            if isbos(ca.co) {
                continue;
            }
            if iseos(ca.co) || ca.co == RAINBOW || ca.co as usize >= cnfa.ncolors {
                thiscolor = COLORLESS;
                break;
            }
            if thiscolor == COLORLESS {
                thiscolor = ca.co;
                nextst = Some(ca.to());
            } else if thiscolor == ca.co {
                nextst = None;
            } else {
                thiscolor = COLORLESS;
                break;
            }
        }
        if thiscolor == COLORLESS {
            break;
        }
        let cd = &re.cm.cd[thiscolor as usize];
        if cd.nschrs != 1 || cd.nuchrs != 0 {
            break;
        }
        let c = cd.firstchr;
        if re.cm.getcolor(c) != thiscolor {
            break;
        }
        string.push(c);
        match nextst {
            Some(n) => next = n,
            None => break,
        }
    }

    // Only EOS/EOL arcs to the post state: an exact match.
    let mut nextst = None;
    for ca in arcs(st) {
        if !iseos(ca.co) || nextst.is_some_and(|n| n != ca.to()) {
            nextst = None;
            break;
        }
        nextst = Some(ca.to());
    }
    if nextst == Some(cnfa.post) {
        Prefix::Exact(string)
    } else if !string.is_empty() {
        Prefix::Prefix(string)
    } else {
        Prefix::None
    }
}
