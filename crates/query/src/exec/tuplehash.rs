//! Tuple hash tables (src/backend/executor/execGrouping.c over
//! src/include/lib/simplehash.h): open addressing with linear probing
//! and robin hood insertion, grown and iterated exactly like stock's, so
//! that hashed grouping returns its groups in stock's order.
//!
//! A table maps a row's key columns to a group number (the order groups
//! were first seen); the caller keeps the groups.

use errors::{Result, error, sqlstate};
use types::{Datum, Support};

/// The key columns of a table: column, hash function, equality function;
/// per key, whether those are `hashint4` and `int4eq` ([`Keys::new`]).
pub struct Keys(pub Vec<(usize, Support, Support)>, Vec<(bool, bool)>);

/// `f` is the built-in `name`.
fn is_builtin(f: &Support, name: &str) -> bool {
    types::builtin(name).is_some_and(|b| f.same(&b.into()))
}

/// `hashint4` (`hash_uint32`), what a hash support function `f` returns for
/// `v` when `int4` says `f` is it ([`int4_hash`]): the usual key type, hashed
/// without the call.
#[inline(always)]
pub fn hash_datum(f: &Support, int4: bool, v: &Datum) -> Result<u32> {
    if int4 {
        return Ok(types::hashfn::hash_uint32(v.as_i32() as u32));
    }
    hash_call(f, v)
}

#[inline(never)]
fn hash_call(f: &Support, v: &Datum) -> Result<u32> {
    Ok(f.call(std::slice::from_ref(v))?.as_i32() as u32)
}

/// Whether hash support function `f` is `hashint4`, for [`hash_datum`].
pub fn int4_hash(f: &Support) -> bool {
    is_builtin(f, "hashint4")
}

/// `murmurhash32` (common/hashfn.h).
fn murmurhash32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

impl Keys {
    pub fn new(keys: Vec<(usize, Support, Support)>) -> Keys {
        let fast = (keys.iter())
            .map(|(_, h, eq)| (int4_hash(h), is_builtin(eq, "int4eq")))
            .collect();
        Keys(keys, fast)
    }

    /// `TupleHashTableHash_internal` over `ExecBuildHash32FromAttrs`:
    /// the key hashes combined by rotating (a NULL adds nothing), then
    /// murmurhash32.
    pub fn hash(&self, row: &[Option<Datum>]) -> Result<u32> {
        // a lone int4 key: no loop, no call
        if let ([(col, _, _)], [(true, _)]) = (&self.0[..], &self.1[..]) {
            let v = row[*col].as_ref();
            return Ok(murmurhash32(
                v.map_or(0, |v| types::hashfn::hash_uint32(v.as_i32() as u32)),
            ));
        }
        let mut h: u32 = 0;
        for ((col, f, _), &(int4, _)) in self.0.iter().zip(&self.1) {
            h = h.rotate_left(1);
            if let Some(v) = &row[*col] {
                h ^= hash_datum(f, int4, v)?;
            }
        }
        Ok(murmurhash32(h))
    }

    /// A lone `int4` key (`int4eq`) of `row` as a number two rows'
    /// [`Keys::equal`] compares like (NULL distinct from every value).
    #[inline]
    pub fn int4_key(&self, row: &[Option<Datum>]) -> Option<u64> {
        match (&self.0[..], &self.1[..]) {
            ([(col, _, _)], [(_, true)]) => Some(
                row[*col]
                    .as_ref()
                    .map_or(0, |v| 1 << 32 | v.as_i32() as u32 as u64),
            ),
            _ => None,
        }
    }

    /// `ExecBuildGroupingEqual`: NULLs are equal to each other.
    pub fn equal(&self, a: &[Option<Datum>], b: &[Option<Datum>]) -> Result<bool> {
        for ((col, _, eq), &(_, int4)) in self.0.iter().zip(&self.1) {
            match (&a[*col], &b[*col]) {
                (None, None) => {}
                (Some(x), Some(y)) if int4 => {
                    if x.as_i32() != y.as_i32() {
                        return Ok(false);
                    }
                }
                (Some(x), Some(y)) => {
                    if !eq.call(&[x.clone(), y.clone()])?.as_bool() {
                        return Ok(false);
                    }
                }
                _ => return Ok(false),
            }
        }
        Ok(true)
    }
}

