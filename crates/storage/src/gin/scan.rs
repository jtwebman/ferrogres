//! What a GIN bitmap scan reads (src/backend/access/gin/ginget.c
//! `startScanEntry`, `collectMatchBitmap`, `scanPostingTree`,
//! `scanPendingInsert`). Deciding which rows match (consistent functions)
//! is the caller's.

use super::btree::{Level, Tree, leaf_items, posting_item};
use super::*;

/// How [`matching_tids`] walks the entries from its start key.
pub enum Walk<'a> {
    /// Every entry of the column (`GIN_CAT_EMPTY_QUERY`); with `all`
    /// (`GIN_SEARCH_MODE_ALL`) stop at the NULL-item placeholder.
    Column { all: bool },
    /// A partial match: `cmp(index key)` is the opclass's
    /// comparePartial: 0 match, < 0 skip, > 0 stop.
    Partial(&'a mut dyn FnMut(&Datum) -> Result<i32>),
}

/// The TIDs stored under exactly `key` (an equality scan entry), as
/// serializable transaction `ssi` (if any) reads them: it SIREAD-locks
/// the key's posting tree root, else its entry leaf page (`startScanEntry`).
pub fn entry_tids(c: &Cluster, ix: &GinIndex, key: &Key, ssi: Option<u64>) -> Result<Vec<Tid>> {
    let mut pool = c.buffers.lock();
    let rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    };
    let stack = rel.find_leaf(&Tree::Entry(key))?;
    let Level {
        blk, page: leaf, ..
    } = &stack[stack.len() - 1];
    let (found, off) = rel.locate_leaf_entry(key, &leaf[..])?;
    let t = found.then(|| nbtree::item(&leaf[..], off));
    let lock = |b| crate::predicate::lock_page(c, ssi, &ix.loc, Some(b));
    match t {
        Some(t) if is_posting_tree(t) => {
            lock(tuple_block(t));
            rel.posting_tree_tids(tuple_block(t))
        }
        Some(t) => {
            lock(*blk);
            read_posting(ix, t)
        }
        None => {
            lock(*blk);
            Ok(Vec::new())
        }
    }
}

/// `collectMatchBitmap`: the TIDs of the entries from `start` on (same
/// column) that `walk` accepts, sorted and unique. `ssi` SIREAD-locks
/// the entry leaf pages read and the posting tree roots.
pub fn matching_tids(
    c: &Cluster,
    ix: &GinIndex,
    start: &Key,
    walk: Walk,
    ssi: Option<u64>,
) -> Result<Vec<Tid>> {
    let mut walk = walk;
    if matches!(walk, Walk::Partial(_)) && start.cat != GIN_CAT_NORM_KEY {
        return Ok(Vec::new());
    }
    let mut pool = c.buffers.lock();
    let rel = Rel {
        pool: &mut pool,
        c,
        ix,
        stats: None,
        x: None,
    };
    let stack = rel.find_leaf(&Tree::Entry(start))?;
    let lv = &stack[stack.len() - 1];
    let lock = |b| crate::predicate::lock_page(c, ssi, &ix.loc, Some(b));
    lock(lv.blk);
    let mut page = lv.page.clone();
    let (_, mut off) = rel.locate_leaf_entry(start, &page[..])?;
    let mut out: Vec<Tid> = Vec::new();
    loop {
        if off > page::max_offset(&page[..]) {
            if is_rightmost(&page[..]) {
                break;
            }
            lock(rightlink(&page[..]));
            page = rel.read(rightlink(&page[..]))?;
            off = 1;
            continue;
        }
        let t = nbtree::item(&page[..], off);
        if tuple_attnum(ix, t)? != start.attnum {
            break;
        }
        let k = tuple_key(ix, t)?;
        match &mut walk {
            Walk::Partial(cmp) => {
                if k.cat != GIN_CAT_NORM_KEY {
                    break;
                }
                let r = cmp(k.datum.as_ref().unwrap())?;
                if r > 0 {
                    break;
                }
                if r < 0 {
                    off += 1;
                    continue;
                }
            }
            Walk::Column { all } => {
                if *all && k.cat == GIN_CAT_NULL_ITEM {
                    break;
                }
            }
        }
        if is_posting_tree(t) {
            lock(tuple_block(t));
            out.extend(rel.posting_tree_tids(tuple_block(t))?);
        } else {
            out.extend(read_posting(ix, t)?);
        }
        off += 1;
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

impl Rel<'_> {
    /// `scanPostingTree`: every TID of the posting tree at `root`.
    fn posting_tree_tids(&self, root: u32) -> Result<Vec<Tid>> {
        let mut p = self.read(root)?;
        while !is_leaf(&p[..]) {
            let child = posting_item(&p[..], 1).0;
            p = self.read(child)?;
        }
        let mut out = Vec::new();
        loop {
            if flags(&p[..]) & GIN_DELETED == 0 {
                out.extend(leaf_items(&p[..]));
            }
            if is_rightmost(&p[..]) {
                return Ok(out);
            }
            p = self.read(rightlink(&p[..]))?;
        }
    }
}

/// The fast-update pending list: each heap row's entries (in list
/// order, a row's entries sorted), oldest row first. `ssi` SIREAD-locks
/// the metapage, which every pending-list insert conflicts on.
pub fn pending_rows(c: &Cluster, ix: &GinIndex, ssi: Option<u64>) -> Result<Vec<(Tid, Vec<Key>)>> {
    let pool = c.buffers.lock();
    crate::predicate::lock_page(c, ssi, &ix.loc, Some(GIN_METAPAGE_BLKNO));
    let meta = read_meta(&read_page(&pool, c, ix, GIN_METAPAGE_BLKNO)?[..]);
    let mut out: Vec<(Tid, Vec<Key>)> = Vec::new();
    let mut blk = meta.head;
    while blk != INVALID_BLOCK {
        let p = read_page(&pool, c, ix, blk)?;
        if flags(&p[..]) & GIN_DELETED == 0 {
            for off in 1..=page::max_offset(&p[..]) {
                let t = nbtree::item(&p[..], off);
                let tid = read_tid(t, 0);
                let k = tuple_key(ix, t)?;
                match out.last_mut() {
                    Some((last, keys)) if *last == tid => keys.push(k),
                    _ => out.push((tid, vec![k])),
                }
            }
        }
        blk = rightlink(&p[..]);
    }
    Ok(out)
}
