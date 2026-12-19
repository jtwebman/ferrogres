use super::*;

fn n(s: &str) -> Vec<u8> {
    numeric_in(s, -1).unwrap()
}
fn out(r: Result<Vec<u8>>) -> String {
    match r {
        Ok(b) => numeric_out(&b),
        Err(e) => format!("ERROR: {}", e.message.render()),
    }
}

#[test]
fn storage_bytes() {
    // Values checked against stock numeric_send / pg_column bytes.
    assert_eq!(n("0"), [0x00, 0x80]);
    assert_eq!(n("NaN"), [0x00, 0xC0]);
    assert_eq!(n("-1.50"), [0x00, 0xA1, 0x01, 0x00, 0x88, 0x13]);
    // dscale > 63 forces the long header
    let long = n(&format!("1.{}", "0".repeat(64)));
    assert_eq!(&long[..4], &[64, 0, 0, 0]);
    assert_eq!(numeric_send(&n("Infinity")), [0, 0, 0, 0, 0xd0, 0, 0, 0x20]);
}

#[test]
fn basic_values() {
    assert_eq!(out(Ok(n(" 12_000.123_456 "))), "12000.123456");
    assert_eq!(out(Ok(n("0x1eF"))), "495");
    assert_eq!(out(Ok(n(".000_000_000_123e1_0"))), "1.23");
    assert_eq!(out(numeric_div(&n("1"), &n("3"))), "0.33333333333333333333");
    assert_eq!(out(numeric_sqrt(&n("2"))), "1.414213562373095");
    assert_eq!(out(numeric_round(&n("-5.5"), 0)), "-6");
    assert_eq!(
        out(numeric_in("1.5", make_numeric_typmod(1, 0).unwrap())),
        "2"
    );
    let e = numeric_in("1234.567", make_numeric_typmod(7, 4).unwrap()).unwrap_err();
    assert_eq!(
        e.detail.clone().unwrap().render(),
        "A field with precision 7, scale 4 must round to an absolute value less than 10^3."
    );
    assert_eq!(hash_numeric(&n("0")), -1);
    assert_eq!(hash_numeric(&n("1.0")), hash_numeric(&n("1")));
}

#[test]
fn aggregates() {
    let o = |r: Result<Option<Vec<u8>>>| r.unwrap().map(|b| numeric_out(&b));
    let mut a = NumericAggState::new(true);
    let mut b = NumericAggState::new(true);
    for v in ["1.5", "2", "-3.25"] {
        a.accum(&n(v));
    }
    b.accum_i64(10);
    a.combine(&b);
    assert_eq!(o(a.sum()).unwrap(), "10.25");
    assert_eq!(o(a.avg()).unwrap(), "2.5625000000000000");
    // Removing the only input with the max dscale fails (moving aggregates
    // then restart); others can go.
    assert!(!a.discard(&n("-3.25")));
    assert!(a.discard(&n("2")));
    assert_eq!(o(NumericAggState::new(false).sum()), None);
    let mut s = NumericAggState::new(true);
    s.accum(&n("NaN"));
    assert_eq!(o(s.variance(false)).unwrap(), "NaN");
    assert_eq!(o(s.variance(true)), None);
}

#[test]
fn sum_accum_matches_add() {
    // Mixed scales, signs, zeros and carries across digit buckets; the
    // bucket sum must equal folding numeric_add, also when combined,
    // serialized and with values discarded.
    let mut x = 0x9e3779b97f4a7c15u64;
    let mut vals = Vec::new();
    for i in 0..3000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let s = match i % 7 {
            0 => format!("{}.{:04}", x % 100000, x % 10000),
            1 => format!("-{}", x % 1_000_000_000_000),
            2 => "9999.9999".to_string(),
            3 => format!("0.{:010}", x % 10_000_000_000),
            4 => format!("-{}.{}", x % 99_999_999, x % 7),
            5 => "0.000".to_string(),
            _ => format!("{}e{}", x % 1000, (x % 40) as i64 - 20),
        };
        vals.push(n(&s));
    }
    let mut st = NumericAggState::new(false);
    let (mut a, mut b) = (NumericAggState::new(false), NumericAggState::new(false));
    let mut sum = n("0");
    for (i, v) in vals.iter().enumerate() {
        st.accum(v);
        if i % 2 == 0 {
            a.accum(v)
        } else {
            b.accum(v)
        }
        sum = numeric_add(&sum, v).unwrap();
        if i % 500 == 499 {
            assert_eq!(st.sum().unwrap().unwrap(), sum, "after {i}");
        }
    }
    let ser = NumericAggState::deserialize(&b.serialize().unwrap());
    a.combine(&ser);
    assert_eq!(a.sum().unwrap().unwrap(), sum);
    let cnt = make_result(&Var::from_i64(vals.len() as i64)).unwrap();
    assert_eq!(st.avg().unwrap().unwrap(), numeric_div(&sum, &cnt).unwrap());
    for v in &vals[..1000] {
        st.discard(v);
        sum = numeric_sub(&sum, v).unwrap();
    }
    assert_eq!(st.sum().unwrap().unwrap(), sum);
    // all negative: the sum's sign comes from the buckets
    let mut neg = NumericAggState::new(false);
    for s in ["-0.5", "-9999.9999", "-1e8", "0.25"] {
        neg.accum(&n(s));
    }
    assert_eq!(out(Ok(neg.sum().unwrap().unwrap())), "-100010000.2499");
    let mut z = NumericAggState::new(false);
    z.accum(&n("0.00"));
    z.accum(&n("-0.000"));
    assert_eq!(out(Ok(z.sum().unwrap().unwrap())), "0.000");
}

