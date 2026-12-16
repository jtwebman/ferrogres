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
