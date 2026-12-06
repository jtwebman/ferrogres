//! Filling a GIN index (src/backend/access/gin/gininsert.c, ginbulk.c,
//! ginutil.c `ginExtractEntries`).
//!
//! The caller runs the opclass's extractValue on each indexed value and
//! hands the raw keys to [`extract_entries`], which sorts and
//! deduplicates them and adds the placeholders for NULL and empty items.
//! [`build`] then accumulates all rows' entries and inserts each key once
//! with all its TIDs, in key order, as stock's serial build does (one
//! flush at the end: stock flushes early only past `maintenance_work_mem`).
//! [`insert`] adds one heap row.

use super::btree::{Payload, Tree};
use super::*;

/// What extractValue returned for one column of one row: `None` for a
/// NULL column, else the keys (`None` = a NULL key).
pub type Extracted = Option<Vec<Option<Datum>>>;

/// `ginExtractEntries`: column `attnum`'s entries for one value, sorted
/// and unique.
pub fn extract_entries(ix: &GinIndex, attnum: u16, value: Extracted) -> Result<Vec<Key>> {
    let Some(keys) = value else {
        return Ok(vec![Key::special(attnum, GIN_CAT_NULL_ITEM)]);
    };
    if keys.is_empty() {
        return Ok(vec![Key::special(attnum, GIN_CAT_EMPTY_ITEM)]);
    }
    let has_null = keys.iter().any(Option::is_none);
    let mut vals: Vec<Datum> = keys.into_iter().flatten().collect();
    let cmp = ix.cmp[attnum as usize - 1];
    let mut err = None;
    let mut c = |a: &Datum, b: &Datum| match cmp(&[a.clone(), b.clone()]) {
        Ok(v) => v.as_i32().cmp(&0),
        Err(e) => {
            err.get_or_insert(e);
            std::cmp::Ordering::Equal
        }
    };
    vals.sort_by(&mut c);
    vals.dedup_by(|a, b| c(a, b) == std::cmp::Ordering::Equal);
    if let Some(e) = err {
        return Err(e);
    }
    let mut out: Vec<Key> = vals.into_iter().map(|d| Key::norm(attnum, d)).collect();
    if has_null {
        out.push(Key::special(attnum, GIN_CAT_NULL_KEY));
    }
    Ok(out)
}

/// One heap row's entries (all columns).
pub struct BuildRow {
    pub tid: Tid,
    pub entries: Vec<Key>,
}

/// `ginbuild` into the empty index `ix`: returns the number of entries
/// (`index_tuples`).
pub fn build(c: &Cluster, ix: &GinIndex, rows: Vec<BuildRow>) -> Result<f64> {
    let mut pool = c.buffers.write();
    let mut rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: Some(Meta::default()),
        x: None,
    };
    // A new file, or one a new relfilenode started with a metapage in
    // (REINDEX, TRUNCATE): overwrite blocks it has.
    let have = rel.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let mut p = new_page();
    for blk in [GIN_METAPAGE_BLKNO, GIN_ROOT_BLKNO] {
        if blk == GIN_METAPAGE_BLKNO {
            init_metapage(&mut p[..]);
        } else {
            init_page(&mut p[..], GIN_LEAF);
        }
        if blk >= have {
            rel.alloc()?;
        }
        rel.write(blk, &p[..])?;
    }
    if let Some(s) = rel.stats.as_mut() {
        s.n_entry_pages = 1;
    }
    // ginInsertBAEntries + ginGetBAEntry: every key once, in key order,
    // with its TIDs sorted.
    let mut all: Vec<(Key, Tid)> = Vec::new();
    for r in rows {
        for k in r.entries {
            all.push((k, r.tid));
        }
    }
    let nentries = all.len() as f64;
    rel.insert_ba(all)?;
    // ginUpdateStats
    let mut stats = rel.stats.take().unwrap_or_default();
    stats.n_total_pages = rel.pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    let mut mp = rel.read(GIN_METAPAGE_BLKNO)?;
    let mut m = read_meta(&mp[..]);
    m.n_total_pages = stats.n_total_pages;
    m.n_entry_pages = stats.n_entry_pages;
    m.n_data_pages = stats.n_data_pages;
    m.n_entries = stats.n_entries;
    write_meta(&mut mp[..], &m);
    rel.write(GIN_METAPAGE_BLKNO, &mp[..])?;
    Ok(nentries)
}

