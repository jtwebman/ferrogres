//! SP-GiST inet_ops: a prefix tree over network addresses
//! (src/backend/utils/adt/network_spgist.c). Inner tuples either split by
//! address family (2 nodes, no prefix) or by prefix (4 nodes: next address
//! bit, and whether the value's mask is longer than the prefix).

use crate::network::{Inet, PGSQL_AF_INET, bitncmp, bitncommon, cidr_set_masklen};
use crate::spgist::{
    Choose, ChooseIn, Config, InnerIn, InnerNode, Key, LeafIn, LeafOut, PickSplit, SpgOpclass,
    SpgType,
};
use crate::{Datum, Result};

// stratnum.h
const EQ: u16 = 18;
const NE: u16 = 19;
const LT: u16 = 20;
const LE: u16 = 21;
const GT: u16 = 22;
const GE: u16 = 23;
const SUB: u16 = 24;
const SUB_EQ: u16 = 25;
const SUPER: u16 = 26;
const SUPER_EQ: u16 = 27;

const CIDR: SpgType = SpgType {
    len: -1,
    byval: false,
    short: false,
};

fn inet(d: &Datum) -> Inet {
    Inet::from_bytes(d.as_bytes())
}

fn maxbits(i: &Inet) -> i32 {
    if i.family == PGSQL_AF_INET { 32 } else { 128 }
}

/// `cidr_set_masklen_internal`.
fn masked(i: &Inet, bits: i32) -> Result<Datum> {
    Ok(Datum::from_bytes(cidr_set_masklen(&i.to_bytes(), bits)?))
}

/// `inet_spg_node_number`.
fn node_number(v: &Inet, commonbits: i32) -> usize {
    let mut n = 0;
    if commonbits < maxbits(v) && v.addr[commonbits as usize / 8] & (1 << (7 - commonbits % 8)) != 0
    {
        n |= 1;
    }
    if commonbits < v.bits as i32 {
        n |= 2;
    }
    n
}

fn nextbit(a: &Inet, commonbits: i32) -> bool {
    a.addr[commonbits as usize / 8] & (1 << (7 - commonbits % 8)) != 0
}

/// `inet_spg_consistent_bitmap`: node bitmap at a 4-way inner tuple, or 0/1
/// at a leaf.
fn consistent_bitmap(prefix: &Inet, keys: &[Key], leaf: bool) -> u32 {
    let mut bitmap: u32 = if leaf { 1 } else { 0b1111 };
    let commonbits = prefix.bits as i32;
    for k in keys {
        let arg = inet(&k.arg);
        let (s, abits) = (k.strategy, arg.bits as i32);
        if arg.family != prefix.family {
            match s {
                LT | LE => {
                    if arg.family < prefix.family {
                        bitmap = 0;
                    }
                }
                GE | GT => {
                    if arg.family > prefix.family {
                        bitmap = 0;
                    }
                }
                NE => {}
                _ => bitmap = 0,
            }
            if bitmap == 0 {
                break;
            }
            continue;
        }
        // Check 1: network bit count
        match s {
            SUB => {
                if commonbits <= abits {
                    bitmap &= 0b1100;
                }
            }
            SUB_EQ => {
                if commonbits < abits {
                    bitmap &= 0b1100;
                }
            }
            SUPER => {
                if commonbits == abits - 1 {
                    bitmap &= 0b0011;
                } else if commonbits >= abits {
                    bitmap = 0;
                }
            }
            SUPER_EQ => {
                if commonbits == abits {
                    bitmap &= 0b0011;
                } else if commonbits > abits {
                    bitmap = 0;
                }
            }
            EQ => {
                if commonbits < abits {
                    bitmap &= 0b1100;
                } else if commonbits == abits {
                    bitmap &= 0b0011;
                } else {
                    bitmap = 0;
                }
            }
            _ => {}
        }
        if bitmap == 0 {
            break;
        }
        // Check 2: common network bits
        let order = bitncmp(&prefix.addr, &arg.addr, commonbits.min(abits));
        if order != 0 {
            match s {
                LT | LE => {
                    if order > 0 {
                        bitmap = 0;
                    }
                }
                GE | GT => {
                    if order < 0 {
                        bitmap = 0;
                    }
                }
                NE => {}
                _ => bitmap = 0,
            }
            if bitmap == 0 {
                break;
            }
            continue;
        }
        // Check 3: next network bit
        if bitmap & 0b1100 != 0 && commonbits < abits {
            let nb = nextbit(&arg, commonbits);
            match s {
                LT | LE => {
                    if !nb {
                        bitmap &= 0b0111;
                    }
                }
                GE | GT => {
                    if nb {
                        bitmap &= 0b1011;
                    }
                }
                NE => {}
                _ => bitmap &= if nb { 0b1011 } else { 0b0111 },
            }
            if bitmap == 0 {
                break;
            }
        }
        if !(EQ..=GE).contains(&s) {
            continue;
        }
        // Check 4: network bit count
        match s {
            LT | LE => {
                if commonbits == abits {
                    bitmap &= 0b0011;
                } else if commonbits > abits {
                    bitmap = 0;
                }
            }
            GE | GT if commonbits < abits => bitmap &= 0b1100,
            _ => {}
        }
        if bitmap == 0 {
            break;
        }
        if commonbits != abits {
            continue;
        }
        // Check 5: next host bit
        if !leaf && bitmap & 0b0011 != 0 && commonbits < maxbits(&arg) {
            let nb = nextbit(&arg, commonbits);
            match s {
                LT | LE => {
                    if !nb {
                        bitmap &= 0b1101;
                    }
                }
                GE | GT => {
                    if nb {
                        bitmap &= 0b1110;
                    }
                }
                NE => {}
                _ => bitmap &= if nb { 0b1110 } else { 0b1101 },
            }
            if bitmap == 0 {
                break;
            }
        }
        // Check 6: whole address
        if leaf {
            let order = bitncmp(&prefix.addr, &arg.addr, maxbits(prefix));
            let fail = match s {
                LT => order >= 0,
                LE => order > 0,
                EQ => order != 0,
                GE => order < 0,
                GT => order <= 0,
                NE => order == 0,
                _ => false,
            };
            if fail {
                bitmap = 0;
                break;
            }
        }
    }
    bitmap
}

