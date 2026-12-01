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
        e.detail.unwrap().render(),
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
