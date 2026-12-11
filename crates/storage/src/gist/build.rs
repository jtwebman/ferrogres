//! `CREATE INDEX` for GiST (src/backend/access/gist/gistbuild.c): when
//! every key column's opclass has a sortsupport proc (and `buffering` is
//! not `on`), the rows are sorted and packed bottom-up
//! (`gist_indexsortbuild`); otherwise each row is inserted with the
//! fillfactor's free space kept (`gistBuildCallback`).
//!
//! ponytail: `buffering = on` builds by plain inserts (stock switches to
//! its buffered build after 4096 rows, so bigger such indexes differ in
//! layout; both are valid).

use super::*;
use std::cmp::Ordering;

/// One heap row's index column values.
pub struct BuildRow {
    pub tid: Tid,
    pub values: Vec<Key>,
}

/// `GIST_SORTED_BUILD_PAGE_NUM`.
const SORTED_BUILD_PAGE_NUM: usize = 4;

/// How to build (`GiSTOptions`).
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub fillfactor: usize,
    /// `buffering = on`.
    pub buffering_on: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            fillfactor: GIST_DEFAULT_FILLFACTOR,
            buffering_on: false,
        }
    }
}

/// Whether stock would sort: all key columns have sortsupport.
pub fn sorted(ix: &GistIndex, opts: Options) -> bool {
    !opts.buffering_on && ix.ops.iter().all(|o| o.has_sortsupport())
}

/// `gistbuild` into index `ix` (empty, or holding the one empty page a
/// new relfilenode starts with): returns the number of index tuples.
pub fn build(c: &Cluster, ix: &GistIndex, rows: Vec<BuildRow>, opts: Options) -> Result<f64> {
    let n = rows.len() as f64;
    let mut tuples = Vec::with_capacity(rows.len());
    for r in rows {
        let mut t = ix.form_tuple(&r.values, true)?;
        write_tid(&mut t, 0, r.tid);
        tuples.push(t);
    }
    let mut pool = c.buffers.write(&c.io);
    let have = pool.nblocks(&c.smgr, ix.loc, Fork::Main)?;
    if have > 1 {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "index \"%s\" already contains data", &ix.name
        ));
    }
    let mut rel = Rel::new(&mut pool, c, ix);
    if sorted(ix, opts) {
        rel.sorted_build(tuples, have)?;
    } else {
        let mut root = new_page();
        init_page(&mut root[..], F_LEAF);
        if have == 0 {
            rel.alloc(F_LEAF)?;
        }
        rel.write(GIST_ROOT_BLKNO, &root[..])?;
        let freespace = BLCKSZ * (100 - opts.fillfactor) / 100;
        for t in tuples {
            rel.doinsert(t, freespace, true)?;
        }
    }
    Ok(n)
}

/// An empty index in `fork` of `loc` (`gistbuildempty`; what a build of
/// an empty table writes).
pub fn build_empty(c: &Cluster, loc: RelFileLocator, fork: Fork) -> Result<()> {
    let mut pool = c.buffers.write(&c.io);
    pool.extend(&c.smgr, loc, fork, |p| init_page(p, F_LEAF))?;
    Ok(())
}

/// `GistSortedBuildLevelState`.
struct Level {
    pages: Vec<Page>,
    current: usize,
    last_blkno: u32,
}

impl Level {
    fn new(f: u16) -> Level {
        let mut p = new_page();
        init_page(&mut p[..], f);
        Level {
            pages: vec![p],
            current: 0,
            last_blkno: 0,
        }
    }
}

/// The sort order of a sorted build (`comparetup_index_btree` with the
/// opclasses' sortsupport, NULLs last, then heap TID).
fn compare(ix: &GistIndex, a: &[u8], b: &[u8]) -> Result<Ordering> {
    let (ka, kb) = (
        nbtree::deform(a, ix.key_atts(), ix.nkey)?,
        nbtree::deform(b, ix.key_atts(), ix.nkey)?,
    );
    for i in 0..ix.nkey {
        let o = match (&ka[i], &kb[i]) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => ix.ops[i].sort_cmp(x, y)?,
        };
        if o != Ordering::Equal {
            return Ok(o);
        }
    }
    Ok(heap_tid(a).cmp(&heap_tid(b)))
}