/// An empty index in `fork` of `loc` (what `ginbuild` makes of an empty
/// table; `ginbuildempty` for the init fork).
pub fn build_empty(c: &Cluster, loc: RelFileLocator, fork: Fork) -> Result<()> {
    let mut pool = c.buffers.write();
    let mut p = new_page();
    init_metapage(&mut p[..]);
    if fork == Fork::Main {
        let mut m = read_meta(&p[..]);
        m.n_total_pages = 2;
        m.n_entry_pages = 1;
        write_meta(&mut p[..], &m);
    }
    let meta = p.clone();
    pool.extend(&c.smgr, loc, fork, |d| d.copy_from_slice(&meta[..]))?;
    init_page(&mut p[..], GIN_LEAF);
    pool.extend(&c.smgr, loc, fork, |d| d.copy_from_slice(&p[..]))?;
    Ok(())
}

/// `gininsert` (as with `fastupdate = off`): index heap row `tid`.
pub fn insert(x: &Transaction, ix: &GinIndex, entries: &[Key], tid: Tid) -> Result<()> {
    let c = x.cluster();
    let mut pool = c.buffers.write();
    let mut rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: Some(x),
    };
    for k in entries {
        rel.entry_insert(k, &[tid])?;
    }
    Ok(())
}

impl Rel<'_> {
    /// `ginGetBAEntry` + `ginEntryInsert`: every key of `all` once, in
    /// key order, with its TIDs sorted and unique.
    pub(crate) fn insert_ba(&mut self, mut all: Vec<(Key, Tid)>) -> Result<()> {
        let ix = self.ix;
        let mut err = None;
        all.sort_by(|a, b| match compare_att_entries(ix, &a.0, &b.0) {
            Ok(v) => v.cmp(&0),
            Err(e) => {
                err.get_or_insert(e);
                std::cmp::Ordering::Equal
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        let mut i = 0;
        while i < all.len() {
            let mut j = i + 1;
            while j < all.len() && compare_att_entries(ix, &all[i].0, &all[j].0)? == 0 {
                j += 1;
            }
            let mut tids: Vec<Tid> = all[i..j].iter().map(|e| e.1).collect();
            tids.sort_unstable();
            tids.dedup();
            self.entry_insert(&all[i].0, &tids)?;
            i = j;
        }
        Ok(())
    }

    /// `ginEntryInsert`: add `items` (sorted, distinct) under `key`.
    pub(crate) fn entry_insert(&mut self, key: &Key, items: &[Tid]) -> Result<()> {
        let t = Tree::Entry(key);
        let mut stack = self.find_leaf_insert(&t)?;
        let leaf = stack.len() - 1;
        let (found, off) = self.locate_leaf_entry(key, &stack[leaf].page[..])?;
        stack[leaf].off = off;
        let blk = stack[leaf].blk;
        let (tuple, delete) = if found {
            let old = nbtree::item(&stack[leaf].page[..], off).to_vec();
            if is_posting_tree(&old) {
                // the leaf goes before the posting tree is locked
                self.unlock(blk)?;
                return self.insert_item_pointers(tuple_block(&old), items);
            }
            // matches gininsert.c ginEntryInsert
            self.conflict_in(blk)?;
            (self.add_to_leaf_tuple(&old, items, blk)?, true)
        } else {
            self.conflict_in(blk)?;
            let t = self.fresh_leaf_tuple(key, items, blk)?;
            if let Some(s) = self.stats.as_mut() {
                s.n_entries += 1;
            }
            (t, false)
        };
        self.insert_value(&t, &mut stack, &mut Payload::Entry { tuple, delete })
    }

    /// `addItemPointersToLeafTuple` (on entry leaf `entryblk`).
    fn add_to_leaf_tuple(&mut self, old: &[u8], items: &[Tid], entryblk: u32) -> Result<Vec<u8>> {
        let key = tuple_key(self.ix, old)?;
        let olditems = read_posting(self.ix, old)?;
        let all = postinglist::merge(items, &olditems);
        let (seg, n) = postinglist::compress(&all, GIN_MAX_ITEM_SIZE);
        if n == all.len()
            && let Some(t) = form_tuple(self.ix, &key, &seg, all.len(), false)?
        {
            return Ok(t);
        }
        let root = self.create_posting_tree(&olditems, entryblk)?;
        self.insert_item_pointers(root, items)?;
        let mut t = form_tuple(self.ix, &key, &[], 0, true)?.unwrap();
        set_posting_tree(&mut t, root);
        Ok(t)
    }

    /// `buildFreshLeafTuple` (on entry leaf `entryblk`).
    fn fresh_leaf_tuple(&mut self, key: &Key, items: &[Tid], entryblk: u32) -> Result<Vec<u8>> {
        let (seg, n) = postinglist::compress(items, GIN_MAX_ITEM_SIZE);
        if n == items.len()
            && let Some(t) = form_tuple(self.ix, key, &seg, n, false)?
        {
            return Ok(t);
        }
        let mut t = form_tuple(self.ix, key, &[], 0, true)?.unwrap();
        let root = self.create_posting_tree(items, entryblk)?;
        set_posting_tree(&mut t, root);
        Ok(t)
    }
}
