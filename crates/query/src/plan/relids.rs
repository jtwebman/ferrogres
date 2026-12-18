//! `Relids` (nodes/bitmapset.c for range table indexes): the members under
//! 64 in one word, larger ones in a sorted Vec, so the usual few relations
//! need no allocation (a `BTreeSet<usize>` allocates a node per set).

/// A set of range table indexes.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Relids {
    bits: u64,
    /// Members >= 64, sorted.
    big: Vec<usize>,
}

impl Relids {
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

    pub fn is_disjoint(&self, o: &Relids) -> bool {
        self.bits & o.bits == 0 && !self.big.iter().any(|r| o.contains(r))
    }

    pub fn len(&self) -> usize {
        self.bits.count_ones() as usize + self.big.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bits == 0 && self.big.is_empty()
    }

    /// The members in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let mut bits = self.bits;
        std::iter::from_fn(move || {
            (bits != 0).then(|| {
                let r = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                r
            })
        })
        .chain(self.big.iter().copied())
    }

    pub fn first(&self) -> Option<usize> {
        self.iter().next()
    }

    pub fn union_with(&mut self, o: &Relids) {
        self.bits |= o.bits;
        for &r in &o.big {
            self.insert(r);
        }
    }
}

impl Extend<usize> for Relids {
    fn extend<I: IntoIterator<Item = usize>>(&mut self, it: I) {
        it.into_iter().for_each(|r| {
            self.insert(r);
        });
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

impl std::fmt::Debug for Relids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[test]
fn relids_set() {
    let s: Relids = [70, 3, 1, 64, 3, 200, 70].into_iter().collect();
    assert_eq!(s.iter().collect::<Vec<_>>(), [1, 3, 64, 70, 200]);
    assert_eq!(
        s.clone().into_iter().collect::<Vec<_>>(),
        [1, 3, 64, 70, 200]
    );
    assert_eq!((s.len(), s.first()), (5, Some(1)));
    let mut t: Relids = [2, 65].into_iter().collect();
    t.union_with(&s);
    assert_eq!(t.iter().collect::<Vec<_>>(), [1, 2, 3, 64, 65, 70, 200]);
    assert!(Relids::default().is_empty() && !t.is_empty());
    assert_eq!(s, [1, 3, 64, 70, 200].into_iter().collect());
    assert!(s.contains(&70) && s.contains(&3) && !s.contains(&2) && !s.contains(&71));
    let u: Relids = [2, 71].into_iter().collect();
    assert!(s.is_disjoint(&u) && !t.is_disjoint(&u) && !s.is_disjoint(&t));
}
