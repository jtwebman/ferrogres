//! The Memoize cache (nodeMemoize.c): a parameterized nested loop's inner
//! rows by the values of the cache keys, least recently used entries
//! evicted when the cache passes its memory limit (`hash_mem`). The
//! nested loop above fills and reads it. Keys compare bytewise; logical
//! mode only makes float zeros and NaNs one value first. ponytail: so
//! other equal-but-different values (numeric 1.0 and 1.00, case-insensitive
//! collations) are separate entries: more misses, same rows.

use super::Row;
use std::collections::{BTreeMap, HashMap};
use types::Datum;

type Key = Vec<Option<Datum>>;

#[derive(Default)]
pub(super) struct Stats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub overflows: u64,
    pub mem_peak: u64,
}

pub(super) struct Cache {
    limit: u64,
    used: u64,
    /// Entries: rows, memory, LRU stamp.
    map: HashMap<Key, (Vec<Row>, u64, u64)>,
    lru: BTreeMap<u64, Key>,
    clock: u64,
    pub stats: Stats,
}

/// `EMPTY_ENTRY_MEMORY_BYTES` + `CACHE_TUPLE_BYTES`, roughly: a
/// MemoizeEntry and MemoizeKey, then a MemoizeTuple and minimal tuple per
/// row (MAXALIGNed header and data).
fn entry_bytes(key: &Key, rows: &[Row]) -> u64 {
    let tuple = |r: &[Option<Datum>]| {
        let data: usize = (r.iter().flatten())
            .map(|d| match d {
                Datum::ByVal(_) => 8,
                Datum::ByRef(b) => b.len(),
            })
            .sum();
        (16 + data).div_ceil(8) as u64 * 8
    };
    48 + tuple(key) + rows.iter().map(|r| 16 + tuple(r)).sum::<u64>()
}

/// Logical mode: float keys (`floats[i]`: 4 or 8 for float4/float8) as
/// their hash opclass compares them, -0 = +0 and one NaN.
pub(super) fn normalize(key: &mut Key, floats: &[u8]) {
    for (d, &w) in key.iter_mut().zip(floats) {
        if let Some(Datum::ByVal(b)) = d {
            let (zero, nan) = match w {
                4 => {
                    let f = f32::from_bits(*b as u32);
                    (f == 0.0, f.is_nan().then_some(f32::NAN.to_bits() as u64))
                }
                8 => {
                    let f = f64::from_bits(*b);
                    (f == 0.0, f.is_nan().then_some(f64::NAN.to_bits()))
                }
                _ => (false, None),
            };
            if zero {
                *b = 0;
            } else if let Some(n) = nan {
                *b = n;
            }
        }
    }
}

impl Cache {
    pub fn new(limit: u64) -> Cache {
        Cache {
            limit,
            used: 0,
            map: HashMap::new(),
            lru: BTreeMap::new(),
            clock: 0,
            stats: Stats::default(),
        }
    }

    /// The cached rows of `key` (a hit moves it to the LRU tail).
    pub fn lookup(&mut self, key: &Key) -> Option<Vec<Row>> {
        self.clock += 1;
        let (rows, _, stamp) = self.map.get_mut(key)?;
        self.lru.remove(stamp);
        *stamp = self.clock;
        self.lru.insert(self.clock, key.clone());
        self.stats.hits += 1;
        Some(rows.clone())
    }

    /// Cache the rows of a miss, evicting the least recently used
    /// entries to make room; an entry too big for the whole cache is not
    /// kept (an overflow).
    pub fn insert(&mut self, key: Key, rows: Vec<Row>) {
        self.stats.misses += 1;
        let bytes = entry_bytes(&key, &rows);
        if bytes > self.limit {
            self.stats.overflows += 1;
            return;
        }
        while self.used + bytes > self.limit {
            let Some((_, old)) = self.lru.pop_first() else {
                break;
            };
            if let Some((_, b, _)) = self.map.remove(&old) {
                self.used -= b;
            }
            self.stats.evictions += 1;
        }
        self.clock += 1;
        self.used += bytes;
        self.stats.mem_peak = self.stats.mem_peak.max(self.used);
        self.lru.insert(self.clock, key.clone());
        self.map.insert(key, (rows, bytes, self.clock));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evicts_least_recently_used() {
        let k = |v: u64| vec![Some(Datum::ByVal(v))];
        let row = vec![vec![Some(Datum::ByVal(0))]];
        let one = entry_bytes(&k(0), &row);
        let mut c = Cache::new(2 * one);
        c.insert(k(1), row.clone());
        c.insert(k(2), row.clone());
        assert!(c.lookup(&k(1)).is_some());
        c.insert(k(3), row.clone());
        assert!(c.lookup(&k(2)).is_none());
        assert!(c.lookup(&k(1)).is_some() && c.lookup(&k(3)).is_some());
        assert_eq!((c.stats.hits, c.stats.misses, c.stats.evictions), (3, 3, 1));
        let mut tiny = Cache::new(1);
        tiny.insert(k(1), row);
        assert_eq!(tiny.stats.overflows, 1);
    }
}
