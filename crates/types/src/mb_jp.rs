//! Direct EUC_JP <-> SJIS conversion, not through UTF8 (it differs for the
//! user-defined and IBM extension characters).
// matches src/backend/utils/mb/conversion_procs/euc_jp_and_sjis/euc_jp_and_sjis.c

use crate::mb::{invalid, verify_char};
use crate::mb_ibmkanji::IBMKANJI;
use errors::PgError;

const PGSJISALTCODE: u16 = 0x81ac;
const PGEUCALTCODE: u16 = 0xa2ae;

/// Bytes consumed, output, and the error raised without noError.
pub(crate) type Step = (usize, Vec<u8>, Option<PgError>);

/// The second byte of a JIS X 0208 row pair in SJIS / the inverse mapping.
fn sjis_trail(c1: i32, c2: i32) -> u8 {
    (c2 - if c1 & 1 != 0 {
        if c2 < 0xe0 { 0x61 } else { 0x60 }
    } else {
        2
    }) as u8
}

fn sjis_lead(c1: i32, add: i32) -> u8 {
    (((c1 - 0xa1) >> 1) + if c1 < 0xdf { 0x81 } else { 0xc1 } + add) as u8
}

/// `euc_jp2sjis`.
pub(crate) fn euc_jp_to_sjis(euc: &[u8]) -> Step {
    let mut out = Vec::with_capacity(euc.len());
    let mut p = 0;
    while p < euc.len() {
        let c1 = euc[p];
        if c1 < 0x80 {
            if c1 == 0 {
                return (p, out, Some(invalid("EUC_JP", &euc[p..])));
            }
            out.push(c1);
            p += 1;
            continue;
        }
        let Some(l) = verify_char("EUC_JP", &euc[p..]) else {
            return (p, out, Some(invalid("EUC_JP", &euc[p..])));
        };
        let e = &euc[p..];
        if c1 == 0x8e {
            out.push(e[1]);
        } else if c1 == 0x8f {
            let (mut c1, c2) = (e[1] as i32, e[2] as i32);
            let k = c1 << 8 | c2;
            if k >= 0xf5a1 {
                c1 -= 0x54;
                out.push(sjis_lead(c1, 0x74));
                out.push(sjis_trail(c1, c2));
            } else {
                // IBM kanji
                let sj = IBMKANJI
                    .iter()
                    .find(|r| r.2 & 0xffff == k as u32)
                    .map_or(PGSJISALTCODE, |r| r.1);
                out.extend_from_slice(&sj.to_be_bytes());
            }
        } else {
            let (mut c1, c2) = (c1 as i32, e[1] as i32);
            if (c1 << 8 | c2) >= 0xf5a1 {
                c1 -= 0x54;
                out.push(sjis_lead(c1, 0x6f));
            } else {
                out.push(sjis_lead(c1, 0));
            }
            out.push(sjis_trail(c1, c2));
        }
        p += l;
    }
    (p, out, None)
}

/// `sjis2euc_jp`.
pub(crate) fn sjis_to_euc_jp(sjis: &[u8]) -> Step {
    let mut out = Vec::with_capacity(sjis.len() * 2);
    let mut p = 0;
    while p < sjis.len() {
        let c1 = sjis[p];
        if c1 < 0x80 {
            if c1 == 0 {
                return (p, out, Some(invalid("SJIS", &sjis[p..])));
            }
            out.push(c1);
            p += 1;
            continue;
        }
        let Some(l) = verify_char("SJIS", &sjis[p..]) else {
            return (p, out, Some(invalid("SJIS", &sjis[p..])));
        };
        if (0xa1..=0xdf).contains(&c1) {
            out.extend([0x8e, c1]);
        } else {
            let (mut c1, mut c2) = (c1 as i32, sjis[p + 1] as i32);
            let mut k = c1 << 8 | c2;
            if (0xed40..0xf040).contains(&k) {
                // NEC selection IBM kanji (no early exit, as upstream)
                for r in IBMKANJI {
                    if r.0 as i32 == k {
                        k = r.1 as i32;
                        c1 = (k >> 8) & 0xff;
                        c2 = k & 0xff;
                    }
                }
            }
            let tail = |c1: i32, c2: i32, base: i32, out: &mut Vec<u8>| {
                out.push((((c1 & 0x3f) << 1) + base + (c2 > 0x9e) as i32) as u8);
                out.push((c2 + if c2 > 0x9e { 2 } else { 0x60 } + (c2 < 0x80) as i32) as u8);
            };
            if k < 0xeb3f {
                tail(c1, c2, 0x9f, &mut out);
            } else if (0xeb40..0xf040).contains(&k) || (0xfc4c..=0xfcfc).contains(&k) {
                out.extend_from_slice(&PGEUCALTCODE.to_be_bytes());
            } else if (0xf040..0xf540).contains(&k) {
                tail(c1 - 0x6f, c2, 0xf3, &mut out);
            } else if (0xf540..0xfa40).contains(&k) {
                out.push(0x8f);
                tail(c1 - 0x74, c2, 0xf3, &mut out);
            } else if k >= 0xfa40 {
                // IBM kanji to X0208 and X0212 (no early exit, as upstream)
                for r in IBMKANJI {
                    if r.1 as i32 == k {
                        let e = r.2;
                        if e >= 0x8f0000 {
                            out.extend([
                                0x8f,
                                0x80 | (e >> 8 & 0xff) as u8,
                                0x80 | (e & 0xff) as u8,
                            ]);
                        } else {
                            out.extend([0x80 | (e >> 8) as u8, 0x80 | (e & 0xff) as u8]);
                        }
                    }
                }
            }
        }
        p += l;
    }
    (p, out, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        // あ, hankaku ｱ, kanji 漢
        let euc = b"\xa4\xa2\x8e\xb1\xb4\xc1";
        let sj = euc_jp_to_sjis(euc).1;
        assert_eq!(sj, b"\x82\xa0\xb1\x8a\xbf");
        assert_eq!(sjis_to_euc_jp(&sj).1, euc);
        // JIS X 0212 'é' has no SJIS: geta mark
        assert_eq!(euc_jp_to_sjis(b"\x8f\xab\xb1").1, b"\x81\xac");
        assert!(sjis_to_euc_jp(b"\x82").2.is_some());
    }
}
