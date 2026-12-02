//! Splitting a page's tuples (src/backend/access/gist/gistsplit.c and
//! gist.c `gistSplit`): column by column with the opclass's picksplit,
//! NULLs to the right, "don't care" tuples of one column split again by
//! the next.

use super::*;
use types::gist::Split;

/// `GistSplitVector`.
struct SplitVec {
    /// `splitVector`: entry numbers (1-based) and union keys.
    sv: Split,
    /// `spl_lattr` / `spl_rattr` (`None` = isnull).
    lattr: Vec<Key>,
    rattr: Vec<Key>,
    /// `spl_dontcare`, by entry number.
    dontcare: Option<Vec<bool>>,
}

/// One page of a split (`SplitPageLayout`): its tuples and downlink.
pub(crate) struct SplitPage {
    pub list: Vec<Vec<u8>>,
    pub itup: Vec<u8>,
}

impl GistIndex {
    /// `gistunionsubkeyvec` for one side.
    fn union_side(
        &self,
        itup: &[Vec<u8>],
        entries: &[u16],
        dc: &Option<Vec<bool>>,
    ) -> Result<Vec<Key>> {
        let v: Vec<&[u8]> = entries
            .iter()
            .filter(|&&e| !dc.as_ref().is_some_and(|d| d[e as usize]))
            .map(|&e| &itup[e as usize - 1][..])
            .collect();
        self.union_vec(&v)
    }

    /// `gistunionsubkey`.
    fn union_subkey(&self, itup: &[Vec<u8>], v: &mut SplitVec) -> Result<()> {
        v.lattr = self.union_side(itup, &v.sv.left, &v.dontcare)?;
        v.rattr = self.union_side(itup, &v.sv.right, &v.dontcare)?;
        Ok(())
    }

    /// `findDontCares`.
    fn find_dont_cares(&self, keys: &[Key], v: &mut SplitVec, att: usize) -> Result<usize> {
        let dc = v.dontcare.as_mut().unwrap();
        let mut n = 0;
        let r = Some(v.sv.rdatum.clone());
        for &j in &v.sv.left {
            if self.penalty(att, &r, &keys[j as usize - 1])? == 0.0 {
                dc[j as usize] = true;
                n += 1;
            }
        }
        let l = Some(v.sv.ldatum.clone());
        for &j in &v.sv.right {
            if self.penalty(att, &l, &keys[j as usize - 1])? == 0.0 {
                dc[j as usize] = true;
                n += 1;
            }
        }
        Ok(n)
    }

    /// `placeOne`.
    fn place_one(&self, v: &mut SplitVec, t: &[u8], off: u16, att: usize) -> Result<()> {
        let id = self.keys(t)?;
        let mut to_left = true;
        for (a, k) in id.iter().enumerate().skip(att) {
            let lp = self.penalty(a, &v.lattr[a], k)?;
            let rp = self.penalty(a, &v.rattr[a], k)?;
            if lp != rp {
                if lp > rp {
                    to_left = false;
                }
                break;
            }
        }
        if to_left {
            v.sv.left.push(off);
        } else {
            v.sv.right.push(off);
        }
        Ok(())
    }

    /// `supportSecondarySplit`.
    fn secondary_split(
        &self,
        att: usize,
        sv: &mut Split,
        lex: bool,
        rex: bool,
        old_l: &Key,
        old_r: &Key,
    ) -> Result<()> {
        let pen = |o: &Key, n: &Datum| self.penalty(att, o, &Some(n.clone()));
        let leave_on_left = if lex && rex {
            let p1 = pen(old_l, &sv.ldatum)? + pen(old_r, &sv.rdatum)?;
            let p2 = pen(old_l, &sv.rdatum)? + pen(old_r, &sv.ldatum)?;
            p1 <= p2
        } else {
            let e1 = if lex { old_l } else { old_r };
            if pen(e1, &sv.ldatum)? < pen(e1, &sv.rdatum)? {
                lex
            } else {
                rex
            }
        };
        if !leave_on_left {
            std::mem::swap(&mut sv.left, &mut sv.right);
            std::mem::swap(&mut sv.ldatum, &mut sv.rdatum);
        }
        if lex {
            sv.ldatum = self
                .union_key(att, old_l, &Some(sv.ldatum.clone()))?
                .unwrap();
        }
        if rex {
            sv.rdatum = self
                .union_key(att, old_r, &Some(sv.rdatum.clone()))?
                .unwrap();
        }
        Ok(())
    }

    /// `genericPickSplit`.
    fn generic_picksplit(&self, keys: &[Datum], att: usize) -> Result<Split> {
        let maxoff = keys.len() as u16;
        let mut left = Vec::new();
        let mut right = Vec::new();
        for i in 1..=maxoff {
            if i <= maxoff / 2 {
                left.push(i);
            } else {
                right.push(i);
            }
        }
        let l: Vec<&Datum> = keys[..left.len()].iter().collect();
        let r: Vec<&Datum> = keys[left.len()..].iter().collect();
        Ok(Split {
            ldatum: self.ops[att].union(&l)?,
            rdatum: self.ops[att].union(&r)?,
            left,
            right,
        })
    }

