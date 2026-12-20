//! `Relids` (nodes/bitmapset.c for range table indexes): the members under
//! 64 in one word, larger ones in a sorted Vec, so the usual few relations
//! need no allocation (a `BTreeSet<usize>` allocates a node per set).
//! Its API is `BTreeSet<usize>`'s (iterating yields `&usize`), and so are
//! its order and hash, so it swaps in without changing any plan.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::ops::{BitAnd, BitOr, Sub};

/// `&IDX[r] == &r`: lets [`Relids::iter`] yield `&usize` like a BTreeSet's.
static IDX: [usize; 64] = {
    let mut a = [0; 64];
    let mut i = 0;
    while i < 64 {
        a[i] = i;
        i += 1;
    }
    a
};

/// A set of range table indexes.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Relids {
    bits: u64,
    /// Members >= 64, sorted.
    big: Vec<usize>,
}

impl Relids {
    pub const fn new() -> Self {
        Relids {
            bits: 0,
            big: Vec::new(),
        }
    }

    /// The members as one bit word, if all are under 64.
    pub fn word(&self) -> Option<u64> {
        self.big.is_empty().then_some(self.bits)
    }

    pub fn insert(&mut self, r: usize) -> bool {
        if r < 64 {
            let had = self.bits & (1 << r) != 0;
            self.bits |= 1 << r;
            return !had;
        }
        match self.big.binary_search(&r) {
            Ok(_) => false,
            Err(i) => {
                self.big.insert(i, r);
                true
            }
        }
    }

    pub fn contains(&self, r: &usize) -> bool {
        match *r {
            r if r < 64 => self.bits & (1 << r) != 0,
            r => self.big.binary_search(&r).is_ok(),
        }
    }

    pub fn remove(&mut self, r: &usize) -> bool {
        if *r < 64 {
            let had = self.bits & (1 << r) != 0;
            self.bits &= !(1 << r);
            return had;
        }
        match self.big.binary_search(r) {
            Ok(i) => {
                self.big.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&usize) -> bool) {
        let bits = self.bits;
        for r in IDX.iter().filter(|&&r| bits & (1 << r) != 0) {
            if !keep(r) {
                self.bits &= !(1 << r);
            }
        }
        self.big.retain(keep);
    }

    pub fn is_disjoint(&self, o: &Relids) -> bool {
        self.bits & o.bits == 0 && !self.big.iter().any(|r| o.contains(r))
    }

    pub fn is_subset(&self, o: &Relids) -> bool {
        self.bits & !o.bits == 0 && self.big.iter().all(|r| o.contains(r))
    }

    pub fn len(&self) -> usize {
        self.bits.count_ones() as usize + self.big.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bits == 0 && self.big.is_empty()
    }

    /// The members in ascending order.
    pub fn iter(&self) -> Iter<'_> {
        Iter(self.bits, self.big.iter())
    }

    pub fn first(&self) -> Option<&usize> {
        self.iter().next()
    }

    pub fn union_with(&mut self, o: &Relids) {
        self.bits |= o.bits;
        for &r in &o.big {
            self.insert(r);
        }
    }
}

/// [`Relids::iter`].
pub(super) struct Iter<'a>(u64, std::slice::Iter<'a, usize>);

impl<'a> Iterator for Iter<'a> {
    type Item = &'a usize;
    fn next(&mut self) -> Option<&'a usize> {
        if self.0 == 0 {
            return self.1.next();
        }
        let r = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(&IDX[r])
    }
}