const FILLFACTOR: f64 = 0.9;
const MAX_FILLFACTOR: f64 = 0.98;
const GROW_MAX_DIB: u32 = 25;
const GROW_MAX_MOVE: u32 = 150;
const GROW_MIN_FILLFACTOR: f64 = 0.1;
const MAX_SIZE: u64 = u32::MAX as u64 + 1;

/// A bucket: hash value and group number (`u32::MAX`: empty). Eight bytes,
/// so the array stays as cache-friendly as stock's; a group number fits,
/// as a table holds fewer than 0.98 * 2^32 entries.
#[derive(Clone, Copy)]
struct Bucket {
    hash: u32,
    g: u32,
}

const EMPTY: Bucket = Bucket {
    hash: 0,
    g: u32::MAX,
};

impl Bucket {
    fn new(hash: u32, g: usize) -> Bucket {
        Bucket { hash, g: g as u32 }
    }

    #[inline]
    fn get(self) -> Option<(u32, usize)> {
        (self.g != u32::MAX).then_some((self.hash, self.g as usize))
    }

    fn is_none(self) -> bool {
        self.g == u32::MAX
    }
}

/// `tuplehash_hash`: buckets of (hash, group number).
pub struct SimpleHash {
    data: Vec<Bucket>,
    members: u64,
    /// uint32 in stock: truncated, so a table never fills up (`SH_GROW`
    /// needs an empty bucket to start from).
    grow_threshold: u64,
}

impl SimpleHash {
    /// `SH_CREATE` for `nelements` elements.
    pub fn new(nelements: u32) -> SimpleHash {
        let size = (MAX_SIZE as f64).min(nelements as f64 / FILLFACTOR) as u64;
        let mut t = SimpleHash {
            data: Vec::new(),
            members: 0,
            grow_threshold: 0,
        };
        t.resize(size);
        t
    }

    /// `SH_COMPUTE_SIZE` + `SH_UPDATE_PARAMETERS`: a fresh empty array.
    fn resize(&mut self, newsize: u64) {
        let size = newsize.max(2).next_power_of_two();
        self.data = vec![EMPTY; size as usize];
        let ff = if size == MAX_SIZE {
            MAX_FILLFACTOR
        } else {
            FILLFACTOR
        };
        self.grow_threshold = (size as f64 * ff) as u64;
    }

    fn mask(&self) -> usize {
        self.data.len() - 1
    }

    /// `SH_GROW`.
    fn grow(&mut self, newsize: u64) {
        let old = std::mem::take(&mut self.data);
        self.resize(newsize);
        let mask = self.mask();
        // the first bucket that's empty or holds an entry at its optimal
        // place (by the new mask, as stock computes it)
        let start = old
            .iter()
            .enumerate()
            .find(|(i, e)| e.get().is_none_or(|(h, _)| h as usize & mask == *i))
            .map_or(0, |(i, _)| i);
        for k in 0..old.len() {
            let b = old[(start + k) % old.len()];
            if !b.is_none() {
                let mut cur = b.hash as usize & mask;
                while !self.data[cur].is_none() {
                    cur = (cur + 1) & mask;
                }
                self.data[cur] = b;
            }
        }
    }

    /// `SH_RESET`: empty, the same size.
    pub fn reset(&mut self) {
        self.data.fill(EMPTY);
        self.members = 0;
    }

