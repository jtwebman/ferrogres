//! "regular expression is too complex" (REG_ETOOBIG) at the same sizes as
//! stock 19.0 for the deep-recursion shapes, measured on the reference
//! build (`select 'a' ~ <pattern>` with N the largest size that compiles).
//! Upstream's limit is the C stack (`max_stack_depth` 2MB); ours is the
//! NFA traversal depth `nfa::MAX_DEPTH`, which binds first in all these.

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

#[test]
#[ignore]
fn probe() {
    for (i, &ok) in STOCK_OK.iter().enumerate() {
        let (mut lo, mut hi) = (1, ok * 2);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if compiles(&shape(i, mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        eprintln!("shape {i}: ours ok at {lo} (stock {ok})");
    }
}
