//! [`Cat`]: one catalog's rows, shared between snapshots until changed.

use std::any::Any;
use std::sync::{Arc, OnceLock};

/// The rows of one catalog. Cloning shares them; the first mutable access
/// copies them if shared (`Arc::make_mut`) and forgets the cached indexes,
/// so a DDL statement copies and reindexes only the catalogs it touched
/// (like stock's per-catalog invalidation, inval.c).
pub struct Cat<R>(Arc<Inner<R>>);

struct Inner<R> {
    rows: Vec<R>,
    /// What [`crate::CatalogSnapshot::new`] built over `rows`.
    ix: OnceLock<Arc<dyn Any + Send + Sync>>,
}

impl<R: Clone> Clone for Inner<R> {
    fn clone(&self) -> Self {
        Inner {
            rows: self.rows.clone(),
            ix: OnceLock::new(),
        }
    }
}

impl<R> Clone for Cat<R> {
    fn clone(&self) -> Self {
        Cat(self.0.clone())
    }
}

impl<R> Default for Cat<R> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<R> From<Vec<R>> for Cat<R> {
    fn from(rows: Vec<R>) -> Self {
        Cat(Arc::new(Inner {
            rows,
            ix: OnceLock::new(),
        }))
    }
}

impl<R> std::ops::Deref for Cat<R> {
    type Target = Vec<R>;
    fn deref(&self) -> &Vec<R> {
        &self.0.rows
    }
}

impl<R: Clone> std::ops::DerefMut for Cat<R> {
    fn deref_mut(&mut self) -> &mut Vec<R> {
        let i = Arc::make_mut(&mut self.0);
        i.ix.take();
        &mut i.rows
    }
}

impl<R: PartialEq> PartialEq for Cat<R> {
    fn eq(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0) || self.0.rows == o.0.rows
    }
}

impl<R: std::fmt::Debug> std::fmt::Debug for Cat<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.rows.fmt(f)
    }
}

impl<'a, R> IntoIterator for &'a Cat<R> {
    type Item = &'a R;
    type IntoIter = std::slice::Iter<'a, R>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.rows.iter()
    }
}

impl<R> Cat<R> {
    /// Whether these rows are the same (shared) as `o`'s.
    pub fn same(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }

    /// `Vec::retain`, but rows nothing is removed from stay shared (and
    /// keep their indexes): DROP retains over every catalog it might touch.
    pub fn retain(&mut self, mut keep: impl FnMut(&R) -> bool)
    where
        R: Clone,
    {
        if let Some(i) = self.0.rows.iter().position(|r| !keep(r)) {
            let rows: &mut Vec<R> = self;
            let mut n = 0;
            rows.retain(|r| {
                n += 1;
                n <= i || (n > i + 1 && keep(r))
            });
        }
    }

    /// Whether [`Self::indexed`] ran since the last change.
    pub(crate) fn has_index(&self) -> bool {
        self.0.ix.get().is_some()
    }

    /// `build(rows)`, cached with the rows until they change.
    pub(crate) fn indexed<T: Clone + Send + Sync + 'static>(
        &self,
        build: impl FnOnce(&[R]) -> T,
    ) -> T {
        let ix = self.0.ix.get_or_init(|| Arc::new(build(&self.0.rows)));
        ix.downcast_ref::<T>()
            .expect("one index type per catalog")
            .clone()
    }
}

/// A catalog's rows in two [`Cat`]s: those of objects initdb made (below
/// `FirstNormalObjectId`), which hardly ever change, and the rest. A DDL
/// statement copies and reindexes only the part it changes, not the
/// hundreds of system rows (pg_class, pg_type, ...; ~3000 in pg_attribute)
/// every time. Iteration is `sys` then `user`.
#[derive(Clone, Debug, PartialEq)]
pub struct Split<R> {
    pub sys: Cat<R>,
    pub user: Cat<R>,
}

impl<R> Default for Split<R> {
    fn default() -> Self {
        Split {
            sys: Cat::default(),
            user: Cat::default(),
        }
    }
}

/// `pg_attribute`'s rows, split by `attrelid`.
pub type Attrs = Split<crate::PgAttribute>;

/// A row of a [`Split`] catalog.
pub trait SplitRow: Clone {
    /// The OID that picks the part: the object's, or its relation's.
    fn split_oid(&self) -> crate::Oid;
    /// What [`Split::swap_in`] replaces by.
    fn same_key(&self, o: &Self) -> bool {
        self.split_oid() == o.split_oid()
    }
}

macro_rules! split_by_oid {
    ($($r:ident . $f:ident),*) => {$(
        impl SplitRow for crate::$r {
            fn split_oid(&self) -> crate::Oid {
                self.$f
            }
        }
    )*};
}
split_by_oid!(
    PgClass.oid,
    PgType.oid,
    PgConstraint.oid,
    PgIndex.indexrelid
);

impl SplitRow for crate::PgAttribute {
    fn split_oid(&self) -> crate::Oid {
        self.attrelid
    }
    fn same_key(&self, o: &Self) -> bool {
        (self.attrelid, self.attnum) == (o.attrelid, o.attnum)
    }
}

