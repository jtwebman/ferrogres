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
        assert!(c == b && !c.same(&b));
    }
}