#[test]
fn int_sum_folds_into_digits() {
    // accum_i64's i128 sum, mixed with numeric inputs, discards and combine.
    let mut a = NumericAggState::new(false);
    for v in [i64::MAX, i64::MAX, i64::MIN, -5] {
        a.accum_i64(v);
    }
    assert_eq!(out(Ok(a.sum().unwrap().unwrap())), "9223372036854775801");
    a.accum(&n("0.5"));
    assert!(a.discard(&n("2")));
    let mut b = NumericAggState::new(false);
    b.accum_i64(-10);
    a.combine(&NumericAggState::deserialize(&b.serialize().unwrap()));
    assert_eq!(out(Ok(a.sum().unwrap().unwrap())), "9223372036854775789.5");
}

#[test]
fn small_paths_match_var() {
    // numeric_add/sub/mul's i128 path against the var routines.
    let mut x = 0x2545f4914f6cdd1du64;
    let mut vals = vec![
        n("0"),
        n("0.000"),
        n("-0.5"),
        n("1e30"),
        n("99999999999999999999999999999999.9999"),
    ];
    for i in 0..400 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let digits = x.to_string();
        let len = 1 + (x % 19) as usize;
        let exp = (x >> 20) as i64 % 60 - 30;
        let sign = if i % 3 == 0 { "-" } else { "" };
        vals.push(n(&format!(
            "{sign}{}e{exp}",
            &digits[..len.min(digits.len())]
        )));
    }
    for (i, a) in vals.iter().enumerate() {
        for b in vals.iter().skip(i % 7).step_by(7) {
            let (va, vb) = (num(a).var(), num(b).var());
            assert_eq!(
                numeric_add(a, b).unwrap(),
                make_result(&add_var(&va, &vb)).unwrap()
            );
            assert_eq!(
                numeric_sub(a, b).unwrap(),
                make_result(&sub_var(&va, &vb)).unwrap()
            );
            let r = mul_var(&va, &vb, va.dscale + vb.dscale);
            assert_eq!(numeric_mul(a, b).ok(), make_result(&r).ok());
        }
    }
}

#[test]
fn small_num_chains_match_packed_steps() {
    // The executor's `(a - b) * c` / `(a + b) * c` without packing in
    // between (SmallNum, general call on the packed operands when a step
    // returns None) against packing after each step: same bytes, same
    // errors. Includes exponents near the format limits.
    let mut vals = test_values();
    for s in [
        "1e4000",
        "-1e4000",
        "1e-4000",
        "1e131000",
        "1e-16000",
        "99999999e3990",
    ] {
        vals.push(n(s));
    }
    let of = |b: &[u8]| SmallNum::of(b);
    let dbg = |r: Result<Vec<u8>>| r.map_err(|e| format!("{e:?}"));
    type Op = fn(SmallNum, SmallNum) -> Option<SmallNum>;
    type Gen = fn(&[u8], &[u8]) -> Result<Vec<u8>>;
    let ops: [(Op, Gen); 3] = [
        (SmallNum::checked_add, numeric_add),
        (SmallNum::checked_sub, numeric_sub),
        (SmallNum::checked_mul, numeric_mul),
    ];
    for (i, a) in vals.iter().enumerate().step_by(3) {
        for (j, b) in vals.iter().enumerate().step_by(5) {
            let c = &vals[(i * 7 + j) % vals.len()];
            for (k, &(op1, gen1)) in ops.iter().enumerate() {
                let (op2, gen2) = ops[(k + i) % 3];
                let want = gen1(a, b).and_then(|t| gen2(&t, c));
                let step = match (of(a), of(b)) {
                    (Some(x), Some(y)) => op1(x, y),
                    _ => None,
                };
                let got = match step {
                    Some(t) => match (op2(t, of(c).unwrap_or(t)), of(c)) {
                        (Some(r), Some(_)) => r.pack::<Vec<u8>>(),
                        _ => t.pack::<Vec<u8>>().and_then(|t| gen2(&t, c)),
                    },
                    None => gen1(a, b).and_then(|t| gen2(&t, c)),
                };
                assert_eq!(
                    dbg(got),
                    dbg(want),
                    "{} {} {}",
                    numeric_out(a),
                    numeric_out(b),
                    numeric_out(c)
                );
            }
        }
    }
}