impl Rel<'_> {
    /// `gist_indexsortbuild`.
    fn sorted_build(&mut self, mut tuples: Vec<Vec<u8>>, have: u32) -> Result<()> {
        let ix = self.ix;
        let mut err = None;
        tuples.sort_by(|a, b| {
            compare(ix, a, b).unwrap_or_else(|e| {
                err.get_or_insert(e);
                Ordering::Equal
            })
        });
        if let Some(e) = err {
            return Err(e);
        }
        // block 0 is the root's
        if have == 0 {
            self.alloc(F_LEAF)?;
        }
        let mut levels = vec![Level::new(F_LEAF)];
        for t in tuples {
            self.level_add(&mut levels, 0, t)?;
        }
        let mut l = 0;
        while l + 1 < levels.len() || levels[l].current != 0 {
            self.level_flush(&mut levels, l)?;
            l += 1;
        }
        let mut root = levels[l].pages[0].clone();
        crate::xlog::set_page_lsn(&mut root[..], super::BUILD_LSN);
        self.write(GIST_ROOT_BLKNO, &root[..])
    }

    /// `gist_indexsortbuild_levelstate_add`.
    fn level_add(&mut self, levels: &mut Vec<Level>, l: usize, t: Vec<u8>) -> Result<()> {
        let need = tuple_size(&t) + ITEMID;
        let cur = levels[l].current;
        if nbtree::free_space(&levels[l].pages[cur][..]) < need {
            let old_flags = flags(&levels[l].pages[cur][..]);
            if cur + 1 == SORTED_BUILD_PAGE_NUM {
                self.level_flush(levels, l)?;
            } else {
                levels[l].current += 1;
            }
            let lv = &mut levels[l];
            if lv.pages.len() <= lv.current {
                lv.pages.push(new_page());
            }
            init_page(&mut lv.pages[lv.current][..], old_flags);
        }
        let lv = &mut levels[l];
        fill_buffer(&mut lv.pages[lv.current][..], &[t])
    }

    /// `gist_indexsortbuild_levelstate_flush`: write out level `l`'s
    /// pages (split anew by picksplit if there are several) and add their
    /// downlinks to the level above.
    fn level_flush(&mut self, levels: &mut Vec<Level>, l: usize) -> Result<()> {
        let lv = &levels[l];
        let isleaf = is_leaf(&lv.pages[0][..]);
        let mut itvec = Vec::new();
        for p in &lv.pages[..=lv.current] {
            itvec.extend(page_items(&p[..]));
        }
        let dist = if lv.current > 0 {
            self.ix.split(&itvec)?
        } else {
            let refs: Vec<&[u8]> = itvec.iter().map(|t| &t[..]).collect();
            vec![split::SplitPage {
                itup: self.ix.union_tuple(&refs)?,
                list: itvec,
            }]
        };
        levels[l].current = 0;
        for d in dist {
            let mut p = new_page();
            init_page(&mut p[..], if isleaf { F_LEAF } else { 0 });
            for (i, t) in d.list.iter().enumerate() {
                if !nbtree::add_item(&mut p[..], t, tuple_size(t), i as u16 + 1) {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "failed to add item to index page in \"%s\"", &self.ix.name
                    ));
                }
            }
            if levels[l].last_blkno != 0 {
                set_rightlink(&mut p[..], levels[l].last_blkno);
            }
            let blkno = self.alloc(0)?;
            // (what an unlogged index keeps: gist_indexsortbuild's PageSetLSN)
            crate::xlog::set_page_lsn(&mut p[..], super::BUILD_LSN);
            self.write(blkno, &p[..])?;
            let mut u = d.itup;
            let off = u16_at(&u, 4);
            write_tid(&mut u, 0, (blkno, off));
            levels[l].last_blkno = blkno;
            if l + 1 == levels.len() {
                levels.push(Level::new(0));
            }
            self.level_add(levels, l + 1, u)?;
        }
        Ok(())
    }
}