impl<'a> IntoIterator for &'a Relids {
    type Item = &'a usize;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

impl<const N: usize> From<[usize; N]> for Relids {
    fn from(a: [usize; N]) -> Self {
        a.into_iter().collect()
    }
}

impl BitOr for &Relids {
    type Output = Relids;
    fn bitor(self, o: &Relids) -> Relids {
        let mut s = self.clone();
        s.union_with(o);
        s
    }
}

impl BitAnd for &Relids {
    type Output = Relids;
    fn bitand(self, o: &Relids) -> Relids {
        Relids {
            bits: self.bits & o.bits,
            big: self.big.iter().copied().filter(|r| o.contains(r)).collect(),
        }
    }
}

impl Sub for &Relids {
    type Output = Relids;
    fn sub(self, o: &Relids) -> Relids {
        Relids {
            bits: self.bits & !o.bits,
            big: self
                .big
                .iter()
                .copied()
                .filter(|r| !o.contains(r))
                .collect(),
        }
    }
}

/// BTreeSet's: lexicographic on the ascending members.
impl Ord for Relids {
    fn cmp(&self, o: &Relids) -> Ordering {
        self.iter().cmp(o.iter())
    }
}

impl PartialOrd for Relids {
    fn partial_cmp(&self, o: &Relids) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

/// BTreeSet's (length, then the members), so hash maps keyed by relation
/// sets iterate in the same order as before the swap.
impl Hash for Relids {
    fn hash<H: Hasher>(&self, h: &mut H) {
        h.write_usize(self.len());
        self.iter().for_each(|r| r.hash(h));
    }
}

impl Extend<usize> for Relids {
    fn extend<I: IntoIterator<Item = usize>>(&mut self, it: I) {
        it.into_iter().for_each(|r| {
            self.insert(r);
        });
    }
}

impl<'a> Extend<&'a usize> for Relids {
    fn extend<I: IntoIterator<Item = &'a usize>>(&mut self, it: I) {
        self.extend(it.into_iter().copied());
    }
}

impl IntoIterator for Relids {
    type Item = usize;
    type IntoIter = IntoIter;
    fn into_iter(self) -> IntoIter {
        IntoIter(self.bits, self.big.into_iter())
    }
}

/// [`Relids`]' members, ascending.
pub(super) struct IntoIter(u64, std::vec::IntoIter<usize>);

impl Iterator for IntoIter {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.0 == 0 {
            return self.1.next();
        }
        let r = self.0.trailing_zeros() as usize;
        self.0 &= self.0 - 1;
        Some(r)
    }
}

impl FromIterator<usize> for Relids {
    fn from_iter<I: IntoIterator<Item = usize>>(it: I) -> Self {
        let mut s = Relids::default();
        s.extend(it);
        s
    }
}

impl<'a> FromIterator<&'a usize> for Relids {
    fn from_iter<I: IntoIterator<Item = &'a usize>>(it: I) -> Self {
        it.into_iter().copied().collect()
    }
}

impl std::fmt::Debug for Relids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[test]
fn relids_set() {
    let s: Relids = [70, 3, 1, 64, 3, 200, 70].into_iter().collect();
    assert_eq!(s.iter().copied().collect::<Vec<_>>(), [1, 3, 64, 70, 200]);
    assert_eq!(
        s.clone().into_iter().collect::<Vec<_>>(),
        [1, 3, 64, 70, 200]
    );
    assert_eq!((s.len(), s.first()), (5, Some(&1)));
    let mut t: Relids = [2, 65].into_iter().collect();
    t.union_with(&s);
    assert_eq!(
        t.iter().copied().collect::<Vec<_>>(),
        [1, 2, 3, 64, 65, 70, 200]
    );
    assert!(Relids::default().is_empty() && !t.is_empty());
    assert_eq!(s, [1, 3, 64, 70, 200].into_iter().collect());
    assert!(s.contains(&70) && s.contains(&3) && !s.contains(&2) && !s.contains(&71));
    let u: Relids = [2, 71].into_iter().collect();
    assert!(s.is_disjoint(&u) && !t.is_disjoint(&u) && !s.is_disjoint(&t));
    // BTreeSet's set operations, order and hash
    use std::collections::BTreeSet;
    let bt = |r: &Relids| r.iter().copied().collect::<BTreeSet<usize>>();
    let hash = |x: &dyn Fn(&mut std::hash::DefaultHasher)| {
        let mut h = std::hash::DefaultHasher::new();
        x(&mut h);
        h.finish()
    };
    let sets: Vec<Relids> = [
        &[][..],
        &[1],
        &[1, 2],
        &[2],
        &[1, 3, 70],
        &[3, 64],
        &[70],
        &[1, 2, 70],
    ]
    .iter()
    .map(|a| a.iter().collect())
    .collect();
    for a in &sets {
        assert_eq!(hash(&|h| a.hash(h)), hash(&|h| bt(a).hash(h)));
        for b in &sets {
            assert_eq!(bt(&(a | b)), &bt(a) | &bt(b));
            assert_eq!(bt(&(a & b)), &bt(a) & &bt(b));
            assert_eq!(bt(&(a - b)), &bt(a) - &bt(b));
            assert_eq!(a.cmp(b), bt(a).cmp(&bt(b)));
            assert_eq!(a.is_subset(b), bt(a).is_subset(&bt(b)));
        }
    }
    let mut v = sets[7].clone();
    assert!(v.remove(&70) && v.remove(&1) && !v.remove(&1));
    assert_eq!(v, Relids::from([2]));
    let mut w = Relids::from([1, 2, 3, 64, 65]);
    w.retain(|&r| r % 2 == 1);
    assert_eq!(w, Relids::from([1, 3, 65]));
}