#[test]
fn small_sum_matches_digit_sum() {
    // accum's i128 sum (with overflow into the digit buckets, mixed with
    // accum_i64, combine and discard) against the digit buckets alone.
    let mut vals = test_values();
    for s in [
        "1e30",
        "-1e-30",
        "99999999999999999999999999.5",
        "1e4000",
        "0.00000000000000000000000000000001",
    ] {
        vals.push(n(s));
    }
    let mut fast = NumericAggState::new(false);
    let mut slow = NumericAggState::new(false);
    for (i, v) in vals.iter().cycle().take(5000).enumerate() {
        fast.accum(v);
        let x = num(v);
        if x.is_special() {
            slow.accum(v);
        } else {
            slow.accum_var(&x.var());
        }
        if i % 997 == 0 {
            fast.accum_i64(i64::MAX - i as i64);
            slow.accum_var(&Var::from_i64(i64::MAX - i as i64));
        }
        if i % 1000 == 999 {
            assert_eq!(
                fast.serialize().unwrap(),
                slow.serialize().unwrap(),
                "after {i}"
            );
        }
    }
    assert!(fast.discard(&n("1e30")));
    assert!(slow.discard(&n("1e30")));
    let half = NumericAggState::deserialize(&fast.serialize().unwrap());
    fast.combine(&half);
    slow.combine(&half);
    assert_eq!(fast.sum().unwrap(), slow.sum().unwrap());
    assert_eq!(fast.avg().unwrap(), slow.avg().unwrap());
    // finite values only, no overflow: the whole sum in the i128
    let (mut f, mut s) = (NumericAggState::new(false), NumericAggState::new(false));
    for v in test_values().iter().filter(|v| !num(v).is_special()) {
        f.accum(v);
        s.accum_var(&num(v).var());
    }
    assert_eq!(f.sum().unwrap(), s.sum().unwrap());
    assert_eq!(f.avg().unwrap(), s.avg().unwrap());
}

/// The previous numeric_cmp (digits decoded into a buffer), kept as the reference.
fn cmp_ref(a: &[u8], b: &[u8]) -> Ordering {
    let (x, y) = (num(a), num(b));
    let r = if x.is_special() || y.is_special() {
        let rank = |n: Num| {
            if n.is_nan() {
                3
            } else if n.is_pinf() {
                2
            } else if n.is_ninf() {
                0
            } else {
                1
            }
        };
        rank(x) - rank(y)
    } else {
        var::cmp_var_common(
            &x.digits(),
            x.weight(),
            x.sign(),
            &y.digits(),
            y.weight(),
            y.sign(),
        )
    };
    r.cmp(&0)
}

fn test_values() -> Vec<Vec<u8>> {
    let mut seed = 0x9E3779B97F4A7C15u64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut v: Vec<String> = [
        "NaN",
        "Infinity",
        "-Infinity",
        "0",
        "0.00",
        "1",
        "1.0",
        "1.00",
        "-1",
        "-1.00",
        "0.0001",
        "10000",
        "9999.9999",
        "-0.0001",
        "100000000",
        "0.00000001",
        "1e100",
        "-1e100",
        "1e-100",
    ]
    .map(String::from)
    .to_vec();
    for _ in 0..400 {
        let ip = rnd() % 5;
        let int: String = (0..ip)
            .map(|_| char::from(b'0' + (rnd() % 10) as u8))
            .collect();
        let fp = rnd() % 9;
        let fr: String = (0..fp)
            .map(|_| char::from(b'0' + (rnd() % 3) as u8))
            .collect();
        let sign = if rnd() % 2 == 0 { "-" } else { "" };
        let int = if int.is_empty() { "0".into() } else { int };
        v.push(if fr.is_empty() {
            format!("{sign}{int}")
        } else {
            format!("{sign}{int}.{fr}")
        });
    }
    let mut out: Vec<Vec<u8>> = v.iter().map(|s| n(s)).collect();
    out.push(n(&format!("1.{}", "0".repeat(70)))); // long header
    out.push(n(&format!("-1.{}5", "0".repeat(70))));
    out
}