    /// `gistUserPicksplit`: true if the next column should split the
    /// rest (`v.dontcare`: the tuples it should split, `None`: all).
    fn user_picksplit(
        &self,
        keys: &[Key],
        att: usize,
        v: &mut SplitVec,
        itup: &[Vec<u8>],
    ) -> Result<bool> {
        let lex = v.lattr[att].is_some();
        let rex = v.rattr[att].is_some();
        let kd: Vec<Datum> = keys.iter().map(|k| k.clone().unwrap()).collect();
        let mut sv = self.ops[att].picksplit(&kd)?;
        if sv.left.is_empty() || sv.right.is_empty() {
            // DEBUG1 "picksplit method for column %d of index \"%s\" failed"
            sv = self.generic_picksplit(&kd, att)?;
        }
        if lex || rex {
            let (ol, or) = (v.lattr[att].clone(), v.rattr[att].clone());
            self.secondary_split(att, &mut sv, lex, rex, &ol, &or)?;
        }
        v.lattr[att] = Some(sv.ldatum.clone());
        v.rattr[att] = Some(sv.rdatum.clone());
        v.sv = sv;
        v.dontcare = None;
        if att + 1 < self.nkey {
            if self.key_eq(att, &v.sv.ldatum, &v.sv.rdatum)? {
                return Ok(true);
            }
            v.dontcare = Some(vec![false; keys.len() + 1]);
            let n = self.find_dont_cares(keys, v, att)?;
            if n > 0 {
                let dc = v.dontcare.clone().unwrap();
                v.sv.left.retain(|&e| !dc[e as usize]);
                v.sv.right.retain(|&e| !dc[e as usize]);
                if v.sv.left.is_empty() || v.sv.right.is_empty() {
                    v.dontcare = None;
                    return Ok(true);
                }
                self.union_subkey(itup, v)?;
                if n == 1 {
                    let to_move = (1..=keys.len()).find(|&i| dc[i]).unwrap();
                    self.place_one(v, &itup[to_move - 1], to_move as u16, att + 1)?;
                } else {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// `gistSplitByKey`.
    fn split_by_key(&self, itup: &[Vec<u8>], v: &mut SplitVec, att: usize) -> Result<()> {
        let len = itup.len();
        let mut keys = Vec::with_capacity(len);
        for t in itup {
            keys.push(self.keys(t)?.swap_remove(att));
        }
        let nulls: Vec<u16> = (1..=len as u16)
            .filter(|&i| keys[i as usize - 1].is_none())
            .collect();
        if nulls.len() == len {
            v.lattr[att] = None;
            v.rattr[att] = None;
            if att + 1 < self.nkey {
                self.split_by_key(itup, v, att + 1)?;
            } else {
                // gistSplitHalf
                v.sv.left.clear();
                v.sv.right.clear();
                for i in 1..=len as u16 {
                    if (i as usize) < len / 2 {
                        v.sv.right.push(i);
                    } else {
                        v.sv.left.push(i);
                    }
                }
            }
        } else if !nulls.is_empty() {
            v.sv.left = (1..=len as u16).filter(|i| !nulls.contains(i)).collect();
            v.sv.right = nulls;
            v.rattr[att] = None;
            if att == 0 && self.nkey == 1 {
                v.dontcare = None;
                self.union_subkey(itup, v)?;
            }
        } else if self.user_picksplit(&keys, att, v, itup)? {
            match v.dontcare.clone() {
                None => self.split_by_key(itup, v, att + 1)?,
                Some(dc) => {
                    let mut newitup = Vec::new();
                    let mut map = Vec::new();
                    for i in 0..len {
                        if dc[i + 1] {
                            newitup.push(itup[i].clone());
                            map.push(i as u16 + 1);
                        }
                    }
                    let mut backup = v.sv.clone();
                    self.split_by_key(&newitup, v, att + 1)?;
                    for &l in &v.sv.left {
                        backup.left.push(map[l as usize - 1]);
                    }
                    for &r in &v.sv.right {
                        backup.right.push(map[r as usize - 1]);
                    }
                    v.sv = backup;
                }
            }
        }
        if att == 0 && self.nkey > 1 {
            v.dontcare = None;
            self.union_subkey(itup, v)?;
        }
        Ok(())
    }

    /// `gistSplit`: the pages `itup` must go to, left to right.
    pub(crate) fn split(&self, itup: &[Vec<u8>]) -> Result<Vec<SplitPage>> {
        if itup.len() == 1 {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "index row size %zu exceeds maximum %zu for index \"%s\"",
                tuple_size(&itup[0]),
                PAGE_SIZE,
                &self.name
            ));
        }
        let mut v = SplitVec {
            sv: Split {
                left: Vec::new(),
                right: Vec::new(),
                ldatum: Datum::ByVal(0),
                rdatum: Datum::ByVal(0),
            },
            lattr: vec![None; self.nkey],
            rattr: vec![None; self.nkey],
            dontcare: None,
        };
        self.split_by_key(itup, &mut v, 0)?;
        let lvec: Vec<Vec<u8>> =
            v.sv.left
                .iter()
                .map(|&i| itup[i as usize - 1].clone())
                .collect();
        let rvec: Vec<Vec<u8>> =
            v.sv.right
                .iter()
                .map(|&i| itup[i as usize - 1].clone())
                .collect();
        let fits = |vec: &[Vec<u8>]| fit_page(&vec.iter().map(|t| &t[..]).collect::<Vec<_>>());
        let mut res = if !fits(&rvec) {
            self.split(&rvec)?
        } else {
            vec![SplitPage {
                itup: self.form_tuple(&v.rattr, false)?,
                list: rvec,
            }]
        };
        if !fits(&lvec) {
            let mut sub = self.split(&lvec)?;
            sub.append(&mut res);
            res = sub;
        } else {
            res.insert(
                0,
                SplitPage {
                    itup: self.form_tuple(&v.lattr, false)?,
                    list: lvec,
                },
            );
        }
        Ok(res)
    }
}
