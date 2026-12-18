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

/// `pg_attribute`'s rows in two [`Cat`]s: those of relations initdb made
/// (`attrelid` below `FirstNormalObjectId`), which hardly ever change, and
/// the rest. A DDL statement copies and reindexes only the part it
/// changes, not the ~3000 rows of the system catalogs every time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attrs {
    pub sys: Cat<crate::PgAttribute>,
    pub user: Cat<crate::PgAttribute>,
}

impl Attrs {
    /// Whether relation `relid`'s rows are in [`Self::sys`].
    pub fn is_sys(relid: crate::Oid) -> bool {
        relid < storage::xact::FIRST_NORMAL_OBJECT_ID
    }

    fn part(&mut self, relid: crate::Oid) -> &mut Cat<crate::PgAttribute> {
        match Self::is_sys(relid) {
            true => &mut self.sys,
            false => &mut self.user,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &crate::PgAttribute> {
        self.sys.iter().chain(self.user.iter())
    }

    pub fn len(&self) -> usize {
        self.sys.len() + self.user.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn push(&mut self, a: crate::PgAttribute) {
        self.part(a.attrelid).push(a);
    }

    /// Drop the rows of relations `rels`: a part none of them is in is
    /// neither read nor copied.
    pub fn remove_rels(&mut self, rels: impl IntoIterator<Item = crate::Oid>) {
        let rels: std::collections::HashSet<crate::Oid, crate::FastHash> =
            rels.into_iter().collect();
        for (sys, c) in [(true, &mut self.sys), (false, &mut self.user)] {
            if rels.iter().any(|&r| Self::is_sys(r) == sys) {
                c.retain(|a| !rels.contains(&a.attrelid));
            }
        }
    }

    /// Rows replaced by `(attrelid, attnum)`, or added.
    pub fn swap_in(&mut self, new: Vec<crate::PgAttribute>) {
        for n in new {
            let part = self.part(n.attrelid);
            match (part.iter()).position(|r| (r.attrelid, r.attnum) == (n.attrelid, n.attnum)) {
                Some(i) => part[i] = n,
                None => part.push(n),
            }
        }
    }
}

impl From<Vec<crate::PgAttribute>> for Attrs {
    fn from(rows: Vec<crate::PgAttribute>) -> Self {
        let (sys, user): (Vec<_>, Vec<_>) =
            (rows.into_iter()).partition(|a| Self::is_sys(a.attrelid));
        Attrs {
            sys: sys.into(),
            user: user.into(),
        }
    }
}

/// The row type of a [`crate::Rows`] field (for macros over the fields).
pub(crate) trait RowsOf {
    type R;
}

impl<R> RowsOf for Cat<R> {
    type R = R;
}

impl RowsOf for Attrs {
    type R = crate::PgAttribute;
}

#[cfg(test)]
mod tests {
    use super::Cat;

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
