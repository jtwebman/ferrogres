//! "regular expression is too complex" (REG_ETOOBIG) at the same sizes as
//! stock 19.0 for the deep-recursion shapes, measured on the reference
//! build (`select 'a' ~ <pattern>` with N the largest size that compiles).
//! Upstream's limit is the C stack (`max_stack_depth` 2MB); ours is the
//! NFA traversal depth (`nfa::MAX_DEPTH`; `findconstraintloop` has its
//! own), which binds first in all these.

use regex::*;

fn shape(i: usize, n: usize) -> String {
    match i {
        0 => "a".repeat(n),
        1 => format!("{}{}", "(".repeat(n), ")".repeat(n)),
        2 => format!("{}a{}", "(?:".repeat(n), ")".repeat(n)),
        3 => "(a)".repeat(n),
        4 => "(a)?".repeat(n),
        5 => "(?:a)".repeat(n),
        6 => "a*".repeat(n),
        7 => "(?=a)".repeat(n),
        _ => unreachable!(),
    }
}

/// Largest N that compiles in stock, per shape.
const STOCK_OK: [usize; 8] = [26119, 5224, 6529, 8706, 1542, 5223, 1542, 18652];

fn compiles(p: &str) -> bool {
    let p: Vec<Chr> = p.chars().map(|c| c as Chr).collect();
    match Regex::new(&p, REG_ADVANCED) {
        Ok(_) => true,
        Err(Error::ETooBig) => false,
        Err(e) => panic!("{e:?}"),
    }
}

fn check(i: usize) {
    let ok = STOCK_OK[i];
    assert!(compiles(&shape(i, ok)), "shape {i} should compile at {ok}");
    assert!(
        !compiles(&shape(i, ok + 1)),
        "shape {i} should be too complex at {}",
        ok + 1
    );
}

#[test]
fn same_limits_as_stock() {
    for i in [0, 2, 5, 7] {
        check(i);
    }
}

/// Deep capture trees (one NFA copy per node) and `(a)?`/`a*` chains
/// (O(N^2) arcs) take minutes in debug builds; run with `--release
/// --ignored`.
#[test]
#[ignore]
fn same_limits_as_stock_slow() {
    for i in [1, 3, 4, 6] {
        check(i);
    }
}

/// Deep recursion in matching (dissecting a long capture chain, nested
/// lookarounds) must not overflow a 2MB thread stack.
#[test]
fn deep_matches_fit_small_stacks() {
    let run = || {
        let chrs = |s: &str| -> Vec<Chr> { s.chars().map(|c| c as Chr).collect() };
        let n = 400;
        let re = Regex::new(&chrs(&"(a)".repeat(n)), REG_ADVANCED).unwrap();
        let mut pm = vec![RegMatch::UNSET; n + 1];
        assert!(re.exec(&chrs(&"a".repeat(n)), 0, &mut pm, 0, None).unwrap());
        assert_eq!(
            pm[n],
            RegMatch {
                so: n as i64 - 1,
                eo: n as i64
            }
        );
        let nested = format!("{}a{}", "(?=".repeat(300), ")".repeat(300));
        let re = Regex::new(&chrs(&format!("x{nested}a")), REG_ADVANCED).unwrap();
        assert!(re.is_match(&chrs("xa")).unwrap());
        let re = Regex::new(
            &chrs(&format!("{}a{}", "(".repeat(300), ")".repeat(300))),
            REG_ADVANCED,
        )
        .unwrap();
        let mut pm = vec![RegMatch::UNSET; 301];
        assert!(re.exec(&chrs("ba"), 0, &mut pm, 0, None).unwrap());
        assert_eq!(pm[300], RegMatch { so: 1, eo: 2 });
    };
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap();
}
