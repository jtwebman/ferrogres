//! Henry Spencer's regular expression engine, as in PostgreSQL 19
//! (`src/backend/regex`): ARE/ERE/BRE syntax, POSIX leftmost-longest
//! semantics with Tcl's per-subexpression greediness, backreferences and
//! lookaround constraints.
//!
//! The pipeline is the same as upstream's:
//!
//! 1. [`Regex::new`] lexes and parses the pattern (`lex.rs`, `comp.rs`)
//!    into one big NFA plus a tree of subexpressions (`subre`s), mapping
//!    characters into equivalence classes ("colors", `color.rs`).
//! 2. Each tree node gets its own NFA, optimized (EMPTY arcs and constraint
//!    arcs removed) and compacted into a `Cnfa` (`nfa.rs`). The whole
//!    pattern also gets a "search" NFA with an implicit leading `.*?`.
//! 3. [`Regex::exec`] runs the search NFA as a lazily built DFA to find
//!    where a match can start, then the top node's DFA to find where it
//!    ends, then "dissects" the match through the tree to place
//!    subexpression matches and check backreferences, backtracking only
//!    where backreferences or mixed greediness require it (`dfa.rs`,
//!    `exec.rs`).
//!
//! Characters are Unicode code points (`pg_wchar`). Only the C locale's
//! character classification is implemented (ASCII ctype, `[[:alpha:]]` is
//! `[A-Za-z]`), which is what a C-collation database gets.
//!
//! Data structures are index-based arenas instead of pointer graphs:
//! NFA states and arcs live in `Vec`s with free lists that recycle slots in
//! the same order upstream's do, so state numbering (and thus everything
//! downstream of it) is identical.

mod color;
mod comp;
mod dfa;
mod exec;
mod lex;
pub mod locale;
pub use locale::Ctype;
mod nfa;
mod prefix;

pub use prefix::Prefix;
/// A cancel check: true once the caller wants the operation to stop.
pub type CancelFn<'a> = &'a (dyn Fn() -> bool + Sync);

/// A character: a code point, `pg_wchar`.
pub type Chr = u32;

// Compile flags (regex.h).
pub const REG_BASIC: i32 = 0o0;
pub const REG_EXTENDED: i32 = 0o1;
pub const REG_ADVF: i32 = 0o2;
pub const REG_ADVANCED: i32 = 0o3;
pub const REG_QUOTE: i32 = 0o4;
pub const REG_ICASE: i32 = 0o10;
pub const REG_NOSUB: i32 = 0o20;
pub const REG_EXPANDED: i32 = 0o40;
pub const REG_NLSTOP: i32 = 0o100;
pub const REG_NLANCH: i32 = 0o200;
pub const REG_NEWLINE: i32 = 0o300;
pub const REG_EXPECT: i32 = 0o1000;
pub const REG_BOSONLY: i32 = 0o2000;
/// Enables the fake equivalence class `[[=x=]]` = `[xy]` (for tests).
pub const REG_FAKE: i32 = 0o10000;

// Execution flags.
pub const REG_NOTBOL: i32 = 0o1;
pub const REG_NOTEOL: i32 = 0o2;
/// Use a tiny DFA state cache (for tests).
pub const REG_SMALL: i32 = 0o40;

// `info` bits: what the compiled pattern turned out to use.
pub const REG_UBACKREF: i64 = 0o1;
pub const REG_ULOOKAROUND: i64 = 0o2;
pub const REG_UBOUNDS: i64 = 0o4;
pub const REG_UBRACES: i64 = 0o10;
pub const REG_UBSALNUM: i64 = 0o20;
pub const REG_UPBOTCH: i64 = 0o40;
pub const REG_UBBS: i64 = 0o100;
pub const REG_UNONPOSIX: i64 = 0o200;
pub const REG_UUNSPEC: i64 = 0o400;
pub const REG_UUNPORT: i64 = 0o1000;
pub const REG_ULOCALE: i64 = 0o2000;
pub const REG_UEMPTYMATCH: i64 = 0o4000;
pub const REG_UIMPOSSIBLE: i64 = 0o10000;
pub const REG_USHORTEST: i64 = 0o20000;

/// A failure code (regex.h `REG_*`), with upstream's `regerror` text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BadPat = 2,
    ECollate = 3,
    ECtype = 4,
    EEscape = 5,
    ESubreg = 6,
    EBrack = 7,
    EParen = 8,
    EBrace = 9,
    BadBr = 10,
    ERange = 11,
    ESpace = 12,
    BadRpt = 13,
    Assert = 15,
    InvArg = 16,
    Mixed = 17,
    BadOpt = 18,
    ETooBig = 19,
    EColors = 20,
    /// The caller's cancel check went true (`INTERRUPT`/`CHECK_FOR_INTERRUPTS`).
    Canceled = 100,
}

impl Error {
    pub fn code(self) -> i32 {
        self as i32
    }