impl<R> Split<R> {
    /// Whether the rows of OID `oid` (see [`SplitRow::split_oid`]) are in
    /// [`Self::sys`].
    pub fn is_sys(oid: crate::Oid) -> bool {
        oid < storage::xact::FIRST_NORMAL_OBJECT_ID
    }

    pub fn iter(&self) -> std::iter::Chain<std::slice::Iter<'_, R>, std::slice::Iter<'_, R>> {
        self.sys.iter().chain(self.user.iter())
    }

    pub fn len(&self) -> usize {
        self.sys.len() + self.user.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<R: SplitRow> Split<R> {
    fn part(&mut self, oid: crate::Oid) -> &mut Cat<R> {
        match Self::is_sys(oid) {
            true => &mut self.sys,
            false => &mut self.user,
        }
    }

    pub fn push(&mut self, r: R) {
        self.part(r.split_oid()).push(r);
    }

    /// [`Cat::retain`] on both parts.
    pub fn retain(&mut self, mut keep: impl FnMut(&R) -> bool) {
        self.sys.retain(&mut keep);
        self.user.retain(keep);
    }

    /// The row of OID `oid` (the first, if several), to change in place;
    /// only its part is copied.
    pub fn find_mut(&mut self, oid: crate::Oid) -> Option<&mut R> {
        let part = self.part(oid);
        let i = part.iter().position(|r| r.split_oid() == oid)?;
        Some(&mut part[i])
    }

    /// Rows replaced by [`SplitRow::same_key`], or added.
    pub fn swap_in(&mut self, new: Vec<R>) {
        for n in new {
            let part = self.part(n.split_oid());
            match part.iter().position(|r| r.same_key(&n)) {
                Some(i) => part[i] = n,
                None => part.push(n),
            }
        }
    }

    /// Drop the rows of OIDs `oids`: a part none of them is in is
    /// neither read nor copied.
    pub fn remove_rels(&mut self, oids: impl IntoIterator<Item = crate::Oid>) {
        let oids: std::collections::HashSet<crate::Oid, crate::FastHash> =
            oids.into_iter().collect();
        for (sys, c) in [(true, &mut self.sys), (false, &mut self.user)] {
            if oids.iter().any(|&r| Self::is_sys(r) == sys) {
                c.retain(|a| !oids.contains(&a.split_oid()));
            }
        }
    }
}

impl<R: SplitRow> From<Vec<R>> for Split<R> {
    fn from(rows: Vec<R>) -> Self {
        let (sys, user): (Vec<_>, Vec<_>) =
            (rows.into_iter()).partition(|r| Self::is_sys(r.split_oid()));
        Split {
            sys: sys.into(),
            user: user.into(),
        }
    }
}

impl<'a, R> IntoIterator for &'a Split<R> {
    type Item = &'a R;
    type IntoIter = std::iter::Chain<std::slice::Iter<'a, R>, std::slice::Iter<'a, R>>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The row type of a [`crate::Rows`] field (for macros over the fields).
pub(crate) trait RowsOf {
    type R;
}

impl<R> RowsOf for Cat<R> {
    type R = R;
}

impl<R> RowsOf for Split<R> {
    type R = R;
}

#[cfg(test)]
mod tests {
    use super::{Cat, Split, SplitRow};

    #[derive(Clone, Debug, PartialEq)]
    struct R(u32, u8);
    impl SplitRow for R {
        fn split_oid(&self) -> u32 {
            self.0
        }
    }

    #[test]
    fn split_changes_one_part() {
        let a: Split<R> = vec![R(20000, 0), R(5, 0), R(6, 0)].into();
        assert_eq!(a.iter().map(|r| r.0).collect::<Vec<_>>(), [5, 6, 20000]);
        let mut b = a.clone();
        b.push(R(20001, 0));
        b.find_mut(20000).unwrap().1 = 1;
        b.retain(|r| r.0 != 7);
        assert!(b.sys.same(&a.sys) && !b.user.same(&a.user));
        b.swap_in(vec![R(6, 2)]);
        assert!(!b.sys.same(&a.sys) && *b.sys == [R(5, 0), R(6, 2)]);
        assert_eq!(*b.user, [R(20000, 1), R(20001, 0)]);
        b.remove_rels([20000]);
        assert_eq!((b.len(), a.len()), (3, 3));
    }

    #[test]
    fn shares_until_changed() {
        let a: Cat<i32> = vec![1, 2].into();
        assert_eq!(a.indexed(|r| r.len()), 2);
        let mut b = a.clone();
        assert!(b.same(&a) && b.has_index());
        b.push(3);
        assert!(!b.same(&a) && !b.has_index() && a.has_index());
        assert_eq!(b.indexed(|r| r.len()), 3);
        assert_eq!(a.indexed(|_| 0usize), 2);
        let mut c = b.clone();
        c.retain(|_| true);
        assert!(c.same(&b));
        c.retain(|&r| r != 2);
        assert!(!c.same(&b) && *c == [1, 3] && *b == [1, 2, 3]);
        let mut d: Cat<i32> = vec![5, 6, 5, 7].into();
        let mut seen = vec![];
        d.retain(|&r| {
            seen.push(r);
            r != 5
        });
        assert_eq!((&*d, seen), (&vec![6, 7], vec![5, 6, 5, 7]));
    }
}
