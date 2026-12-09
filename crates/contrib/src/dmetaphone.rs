//! contrib/fuzzystrmatch/dmetaphone.c: Double Metaphone (from the perl
//! module Text::old::DoubleMetaphone), with the C locale's ASCII upper-casing.

use ext::old::{Datum, Result};

struct Meta {
    /// the upper-cased word followed by five spaces
    s: Vec<u8>,
}

impl Meta {
    fn get(&self, pos: isize) -> u8 {
        if pos < 0 || pos as usize >= self.s.len() {
            0
        } else {
            self.s[pos as usize]
        }
    }

    fn vowel(&self, pos: isize) -> bool {
        matches!(self.get(pos), b'A' | b'E' | b'I' | b'O' | b'U' | b'Y')
    }

    fn slavo_germanic(&self) -> bool {
        let has = |t: &[u8]| self.s.windows(t.len()).any(|w| w == t);
        has(b"W") || has(b"K") || has(b"CZ") || has(b"WITZ")
    }

    /// `StringAt`: does any of `tests` match at `start` (compared over
    /// `len` bytes)?
    fn at(&self, start: isize, len: usize, tests: &[&str]) -> bool {
        if start < 0 || start as usize >= self.s.len() {
            return false;
        }
        let pos = &self.s[start as usize..];
        tests.iter().any(|t| {
            let t = &t.as_bytes()[..len.min(t.len())];
            !t.is_empty() && pos.starts_with(t)
        })
    }
}