    /// `pg_regerror`'s message (regerrs.h).
    pub fn message(self) -> &'static str {
        match self {
            Error::BadPat => "invalid regexp (reg version 0.8)",
            Error::ECollate => "invalid collating element",
            Error::ECtype => "invalid character class",
            Error::EEscape => "invalid escape \\ sequence",
            Error::ESubreg => "invalid backreference number",
            Error::EBrack => "brackets [] not balanced",
            Error::EParen => "parentheses () not balanced",
            Error::EBrace => "braces {} not balanced",
            Error::BadBr => "invalid repetition count(s)",
            Error::ERange => "invalid character range",
            Error::ESpace => "out of memory",
            Error::BadRpt => "quantifier operand invalid",
            Error::Assert => "\"cannot happen\" -- you found a bug",
            Error::InvArg => "invalid argument to regex function",
            Error::Mixed => "character widths of regex and string differ",
            Error::BadOpt => "invalid embedded option",
            Error::ETooBig => "regular expression is too complex",
            Error::EColors => "too many colors",
            Error::Canceled => "operation canceled",
        }
    }
}

pub(crate) type R<T> = Result<T, Error>;

/// Where a (sub)match lies, in characters; `-1` for "did not participate".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegMatch {
    pub so: i64,
    pub eo: i64,
}

impl RegMatch {
    pub const UNSET: RegMatch = RegMatch { so: -1, eo: -1 };
}

/// A compiled regular expression (`regex_t` plus its `guts`).
pub struct Regex {
    pub(crate) nsub: usize,
    pub(crate) info: i64,
    pub(crate) cflags: i32,
    pub(crate) ct: locale::Ctype,
    pub(crate) tree: Vec<comp::Subre>,
    pub(crate) root: usize,
    pub(crate) search: nfa::Cnfa,
    pub(crate) ntree: usize,
    pub(crate) cm: color::ColorMap,
    /// Lookaround constraints; slot 0 is unused, as upstream.
    pub(crate) lacons: Vec<comp::Subre>,
    /// Matching may recurse deeply (deep subexpression tree, many
    /// lookarounds): run it on a big stack.
    pub(crate) deep: bool,
}

/// Patterns longer than this compile on a big stack.
const LONG_PATTERN: usize = 128;
const BIG_STACK: usize = 256 << 20;

/// Run `f` on a scoped thread with a [`BIG_STACK`]. Upstream recurses on
/// the C stack up to `max_stack_depth` (2MB); the same recursion in Rust
/// needs several times that, more than a connection thread has.
// ponytail: one thread per call for long patterns / deep trees; an
// iterative parser and dissector would avoid it (and is needed for WASM).
fn on_big_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        let h = std::thread::Builder::new()
            .stack_size(BIG_STACK)
            .spawn_scoped(s, f)
            .expect("spawn regex thread");
        h.join().unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

impl Regex {
    /// `pg_regcomp`: compile `pattern` with `REG_*` compile flags.
    pub fn new(pattern: &[Chr], cflags: i32) -> Result<Regex, Error> {
        Regex::with_ctype(pattern, cflags, Ctype::C)
    }

    /// `pg_regcomp` under a collation's character classification.
    pub fn with_ctype(pattern: &[Chr], cflags: i32, ct: Ctype) -> Result<Regex, Error> {
        Regex::compile_cancel(pattern, cflags, ct, None)
    }

    /// [`Regex::with_ctype`] that fails with [`Error::Canceled`] once
    /// `cancel` returns true.
    pub fn compile_cancel(
        pattern: &[Chr],
        cflags: i32,
        ct: Ctype,
        cancel: Option<CancelFn>,
    ) -> Result<Regex, Error> {
        if pattern.len() > LONG_PATTERN {
            on_big_stack(|| comp::compile(pattern, cflags, ct, cancel))
        } else {
            comp::compile(pattern, cflags, ct, cancel)
        }
    }

    /// Number of capturing subexpressions (`re_nsub`).
    pub fn nsub(&self) -> usize {
        self.nsub
    }

    /// The `REG_U*` bits (`re_info`).
    pub fn info(&self) -> i64 {
        self.info
    }

    /// `pg_regexec`: search `string` from `search_start` (in characters).
    /// On a match, fills `pmatch` (whole match first, then subexpressions;
    /// unused entries get [`RegMatch::UNSET`]) and returns `true`. With
    /// `REG_EXPECT` the pattern must be given `details`, which receives the
    /// "cold start" position upstream reports in `rm_extend`.
    pub fn exec(
        &self,
        string: &[Chr],
        search_start: usize,
        pmatch: &mut [RegMatch],
        eflags: i32,
        details: Option<&mut RegMatch>,
    ) -> Result<bool, Error> {
        self.exec_cancel(string, search_start, pmatch, eflags, details, None)
    }

    /// [`Regex::exec`] that fails with [`Error::Canceled`] once `cancel`
    /// goes true (checked where upstream calls `INTERRUPT`).
    pub fn exec_cancel(
        &self,
        string: &[Chr],
        search_start: usize,
        pmatch: &mut [RegMatch],
        eflags: i32,
        details: Option<&mut RegMatch>,
        cancel: Option<CancelFn>,
    ) -> Result<bool, Error> {
        if self.deep {
            on_big_stack(|| exec::exec(self, string, search_start, pmatch, eflags, details, cancel))
        } else {
            exec::exec(self, string, search_start, pmatch, eflags, details, cancel)
        }
    }

    /// `pg_regprefix`: the fixed prefix (or exact string) every match has.
    pub fn prefix(&self) -> Prefix {
        prefix::prefix(self)
    }

    /// Convenience: does the pattern match anywhere in `string`?
    pub fn is_match(&self, string: &[Chr]) -> Result<bool, Error> {
        self.exec(string, 0, &mut [], 0, None)
    }
}