pub struct InetOps;

impl SpgOpclass for InetOps {
    fn config(&self) -> Config {
        Config {
            prefix: Some(CIDR),
            label: None,
            leaf_type: None,
            can_return: true,
            long_values_ok: false,
        }
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        let val = inet(i.datum);
        let Some(p) = i.prefix else {
            return Ok(Choose::Match {
                node: usize::from(val.family != PGSQL_AF_INET),
                level_add: 0,
                rest: i.datum.clone(),
            });
        };
        let prefix = inet(p);
        let mut commonbits = prefix.bits as i32;
        if val.family != prefix.family {
            return Ok(Choose::Split {
                prefix_prefix: None,
                prefix_labels: None,
                prefix_nnodes: 2,
                child_node: usize::from(prefix.family != PGSQL_AF_INET),
                postfix_prefix: Some(p.clone()),
            });
        }
        if (val.bits as i32) < commonbits || bitncmp(&prefix.addr, &val.addr, commonbits) != 0 {
            commonbits = bitncommon(&prefix.addr, &val.addr, (val.bits as i32).min(commonbits));
            return Ok(Choose::Split {
                prefix_prefix: Some(masked(&val, commonbits)?),
                prefix_labels: None,
                prefix_nnodes: 4,
                child_node: node_number(&prefix, commonbits),
                postfix_prefix: Some(p.clone()),
            });
        }
        Ok(Choose::Match {
            node: node_number(&val, commonbits),
            level_add: 0,
            rest: i.datum.clone(),
        })
    }

    fn picksplit(&self, datums: &[Datum], _level: u32) -> Result<PickSplit> {
        let prefix = inet(&datums[0]);
        let mut commonbits = prefix.bits as i32;
        let mut different = false;
        for d in &datums[1..] {
            let t = inet(d);
            if t.family != prefix.family {
                different = true;
                break;
            }
            commonbits = commonbits.min(t.bits as i32);
            commonbits = bitncommon(&prefix.addr, &t.addr, commonbits);
            if commonbits == 0 {
                break;
            }
        }
        let (prefix_d, n_nodes, map) = if different {
            let map = (datums.iter())
                .map(|d| usize::from(inet(d).family != PGSQL_AF_INET))
                .collect();
            (None, 2, map)
        } else {
            let map = (datums.iter())
                .map(|d| node_number(&inet(d), commonbits))
                .collect();
            (Some(masked(&prefix, commonbits)?), 4, map)
        };
        Ok(PickSplit {
            prefix: prefix_d,
            n_nodes,
            labels: None,
            map,
            leaf_datums: datums.to_vec(),
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        let which: u32 = match i.prefix {
            None => {
                let mut which = 0b11;
                for k in i.keys {
                    let fam4 = inet(&k.arg).family == PGSQL_AF_INET;
                    match k.strategy {
                        LT | LE => {
                            if fam4 {
                                which &= 1;
                            }
                        }
                        GE | GT => {
                            if !fam4 {
                                which &= 2;
                            }
                        }
                        NE => {}
                        _ => which &= if fam4 { 1 } else { 2 },
                    }
                }
                which
            }
            Some(p) if !i.all_the_same => consistent_bitmap(&inet(p), i.keys, false),
            Some(_) => !0,
        };
        Ok((0..i.n_nodes)
            .filter(|n| which & (1 << n) != 0)
            .map(|node| InnerNode {
                node,
                level_add: 0,
                reconstructed: None,
                traversal: None,
                distances: None,
            })
            .collect())
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        Ok(LeafOut {
            matches: consistent_bitmap(&inet(i.leaf), i.keys, true) != 0,
            recheck: false,
            leaf_value: Some(i.leaf.clone()),
            ..Default::default()
        })
    }
}