/// `DoubleMetaphone`: (primary, secondary).
fn double_metaphone(str: &[u8]) -> (Vec<u8>, Vec<u8>) {
    // text_to_cstring: up to a NUL
    let str = &str[..str.iter().position(|&b| b == 0).unwrap_or(str.len())];
    let length = str.len() as isize;
    let last = length - 1;
    let mut o = str.to_ascii_uppercase();
    o.extend_from_slice(b"     ");
    let o = Meta { s: o };
    let mut p: Vec<u8> = Vec::new();
    let mut s: Vec<u8> = Vec::new();
    let mut cur: isize = 0;

    macro_rules! add {
        ($a:expr, $b:expr) => {{
            p.extend_from_slice($a.as_bytes());
            s.extend_from_slice($b.as_bytes());
        }};
        ($a:expr) => {
            add!($a, $a)
        };
    }

    if o.at(0, 2, &["GN", "KN", "PN", "WR", "PS"]) {
        cur += 1;
    }
    if o.get(0) == b'X' {
        add!("S");
        cur += 1;
    }

    while p.len() < 4 || s.len() < 4 {
        if cur >= length {
            break;
        }
        match o.get(cur) {
            b'A' | b'E' | b'I' | b'O' | b'U' | b'Y' => {
                if cur == 0 {
                    add!("A");
                }
                cur += 1;
            }
            b'B' => {
                add!("P");
                cur += if o.get(cur + 1) == b'B' { 2 } else { 1 };
            }
            0xc7 => {
                add!("S");
                cur += 1;
            }
            b'C' => 'c: {
                // various germanic
                if cur > 1
                    && !o.vowel(cur - 2)
                    && o.at(cur - 1, 3, &["ACH"])
                    && o.get(cur + 2) != b'I'
                    && (o.get(cur + 2) != b'E' || o.at(cur - 2, 6, &["BACHER", "MACHER"]))
                {
                    add!("K");
                    cur += 2;
                    break 'c;
                }
                if cur == 0 && o.at(cur, 6, &["CAESAR"]) {
                    add!("S");
                    cur += 2;
                    break 'c;
                }
                if o.at(cur, 4, &["CHIA"]) {
                    add!("K");
                    cur += 2;
                    break 'c;
                }
                if o.at(cur, 2, &["CH"]) {
                    if cur > 0 && o.at(cur, 4, &["CHAE"]) {
                        add!("K", "X");
                        cur += 2;
                        break 'c;
                    }
                    if cur == 0
                        && (o.at(cur + 1, 5, &["HARAC", "HARIS"])
                            || o.at(cur + 1, 3, &["HOR", "HYM", "HIA", "HEM"]))
                        && !o.at(0, 5, &["CHORE"])
                    {
                        add!("K");
                        cur += 2;
                        break 'c;
                    }
                    if o.at(0, 4, &["VAN ", "VON "])
                        || o.at(0, 3, &["SCH"])
                        || o.at(cur - 2, 6, &["ORCHES", "ARCHIT", "ORCHID"])
                        || o.at(cur + 2, 1, &["T", "S"])
                        || ((o.at(cur - 1, 1, &["A", "O", "U", "E"]) || cur == 0)
                            && o.at(
                                cur + 2,
                                1,
                                &["L", "R", "N", "M", "B", "H", "F", "V", "W", " "],
                            ))
                    {
                        add!("K");
                    } else if cur > 0 {
                        if o.at(0, 2, &["MC"]) {
                            add!("K");
                        } else {
                            add!("X", "K");
                        }
                    } else {
                        add!("X");
                    }
                    cur += 2;
                    break 'c;
                }
                if o.at(cur, 2, &["CZ"]) && !o.at(cur - 2, 4, &["WICZ"]) {
                    add!("S", "X");
                    cur += 2;
                    break 'c;
                }
                if o.at(cur + 1, 3, &["CIA"]) {
                    add!("X");
                    cur += 3;
                    break 'c;
                }
                if o.at(cur, 2, &["CC"]) && !(cur == 1 && o.get(0) == b'M') {
                    if o.at(cur + 2, 1, &["I", "E", "H"]) && !o.at(cur + 2, 2, &["HU"]) {
                        if (cur == 1 && o.get(cur - 1) == b'A')
                            || o.at(cur - 1, 5, &["UCCEE", "UCCES"])
                        {
                            add!("KS");
                        } else {
                            add!("X");
                        }
                        cur += 3;
                    } else {
                        add!("K");
                        cur += 2;
                    }
                    break 'c;
                }
                if o.at(cur, 2, &["CK", "CG", "CQ"]) {
                    add!("K");
                    cur += 2;
                    break 'c;
                }
                if o.at(cur, 2, &["CI", "CE", "CY"]) {
                    if o.at(cur, 3, &["CIO", "CIE", "CIA"]) {
                        add!("S", "X");
                    } else {
                        add!("S");
                    }
                    cur += 2;
                    break 'c;
                }
                add!("K");
                if o.at(cur + 1, 2, &[" C", " Q", " G"]) {
                    cur += 3;
                } else if o.at(cur + 1, 1, &["C", "K", "Q"]) && !o.at(cur + 1, 2, &["CE", "CI"]) {
                    cur += 2;
                } else {
                    cur += 1;
                }
            }
            b'D' => {
                if o.at(cur, 2, &["DG"]) {
                    if o.at(cur + 2, 1, &["I", "E", "Y"]) {
                        add!("J");
                        cur += 3;
                    } else {
                        add!("TK");
                        cur += 2;
                    }
                } else if o.at(cur, 2, &["DT", "DD"]) {
                    add!("T");
                    cur += 2;
                } else {
                    add!("T");
                    cur += 1;
                }
            }
            b'F' => {
                cur += if o.get(cur + 1) == b'F' { 2 } else { 1 };
                add!("F");
            }
            b'G' => 'g: {
                if o.get(cur + 1) == b'H' {
                    if cur > 0 && !o.vowel(cur - 1) {
                        add!("K");
                        cur += 2;
                        break 'g;
                    }
                    if cur < 3 && cur == 0 {
                        if o.get(cur + 2) == b'I' {
                            add!("J");
                        } else {
                            add!("K");
                        }
                        cur += 2;
                        break 'g;
                    }
                    if (cur > 1 && o.at(cur - 2, 1, &["B", "H", "D"]))
                        || (cur > 2 && o.at(cur - 3, 1, &["B", "H", "D"]))
                        || (cur > 3 && o.at(cur - 4, 1, &["B", "H"]))
                    {
                        cur += 2;
                    } else {
                        if cur > 2
                            && o.get(cur - 1) == b'U'
                            && o.at(cur - 3, 1, &["C", "G", "L", "R", "T"])
                        {
                            add!("F");
                        } else if cur > 0 && o.get(cur - 1) != b'I' {
                            add!("K");
                        }
                        cur += 2;
                    }
                    break 'g;
                }
                if o.get(cur + 1) == b'N' {
                    if cur == 1 && o.vowel(0) && !o.slavo_germanic() {
                        add!("KN", "N");
                    } else if !o.at(cur + 2, 2, &["EY"])
                        && o.get(cur + 1) != b'Y'
                        && !o.slavo_germanic()
                    {
                        add!("N", "KN");
                    } else {
                        add!("KN");
                    }
                    cur += 2;
                    break 'g;
                }
                if o.at(cur + 1, 2, &["LI"]) && !o.slavo_germanic() {
                    add!("KL", "L");
                    cur += 2;
                    break 'g;
                }
                if cur == 0
                    && (o.get(cur + 1) == b'Y'
                        || o.at(
                            cur + 1,
                            2,
                            &[
                                "ES", "EP", "EB", "EL", "EY", "IB", "IL", "IN", "IE", "EI", "ER",
                            ],
                        ))
                {
                    add!("K", "J");
                    cur += 2;
                    break 'g;
                }
                if (o.at(cur + 1, 2, &["ER"]) || o.get(cur + 1) == b'Y')
                    && !o.at(0, 6, &["DANGER", "RANGER", "MANGER"])
                    && !o.at(cur - 1, 1, &["E", "I"])
                    && !o.at(cur - 1, 3, &["RGY", "OGY"])
                {
                    add!("K", "J");
                    cur += 2;
                    break 'g;
                }
                if o.at(cur + 1, 1, &["E", "I", "Y"]) || o.at(cur - 1, 4, &["AGGI", "OGGI"]) {
                    if o.at(0, 4, &["VAN ", "VON "])
                        || o.at(0, 3, &["SCH"])
                        || o.at(cur + 1, 2, &["ET"])
                    {
                        add!("K");
                    } else if o.at(cur + 1, 4, &["IER "]) {
                        add!("J");
                    } else {
                        add!("J", "K");
                    }
                    cur += 2;
                    break 'g;
                }
                cur += if o.get(cur + 1) == b'G' { 2 } else { 1 };
                add!("K");
            }
            b'H' => {
                if (cur == 0 || o.vowel(cur - 1)) && o.vowel(cur + 1) {
                    add!("H");
                    cur += 2;
                } else {
                    cur += 1;
                }
            }
            b'J' => {
                if o.at(cur, 4, &["JOSE"]) || o.at(0, 4, &["SAN "]) {
                    if (cur == 0 && o.get(cur + 4) == b' ') || o.at(0, 4, &["SAN "]) {
                        add!("H");
                    } else {
                        add!("J", "H");
                    }
                    cur += 1;
                } else {
                    if cur == 0 && !o.at(cur, 4, &["JOSE"]) {
                        add!("J", "A");
                    } else if o.vowel(cur - 1)
                        && !o.slavo_germanic()
                        && (o.get(cur + 1) == b'A' || o.get(cur + 1) == b'O')
                    {
                        add!("J", "H");
                    } else if cur == last {
                        add!("J", "");
                    } else if !o.at(cur + 1, 1, &["L", "T", "K", "S", "N", "M", "B", "Z"])
                        && !o.at(cur - 1, 1, &["S", "K", "L"])
                    {
                        add!("J");
                    }
                    cur += if o.get(cur + 1) == b'J' { 2 } else { 1 };
                }
            }
            b'K' => {
                cur += if o.get(cur + 1) == b'K' { 2 } else { 1 };
                add!("K");
            }
            b'L' => {
                if o.get(cur + 1) == b'L' {
                    if (cur == length - 3 && o.at(cur - 1, 4, &["ILLO", "ILLA", "ALLE"]))
                        || ((o.at(last - 1, 2, &["AS", "OS"]) || o.at(last, 1, &["A", "O"]))
                            && o.at(cur - 1, 4, &["ALLE"]))
                    {
                        add!("L", "");
                        cur += 2;
                        continue;
                    }
                    cur += 2;
                } else {
                    cur += 1;
                }
                add!("L");
            }
            b'M' => {
                if (o.at(cur - 1, 3, &["UMB"]) && (cur + 1 == last || o.at(cur + 2, 2, &["ER"])))
                    || o.get(cur + 1) == b'M'
                {
                    cur += 2;
                } else {
                    cur += 1;
                }
                add!("M");
            }
            b'N' => {
                cur += if o.get(cur + 1) == b'N' { 2 } else { 1 };
                add!("N");
            }
            0xd1 => {
                cur += 1;
                add!("N");
            }
            b'P' => {
                if o.get(cur + 1) == b'H' {
                    add!("F");
                    cur += 2;
                } else {
                    cur += if o.at(cur + 1, 1, &["P", "B"]) { 2 } else { 1 };
                    add!("P");
                }
            }
            b'Q' => {
                cur += if o.get(cur + 1) == b'Q' { 2 } else { 1 };
                add!("K");
            }
            b'R' => {
                if cur == last
                    && !o.slavo_germanic()
                    && o.at(cur - 2, 2, &["IE"])
                    && !o.at(cur - 4, 2, &["ME", "MA"])
                {
                    add!("", "R");
                } else {
                    add!("R");
                }
                cur += if o.get(cur + 1) == b'R' { 2 } else { 1 };
            }
            b'S' => 's: {
                if o.at(cur - 1, 3, &["ISL", "YSL"]) {
                    cur += 1;
                    break 's;
                }
                if cur == 0 && o.at(cur, 5, &["SUGAR"]) {
                    add!("X", "S");
                    cur += 1;
                    break 's;
                }
                if o.at(cur, 2, &["SH"]) {
                    if o.at(cur + 1, 4, &["HEIM", "HOEK", "HOLM", "HOLZ"]) {
                        add!("S");
                    } else {
                        add!("X");
                    }
                    cur += 2;
                    break 's;
                }
                if o.at(cur, 3, &["SIO", "SIA"]) || o.at(cur, 4, &["SIAN"]) {
                    if !o.slavo_germanic() {
                        add!("S", "X");
                    } else {
                        add!("S");
                    }
                    cur += 3;
                    break 's;
                }
                if (cur == 0 && o.at(cur + 1, 1, &["M", "N", "L", "W"])) || o.at(cur + 1, 1, &["Z"])
                {
                    add!("S", "X");
                    cur += if o.at(cur + 1, 1, &["Z"]) { 2 } else { 1 };
                    break 's;
                }
                if o.at(cur, 2, &["SC"]) {
                    if o.get(cur + 2) == b'H' {
                        if o.at(cur + 3, 2, &["OO", "ER", "EN", "UY", "ED", "EM"]) {
                            if o.at(cur + 3, 2, &["ER", "EN"]) {
                                add!("X", "SK");
                            } else {
                                add!("SK");
                            }
                        } else if cur == 0 && !o.vowel(3) && o.get(3) != b'W' {
                            add!("X", "S");
                        } else {
                            add!("X");
                        }
                        cur += 3;
                        break 's;
                    }
                    if o.at(cur + 2, 1, &["I", "E", "Y"]) {
                        add!("S");
                    } else {
                        add!("SK");
                    }
                    cur += 3;
                    break 's;
                }
                if cur == last && o.at(cur - 2, 2, &["AI", "OI"]) {
                    add!("", "S");
                } else {
                    add!("S");
                }
                cur += if o.at(cur + 1, 1, &["S", "Z"]) { 2 } else { 1 };
            }
            b'T' => 't: {
                if o.at(cur, 4, &["TION"]) {
                    add!("X");
                    cur += 3;
                    break 't;
                }
                if o.at(cur, 3, &["TIA", "TCH"]) {
                    add!("X");
                    cur += 3;
                    break 't;
                }
                if o.at(cur, 2, &["TH"]) || o.at(cur, 3, &["TTH"]) {
                    if o.at(cur + 2, 2, &["OM", "AM"])
                        || o.at(0, 4, &["VAN ", "VON "])
                        || o.at(0, 3, &["SCH"])
                    {
                        add!("T");
                    } else {
                        add!("0", "T");
                    }
                    cur += 2;
                    break 't;
                }
                cur += if o.at(cur + 1, 1, &["T", "D"]) { 2 } else { 1 };
                add!("T");
            }
            b'V' => {
                cur += if o.get(cur + 1) == b'V' { 2 } else { 1 };
                add!("F");
            }
            b'W' => 'w: {
                if o.at(cur, 2, &["WR"]) {
                    add!("R");
                    cur += 2;
                    break 'w;
                }
                if cur == 0 && (o.vowel(cur + 1) || o.at(cur, 2, &["WH"])) {
                    if o.vowel(cur + 1) {
                        add!("A", "F");
                    } else {
                        add!("A");
                    }
                }
                if (cur == last && o.vowel(cur - 1))
                    || o.at(cur - 1, 5, &["EWSKI", "EWSKY", "OWSKI", "OWSKY"])
                    || o.at(0, 3, &["SCH"])
                {
                    add!("", "F");
                    cur += 1;
                    break 'w;
                }
                if o.at(cur, 4, &["WICZ", "WITZ"]) {
                    add!("TS", "FX");
                    cur += 4;
                    break 'w;
                }
                cur += 1;
            }
            b'X' => {
                if !(cur == last
                    && (o.at(cur - 3, 3, &["IAU", "EAU"]) || o.at(cur - 2, 2, &["AU", "OU"])))
                {
                    add!("KS");
                }
                cur += if o.at(cur + 1, 1, &["C", "X"]) { 2 } else { 1 };
            }
            b'Z' => {
                if o.get(cur + 1) == b'H' {
                    add!("J");
                    cur += 2;
                    continue;
                } else if o.at(cur + 1, 2, &["ZO", "ZI", "ZA"])
                    || (o.slavo_germanic() && cur > 0 && o.get(cur - 1) != b'T')
                {
                    add!("S", "TS");
                } else {
                    add!("S");
                }
                cur += if o.get(cur + 1) == b'Z' { 2 } else { 1 };
            }
            _ => cur += 1,
        }
    }
    p.truncate(4);
    s.truncate(4);
    (p, s)
}

pub fn dmetaphone(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_bytes(double_metaphone(a[0].as_bytes()).0))
}

pub fn dmetaphone_alt(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_bytes(double_metaphone(a[0].as_bytes()).1))
}