#[test]
fn cmp_matches_reference() {
    let vals = test_values();
    for a in &vals {
        for b in &vals {
            assert_eq!(
                numeric_cmp(a, b),
                cmp_ref(a, b),
                "{} vs {}",
                numeric_out(a),
                numeric_out(b)
            );
        }
    }
    assert_eq!(numeric_cmp(&n("1.0"), &n("1.00")), Ordering::Equal);
}

#[test]
fn arith_matches_var_path() {
    let vals = test_values();
    for a in vals.iter().step_by(3) {
        for b in vals.iter().step_by(2) {
            let (x, y) = (num(a), num(b));
            if x.is_special() || y.is_special() {
                continue;
            }
            assert_eq!(
                numeric_add(a, b).unwrap(),
                make_result(&add_var(&x.var(), &y.var())).unwrap()
            );
            assert_eq!(
                numeric_sub(a, b).unwrap(),
                make_result(&sub_var(&x.var(), &y.var())).unwrap()
            );
            let (v1, v2) = (x.var(), y.var());
            let mut r = mul_var(&v1, &v2, v1.dscale + v2.dscale);
            if r.dscale > NUMERIC_DSCALE_MASK as i32 {
                round_var(&mut r, NUMERIC_DSCALE_MASK as i32);
            }
            assert_eq!(numeric_mul(a, b).unwrap(), make_result(&r).unwrap());
        }
    }
}

#[test]
#[ignore]
fn bench_numeric_ns_per_op() {
    use std::hint::black_box;
    use std::time::Instant;
    let (a, b) = (n("0.06"), n("0.05"));
    let (c, d) = (n("12345.67"), n("0.04"));
    let t = |name: &str, f: &dyn Fn() -> usize| {
        let it = 5_000_000;
        let s = Instant::now();
        let mut acc = 0;
        for _ in 0..it {
            acc += f();
        }
        black_box(acc);
        println!(
            "{name}: {:.1} ns/op",
            s.elapsed().as_nanos() as f64 / it as f64
        );
    };
    t("cmp", &|| {
        numeric_cmp(black_box(&a), black_box(&b)) as usize
    });
    t("cmp_ref", &|| {
        cmp_ref(black_box(&a), black_box(&b)) as usize
    });
    t("add", &|| {
        numeric_add(black_box(&c), black_box(&d)).unwrap().len()
    });
    t("mul", &|| {
        numeric_mul(black_box(&c), black_box(&d)).unwrap().len()
    });
}

#[test]
fn plain_in_matches_general() {
    let mut cases: Vec<String> = [
        "0",
        "-0",
        "+0",
        "0.00",
        "-0.000",
        "00012",
        "5.",
        ".5",
        "-.5",
        "+.05",
        "0.04",
        "21168.23",
        "17",
        "-1.50",
        "1234",
        "12345",
        "99999999.9999",
        "123456789012345",
        "1234567890123456",
        "0.000000000000001",
        "100000000",
        "1.0000",
        "1.00000",
        "-9999.99990",
        ".",
        "-",
        "+",
        "",
        "1..2",
        "1.2.3",
        " 1",
        "1 ",
        "1e5",
        "1_000",
        "0x10",
        "NaN",
        "inf",
        "--1",
        "1-",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for i in 0..2000u64 {
        // pseudo-random digit strings with a point somewhere
        let x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 7;
        let digits = format!("{x}");
        let len = 1 + (i as usize % digits.len().min(16));
        let mut s = digits[..len].to_string();
        let dp = (i as usize / 7) % (len + 2);
        if dp <= len {
            s.insert(dp, '.');
        }
        if i % 3 == 0 {
            s.insert(0, '-');
        }
        cases.push(s);
    }
    for s in &cases {
        let fast: Option<Vec<u8>> = plain_numeric_in(s.as_bytes(), -1);
        let general = numeric_in_general(s, -1);
        match (fast, general) {
            (Some(f), Ok(g)) => assert_eq!(f, g, "{s}"),
            (Some(f), Err(_)) => panic!("{s}: fast {f:?}, general error"),
            (None, _) => {}
        }
    }
    assert!(plain_numeric_in::<Vec<u8>>(b"21168.23", -1).is_some());
    assert!(plain_numeric_in::<Vec<u8>>(b"1.5", make_numeric_typmod(5, 2).unwrap()).is_none());
}
