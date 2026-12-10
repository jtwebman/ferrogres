//! SP-GiST text_ops, a radix tree (src/backend/access/spgist/spgtextproc.c).
//! Prefixes are text (built with a 1-byte header when they fit, like
//! `formTextDatum`), node labels int2: a byte, -1 for "string ends here",
//! -2 for an allTheSame tuple's split-off node.

use crate::spgist::{
    Choose, ChooseIn, Config, InnerIn, InnerNode, LeafIn, LeafOut, PickSplit, SpgOpclass, SpgType,
};
use crate::{Datum, Result};
use errors::{error, sqlstate};

/// `SPGIST_MAX_PREFIX_LENGTH`.
const MAX_PREFIX: usize = 8192 - 258 * 16 - 100;
const STRATEGY_ADDITION: u16 = 10;
const RT_PREFIX: u16 = 28;

const TEXT: SpgType = SpgType {
    len: -1,
    byval: false,
    short: true,
};
const INT2: SpgType = SpgType {
    len: 2,
    byval: true,
    short: false,
};

/// `Int16GetDatum` (sign-extended, as stored in a node label).
fn label(c: i16) -> Datum {
    Datum::ByVal(c as i64 as u64)
}

fn text(b: &[u8]) -> Datum {
    Datum::from_bytes(b)
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// `searchChar`: the node labelled `c`, or where it would go.
fn search_char(labels: &[Datum], c: i16) -> std::result::Result<usize, usize> {
    labels.binary_search_by(|l| l.as_i16().cmp(&c))
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

/// `SPG_IS_COLLATION_AWARE_STRATEGY`.
fn collation_aware(s: u16) -> bool {
    s > STRATEGY_ADDITION && s != RT_PREFIX
}

pub struct TextOps;

impl SpgOpclass for TextOps {
    fn config(&self) -> Config {
        Config {
            prefix: Some(TEXT),
            label: Some(INT2),
            leaf_type: None,
            can_return: true,
            long_values_ok: true,
        }
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        let s = i.datum.as_bytes();
        let level = i.level as usize;
        let rest = &s[level.min(s.len())..];
        let mut common = 0;
        let node_char: i16;
        if let Some(p) = i.prefix {
            let p = p.as_bytes();
            common = common_prefix(rest, p);
            if common == p.len() {
                node_char = rest.get(common).map_or(-1, |&b| b as i16);
            } else {
                return Ok(Choose::Split {
                    prefix_prefix: (common > 0).then(|| text(&p[..common])),
                    prefix_labels: Some(vec![label(p[common] as i16)]),
                    prefix_nnodes: 1,
                    child_node: 0,
                    postfix_prefix: (p.len() - common > 1).then(|| text(&p[common + 1..])),
                });
            }
        } else {
            node_char = rest.first().map_or(-1, |&b| b as i16);
        }
        let labels = i.labels.unwrap_or(&[]);
        match search_char(&labels[..i.n_nodes.min(labels.len())], node_char) {
            Ok(n) => {
                let level_add = common + usize::from(node_char >= 0);
                Ok(Choose::Match {
                    node: n,
                    level_add: level_add as u32,
                    rest: text(rest.get(level_add..).unwrap_or(&[])),
                })
            }
            Err(_) if i.all_the_same => Ok(Choose::Split {
                prefix_prefix: i.prefix.cloned(),
                prefix_labels: Some(vec![label(-2)]),
                prefix_nnodes: 1,
                child_node: 0,
                postfix_prefix: None,
            }),
            Err(n) => Ok(Choose::AddNode {
                label: label(node_char),
                node: n,
            }),
        }
    }

    fn picksplit(&self, datums: &[Datum], _level: u32) -> Result<PickSplit> {
        let t0 = datums[0].as_bytes();
        let mut common = t0.len();
        for d in &datums[1..] {
            if common == 0 {
                break;
            }
            common = common.min(common_prefix(t0, d.as_bytes()));
        }
        common = common.min(MAX_PREFIX);
        // (node char, tuple index), sorted by char like the C qsort
        let mut nodes: Vec<(i16, usize)> = datums
            .iter()
            .enumerate()
            .map(|(i, d)| (d.as_bytes().get(common).map_or(-1, |&b| b as i16), i))
            .collect();
        crate::tsearch::pg_qsort(&mut nodes, &mut |a, b| {
            (a.0 as i32).cmp(&(b.0 as i32)) as i32
        });
        let mut labels = Vec::new();
        let mut map = vec![0; datums.len()];
        let mut leaf_datums = vec![Datum::ByVal(0); datums.len()];
        for (k, &(c, i)) in nodes.iter().enumerate() {
            if k == 0 || c != nodes[k - 1].0 {
                labels.push(label(c));
            }
            let t = datums[i].as_bytes();
            leaf_datums[i] = text(t.get(common + 1..).unwrap_or(&[]));
            map[i] = labels.len() - 1;
        }
        Ok(PickSplit {
            prefix: (common > 0).then(|| text(&t0[..common])),
            n_nodes: labels.len(),
            labels: Some(labels),
            map,
            leaf_datums,
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        let level = i.level as usize;
        let mut recon: Vec<u8> = i
            .reconstructed
            .map_or(Vec::new(), |r| r.as_bytes().to_vec());
        recon.truncate(level);
        if let Some(p) = i.prefix {
            recon.extend_from_slice(p.as_bytes());
        }
        let max_len = recon.len() + 1;
        let labels = i.labels.unwrap_or(&[]);
        let mut out = Vec::new();
        for (n, l) in labels.iter().enumerate().take(i.n_nodes) {
            let c = l.as_i16();
            let this_len = if c <= 0 {
                max_len - 1
            } else {
                recon.truncate(max_len - 1);
                recon.push(c as u8);
                max_len
            };
            let r = &recon[..this_len];
            let mut res = true;
            for k in i.keys {
                let mut s = k.strategy;
                if collation_aware(s) {
                    // ponytail: every collation sorts like C here (no ICU/libc
                    // collations yet), so `collate_is_c` always holds
                    s -= STRATEGY_ADDITION;
                }
                let q = k.arg.as_bytes();
                let m = q.len().min(this_len);
                let cmp = r[..m].cmp(&q[..m]);
                res = match s {
                    1 | 2 => cmp.is_le(),
                    3 => cmp.is_eq() && q.len() >= this_len,
                    4 | 5 => cmp.is_ge(),
                    RT_PREFIX => cmp.is_eq(),
                    _ => return Err(bad_strategy(k.strategy)),
                };
                if !res {
                    break;
                }
            }
            if res {
                out.push(InnerNode {
                    node: n,
                    level_add: (this_len - level) as u32,
                    reconstructed: Some(text(r)),
                    traversal: None,
                    distances: None,
                });
            }
        }
        Ok(out)
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        let level = i.level as usize;
        let mut full: Vec<u8> = i
            .reconstructed
            .map_or(Vec::new(), |r| r.as_bytes().to_vec());
        full.truncate(level);
        full.extend_from_slice(i.leaf.as_bytes());
        let mut res = true;
        for k in i.keys {
            let q = k.arg.as_bytes();
            if k.strategy == RT_PREFIX {
                res = level >= q.len() || full.starts_with(q);
                if !res {
                    break;
                }
                continue;
            }
            let s = if collation_aware(k.strategy) {
                k.strategy - STRATEGY_ADDITION
            } else {
                k.strategy
            };
            // varstr_cmp under C, and memcmp then length: the same order
            let cmp = full.as_slice().cmp(q);
            res = match s {
                1 => cmp.is_lt(),
                2 => cmp.is_le(),
                3 => cmp.is_eq(),
                4 => cmp.is_ge(),
                5 => cmp.is_gt(),
                _ => return Err(bad_strategy(k.strategy)),
            };
            if !res {
                break;
            }
        }
        Ok(LeafOut {
            matches: res,
            recheck: false,
            leaf_value: Some(text(&full)),
            distances: None,
            recheck_distances: false,
        })
    }
}

/// [`TextOps`] in a database storing text in `enc` (not UTF8, P1-350d): the
/// radix tree is of the stored bytes (prefixes, node labels, leaf strings), so
/// the key is converted on the way in (`compress`, `choose`'s datum, query
/// arguments) and a returned leaf value on the way out.
pub struct StoredTextOps {
    pub enc: &'static str,
}

impl StoredTextOps {
    fn to(&self, d: &Datum) -> Datum {
        match crate::mb::to_server(self.enc, d.as_bytes()) {
            Ok(b) => Datum::from_bytes(b),
            Err(_) => d.clone(),
        }
    }
    fn keys(&self, k: &[crate::spgist::Key]) -> Vec<crate::spgist::Key> {
        k.iter()
            .map(|k| crate::spgist::Key {
                arg: self.to(&k.arg),
                ..k.clone()
            })
            .collect()
    }
}

impl SpgOpclass for StoredTextOps {
    fn config(&self) -> Config {
        TextOps.config()
    }
    fn compress(&self, v: &Datum) -> Result<Option<Datum>> {
        Ok(Some(Datum::from_bytes(crate::mb::to_server(
            self.enc,
            v.as_bytes(),
        )?)))
    }
    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        TextOps.choose(&ChooseIn {
            datum: &self.to(i.datum),
            ..*i
        })
    }
    fn picksplit(&self, datums: &[Datum], level: u32) -> Result<PickSplit> {
        TextOps.picksplit(datums, level)
    }
    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        TextOps.inner_consistent(&InnerIn {
            keys: &self.keys(i.keys),
            ..*i
        })
    }
    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        let mut out = TextOps.leaf_consistent(&LeafIn {
            keys: &self.keys(i.keys),
            ..*i
        })?;
        if let Some(v) = &out.leaf_value
            && let Ok(b) = crate::mb::from_server(self.enc, v.as_bytes())
        {
            out.leaf_value = Some(Datum::from_bytes(b));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picksplit_and_choose() {
        let ds: Vec<Datum> = ["abc", "abd", "ab"]
            .iter()
            .map(|s| text(s.as_bytes()))
            .collect();
        let p = TextOps.picksplit(&ds, 0).unwrap();
        assert_eq!(p.prefix.unwrap().as_bytes(), b"ab");
        let l: Vec<i16> = p
            .labels
            .as_ref()
            .unwrap()
            .iter()
            .map(Datum::as_i16)
            .collect();
        assert_eq!(l, [-1, b'c' as i16, b'd' as i16]);
        assert_eq!(p.map, [1, 2, 0]);
        let d = text(b"abq");
        let labels = p.labels.unwrap();
        let pre = text(b"ab");
        let c = TextOps
            .choose(&ChooseIn {
                datum: &d,
                leaf_datum: &d,
                level: 0,
                all_the_same: false,
                prefix: Some(&pre),
                n_nodes: 3,
                labels: Some(&labels),
            })
            .unwrap();
        assert!(matches!(c, Choose::AddNode { node: 3, .. }));
    }
}