    /// `SH_INSERT_HASH`: the group of the entry equal to the new row
    /// (`eq` tells whether group `g` matches it), else `new` inserted;
    /// with whether it was found.
    pub fn insert(
        &mut self,
        hash: u32,
        new: usize,
        mut eq: impl FnMut(usize) -> Result<bool>,
    ) -> Result<(usize, bool)> {
        'restart: loop {
            if self.members >= self.grow_threshold {
                if self.data.len() as u64 == MAX_SIZE {
                    return Err(error!(sqlstate::INTERNAL_ERROR, "hash table size exceeded"));
                }
                self.grow(self.data.len() as u64 * 2);
            }
            let mask = self.mask();
            let size = self.data.len();
            let mut cur = hash as usize & mask;
            let mut insertdist: u32 = 0;
            loop {
                let Some((h, g)) = self.data[cur].get() else {
                    self.members += 1;
                    self.data[cur] = Bucket::new(hash, new);
                    return Ok((new, false));
                };
                if h == hash && eq(g)? {
                    return Ok((g, true));
                }
                let optimal = h as usize & mask;
                let curdist = if optimal <= cur {
                    cur - optimal
                } else {
                    size + cur - optimal
                } as u32;
                if insertdist > curdist {
                    let mut empty = cur;
                    let mut emptydist: u32 = 0;
                    loop {
                        empty = (empty + 1) & mask;
                        if self.data[empty].is_none() {
                            break;
                        }
                        emptydist += 1;
                        if emptydist > GROW_MAX_MOVE && !self.sparse() {
                            self.grow_threshold = 0;
                            continue 'restart;
                        }
                    }
                    // shift the entries from `cur` on forward by one
                    while empty != cur {
                        let prev = (empty + size - 1) & mask;
                        self.data[empty] = self.data[prev];
                        empty = prev;
                    }
                    self.members += 1;
                    self.data[cur] = Bucket::new(hash, new);
                    return Ok((new, false));
                }
                cur = (cur + 1) & mask;
                insertdist += 1;
                if insertdist > GROW_MAX_DIB && !self.sparse() {
                    self.grow_threshold = 0;
                    continue 'restart;
                }
            }
        }
    }

    /// Too few members to grow for long probes (only asked then: a division).
    fn sparse(&self) -> bool {
        (self.members as f64 / self.data.len() as f64) < GROW_MIN_FILLFACTOR
    }

    /// `SH_LOOKUP_HASH`: the group of the entry `eq` matches.
    pub fn lookup(
        &self,
        hash: u32,
        mut eq: impl FnMut(usize) -> Result<bool>,
    ) -> Result<Option<usize>> {
        let mask = self.mask();
        let mut cur = hash as usize & mask;
        while let Some((h, g)) = self.data[cur].get() {
            if h == hash && eq(g)? {
                return Ok(Some(g));
            }
            cur = (cur + 1) & mask;
        }
        Ok(None)
    }

    /// The bucket array's size.
    pub fn buckets(&self) -> usize {
        self.data.len()
    }

    /// `SH_START_ITERATE` + `SH_ITERATE`: the groups in stock's order
    /// (backwards from the first empty bucket, wrapping around).
    pub fn order(&self) -> Vec<usize> {
        let size = self.data.len();
        let start = self.data.iter().position(|b| b.is_none()).unwrap_or(0);
        (0..size)
            .filter_map(|k| self.data[(start + size - k) % size].get().map(|(_, g)| g))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The inline `hashint4` and `int4eq` give the built-ins' answers.
    #[test]
    fn int4_keys_inline() {
        let (h, eq): (Support, Support) = (
            types::builtin("hashint4").unwrap().into(),
            types::builtin("int4eq").unwrap().into(),
        );
        assert!(int4_hash(&h) && !int4_hash(&eq));
        let k = Keys::new(vec![(0, h.clone(), eq)]);
        assert_eq!(k.1, [(true, true)]);
        for v in [0, 1, -1, 42, i32::MIN, i32::MAX] {
            let d = Datum::from_i32(v);
            assert_eq!(
                hash_datum(&h, true, &d).unwrap(),
                hash_datum(&h, false, &d).unwrap()
            );
            let (a, b) = ([Some(d.clone())], [Some(Datum::from_i32(v ^ 1))]);
            assert!(k.equal(&a, &a).unwrap() && !k.equal(&a, &b).unwrap());
            // the inline key compares like `equal`, NULL included
            for (x, y) in [
                (&a[..], &a[..]),
                (&a, &b),
                (&a, &[None]),
                (&[None], &[None]),
            ] {
                assert_eq!(k.int4_key(x) == k.int4_key(y), k.equal(x, y).unwrap());
            }
        }
    }

    /// P1-185: a size-8 table took an 8th member (threshold 7.2 as a
    /// float, stock's uint32 truncates to 7), so the grow found no empty
    /// bucket to start from, broke the robin hood order, and a later probe
    /// for a present key stopped early and added a duplicate group.
    /// These are the low hash bits of a `SELECT DISTINCT random(-0.5, 0.49)`
    /// run that returned 101 groups.
    #[test]
    fn grow_keeps_every_key_findable() {
        let hashes = [15u32, 1, 0, 2, 0, 13, 13, 13, 4];
        let mut t = SimpleHash::new(1);
        for (k, &h) in hashes.iter().enumerate() {
            assert_eq!(t.insert(h, k, |g| Ok(g == k)).unwrap(), (k, false));
        }
        for (k, &h) in hashes.iter().enumerate() {
            assert_eq!(t.insert(h, 99, |g| Ok(g == k)).unwrap(), (k, true));
        }
    }
}
