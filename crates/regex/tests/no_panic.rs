//! Fuzz-style robustness: random patterns (regex metacharacters, escapes,
//! brackets, multibyte and high code points) with random compile and
//! execute flags must compile or fail cleanly, and execution must never
//! panic. (No `unsafe` in this crate, so no cargo-fuzz target; the
//! differential test in `types` checks results against stock.)
//! `REGEX_FUZZ_N` sets the iterations (default 20000).

use regex::*;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

const PIECES: &[&str] = &[
    "a",
    "b",
    "(",
    ")",
    "[",
    "]",
    "^",
    "$",
    ".",
    "*",
    "+",
    "?",
    "{",
    "}",
    ",",
    "1",
    "2",
    "|",
    "\\",
    "-",
    ":",
    "=",
    "!",
    "<",
    ">",
    "#",
    " ",
    "\n",
    "x",
    "é",
    "\u{1234}",
    "\u{10ffff}",
    "\\1",
    "\\d",
    "\\w",
    "\\y",
    "\\m",
    "\\Z",
    "\\x41",
    "\\u1234",
    "\\U00012345",
    "\\0",
    "\\c",
    "(?:",
    "(?=",
    "(?!",
    "(?<=",
    "(?<!",
    "(?i)",
    "(?x)",
    "(?b)",
    "(?e)",
    "(?q)",
    "***=",
    "***:",
    "[[:alpha:]]",
    "[[:word:]]",
    "[[.a.]]",
    "[[=a=]]",
    "[[:<:]]",
    "{0}",
    "{1,3}",
    "{,",
    "*?",
    "+?",
    "??",
    "[^",
    "[a-z]",
    "[\\d]",
    "\\B",
];
const SUBJ: &[char] = &['a', 'b', 'x', ' ', '\n', '1', 'é', '\u{1234}', '_', 'A'];
const CFLAGS: &[i32] = &[
    REG_ADVANCED,
    REG_EXTENDED,
    REG_BASIC,
    REG_QUOTE,
    REG_ICASE,
    REG_NOSUB,
    REG_EXPANDED,
    REG_NLSTOP,
    REG_NLANCH,
    REG_NEWLINE,
    REG_FAKE,
];

#[test]
fn never_panics() {
    let n: u64 = std::env::var("REGEX_FUZZ_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20000);
    let mut r = Rng(0x9e37_79b9_7f4a_7c15);
    let (mut ok, mut err) = (0, 0);
    for _ in 0..n {
        let p: String = (0..1 + r.below(10))
            .map(|_| PIECES[r.below(PIECES.len() as u64) as usize])
            .collect();
        let pat: Vec<Chr> = p.chars().map(|c| c as Chr).collect();
        let mut cflags = REG_ADVANCED & !(r.below(2) as i32 * REG_ADVF);
        for _ in 0..r.below(3) {
            cflags |= CFLAGS[r.below(CFLAGS.len() as u64) as usize];
        }
        if r.below(8) == 0 {
            cflags |= REG_BOSONLY;
        }
        if r.below(8) == 0 {
            cflags |= REG_EXPECT;
        }
        let re = match std::panic::catch_unwind(|| Regex::new(&pat, cflags)) {
            Ok(Ok(re)) => re,
            Ok(Err(_)) => {
                err += 1;
                continue;
            }
            Err(_) => panic!("compile panicked on {p:?} flags {cflags:o}"),
        };
        ok += 1;
        for _ in 0..3 {
            let s: Vec<Chr> = (0..r.below(12))
                .map(|_| SUBJ[r.below(SUBJ.len() as u64) as usize] as Chr)
                .collect();
            let eflags = [0, REG_NOTBOL, REG_NOTEOL, REG_SMALL][r.below(4) as usize];
            let start = r.below(s.len() as u64 + 2) as usize;
            let mut pm = vec![RegMatch::UNSET; r.below(re.nsub() as u64 + 3) as usize];
            let mut d = RegMatch::UNSET;
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                re.exec(&s, start, &mut pm, eflags, Some(&mut d))
            }));
            assert!(
                res.is_ok(),
                "exec panicked on {p:?} flags {cflags:o} subject {s:?}"
            );
        }
    }
    eprintln!("never_panics: {ok} compiled, {err} rejected");
    assert!(ok > 0 && err > 0);
}
