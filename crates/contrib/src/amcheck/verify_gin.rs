//! verify_gin.c: `gin_index_check`, with the GIN layout it reads (gin_private.h,
//! ginpostinglist.c).

use super::open_index;
use super::verify_nbtree::MAX_INDEX_TUPLES_PER_PAGE;
use crate::inspect::{
    HEADER_SIZE, LP_NORMAL, index_deform, is_new, item_id, max_off, u16_at, u32_at,
};
use crate::pageinspect::gin_segment;
use ext::storage::{Attribute, BLCKSZ, Fork, KeyOrder, Relation, Storage};
use ext::{Cx, Datum, Error, Level, Result, args, error, report, sqlstate};

type Tid = (u32, u16);

const GIN_AM_OID: u32 = 2742;
const GIN_ROOT_BLKNO: u32 = 1;
const INVALID_BLOCK: u32 = u32::MAX;
const GIN_LEAF: u16 = 2;
const GIN_DELETED: u16 = 4;
const GIN_COMPRESSED: u16 = 128;
const GIN_SPECIAL: usize = BLCKSZ - 8;
const GIN_CAT_NORM_KEY: i8 = 0;
/// `GIN_TREE_POSTING`: t_tid offset of a tuple pointing at a posting tree.
const GIN_TREE_POSTING: u16 = 0xffff;
const GIN_ITUP_COMPRESSED: u32 = 1 << 31;
/// Where a data page's items start (`GinDataPageGetData`).
const DATA_START: usize = HEADER_SIZE.next_multiple_of(8) + 8;

// ---- pages and tuples ----

fn read_tid(b: &[u8], at: usize) -> Tid {
    (
        (u16_at(b, at) as u32) << 16 | u16_at(b, at + 2) as u32,
        u16_at(b, at + 4),
    )
}
fn flags(p: &[u8]) -> u16 {
    u16_at(p, GIN_SPECIAL + 6)
}
fn rightlink(p: &[u8]) -> u32 {
    u32_at(p, GIN_SPECIAL)
}
/// `maxoff` of the special space (PostingItems on internal data pages).
fn opaque_maxoff(p: &[u8]) -> u16 {
    u16_at(p, GIN_SPECIAL + 4)
}
/// `GinDataPageGetRightBound`.
fn right_bound(p: &[u8]) -> Tid {
    read_tid(p, HEADER_SIZE)
}
/// `GinDataPageGetPostingItem(page, i)`: (child block, key).
fn posting_item(p: &[u8], i: u16) -> (u32, Tid) {
    let at = DATA_START + (i as usize - 1) * 10;
    (read_tid(p, at).0, read_tid(p, at + 4))
}
/// `ginPostingListDecodeAllSegments`.
fn decode_all(mut b: &[u8]) -> Vec<Tid> {
    let mut out = Vec::new();
    while b.len() >= 8 {
        let (tids, size) = gin_segment(b);
        out.extend(tids);
        if size > b.len() {
            break;
        }
        b = &b[size..];
    }
    out
}
/// `GinDataLeafPageGetItems`.
fn leaf_items(p: &[u8]) -> Vec<Tid> {
    if flags(p) & GIN_COMPRESSED != 0 {
        let lower = (u16_at(p, 12) as usize).clamp(DATA_START, BLCKSZ);
        decode_all(&p[DATA_START..lower])
    } else {
        (0..opaque_maxoff(p) as usize)
            .map(|i| read_tid(p, DATA_START + 6 * i))
            .collect()
    }
}
/// `IndexTupleSize`.
fn tuple_size(t: &[u8]) -> usize {
    (u16_at(t, 6) & 0x1FFF) as usize
}
/// `GinIsPostingTree`.
fn is_posting_tree(t: &[u8]) -> bool {
    u16_at(t, 4) == GIN_TREE_POSTING
}
/// `GinGetPostingTree` / `GinGetDownlink`.
fn tuple_block(t: &[u8]) -> u32 {
    read_tid(t, 0).0
}

/// An entry key: column, null category and (for normal keys) the value.
struct Key {
    attnum: u16,
    cat: i8,
    datum: Option<Datum>,
}

/// What reading entry tuples needs (`GinState`).
struct Gin<'a> {
    st: &'a dyn Storage,
    rel: Relation,
    /// Per column: the storage of its keys.
    keys: Vec<Attribute>,
    order: Vec<KeyOrder>,
}

impl Gin<'_> {
    fn corrupted(&self, t: &[u8]) -> Error {
        error!(
            sqlstate::INDEX_CORRUPTED,
            "corrupted index tuple of size %zu",
            t.len()
        )
    }

    /// `ginstate->tupdesc[attnum - 1]`.
    fn tupdesc(&self, attnum: u16) -> Vec<Attribute> {
        let key = self.keys[attnum as usize - 1].clone();
        if self.keys.len() == 1 {
            return vec![key];
        }
        let attnum = Attribute {
            name: "attnum".into(),
            typid: ext::typoid::INT2,
            len: 2,
            byval: true,
            align: b's',
        };
        vec![attnum, key]
    }

    /// `gintuple_get_attrnum` + `gintuple_get_key`.
    fn tuple_key(&self, t: &[u8]) -> Result<Key> {
        let attnum = if self.keys.len() == 1 {
            1
        } else {
            let v = index_deform(self.st, &self.rel, t, &self.tupdesc(1)[..1])?;
            let n = v[0].as_ref().map_or(0, |d| d.as_i16() as u16);
            if n == 0 || n as usize > self.keys.len() {
                return Err(self.corrupted(t));
            }
            n
        };
        let mut v = index_deform(self.st, &self.rel, t, &self.tupdesc(attnum))?;
        let datum = v.pop().flatten();
        let cat = match datum {
            Some(_) => GIN_CAT_NORM_KEY,
            None => {
                // GinCategoryOffset
                let data = if u16_at(t, 6) & 0x8000 != 0 { 16 } else { 8 };
                let at = data + if self.keys.len() == 1 { 0 } else { 2 };
                *t.get(at).ok_or_else(|| self.corrupted(t))? as i8
            }
        };
        Ok(Key { attnum, cat, datum })
    }

    /// `ginCompareAttEntries`.
    fn compare(&self, a: &Key, b: &Key) -> Result<i32> {
        if a.attnum != b.attnum {
            return Ok(if a.attnum < b.attnum { -1 } else { 1 });
        }
        if a.cat != b.cat {
            return Ok(if a.cat < b.cat { -1 } else { 1 });
        }
        match (&a.datum, &b.datum) {
            (Some(x), Some(y)) if a.cat == GIN_CAT_NORM_KEY => {
                self.order[a.attnum as usize - 1].cmp.compare(x, y)
            }
            _ => Ok(0),
        }
    }

    /// `ginReadTuple`: the TIDs of a leaf tuple's posting list.
    fn read_posting(&self, t: &[u8]) -> Result<Vec<Tid>> {
        let raw = read_tid(t, 0).0;
        let n = u16_at(t, 4) as usize;
        let off = (raw & !GIN_ITUP_COMPRESSED) as usize;
        let size = tuple_size(t).min(t.len());
        if off > size {
            return Err(self.corrupted(t));
        }
        if raw & GIN_ITUP_COMPRESSED == 0 {
            // pre-9.4 format: plain ItemPointerData
            return Ok((0..n)
                .filter(|i| off + i * 6 + 6 <= size)
                .map(|i| read_tid(t, off + i * 6))
                .collect());
        }
        if n == 0 {
            return Ok(Vec::new());
        }
        let b = &t[off..size];
        let seg = if b.len() >= 8 {
            (8 + (u16_at(b, 6) as usize).next_multiple_of(2)).min(b.len())
        } else {
            0
        };
        let items = decode_all(&b[..seg]);
        if items.len() != n {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "number of items mismatch in GIN entry tuple, %d in tuple header, %d decoded",
                n as i32,
                items.len() as i32
            ));
        }
        Ok(items)
    }

    fn page(&self, blk: u32) -> Result<ext::storage::Page> {
        self.st.read_page(&self.rel, Fork::Main, blk)
    }

    fn name(&self) -> &str {
        self.rel.name.as_str()
    }

    /// `PageGetItemIdCareful` (verify_gin.c): the item's bytes.
    fn item<'p>(&self, blk: u32, p: &'p [u8], off: u16) -> Result<&'p [u8]> {
        let id = item_id(p, off);
        let bad = |msg: &'static str| {
            Error::new(
                Level::Error,
                sqlstate::INDEX_CORRUPTED,
                msg,
                args![self.name()],
            )
            .detail(
                "Index tid=(%u,%u) lp_off=%u, lp_len=%u lp_flags=%u.",
                args![
                    blk,
                    off as u32,
                    id.off as u32,
                    id.len as u32,
                    id.flags as u32
                ],
            )
        };
        if id.off as usize + id.len as usize > GIN_SPECIAL {
            return Err(bad(
                "line pointer points past end of tuple space in index \"%s\"",
            ));
        }
        if id.flags != LP_NORMAL || id.len == 0 {
            return Err(bad("invalid line pointer storage in index \"%s\""));
        }
        Ok(&p[id.off as usize..id.off as usize + id.len as usize])
    }

    /// `check_index_page`.
    fn check_page(&self, p: &[u8], blk: u32) -> Result<()> {
        let err = |msg: &'static str| {
            Error::new(
                Level::Error,
                sqlstate::INDEX_CORRUPTED,
                msg,
                args![self.name(), blk],
            )
        };
        let corrupt = |msg| Err(err(msg).hint("Please REINDEX it.", vec![]));
        if is_new(p) {
            return corrupt("index \"%s\" contains unexpected zero page at block %u");
        }
        if u16_at(p, 16) as usize != GIN_SPECIAL {
            return corrupt("index \"%s\" contains corrupted page at block %u");
        }
        let f = flags(p);
        let msg = if f & GIN_DELETED != 0 {
            if f & GIN_LEAF == 0 {
                Some("index \"%s\" has deleted internal page %u")
            } else if max_off(p) > 0 {
                Some("index \"%s\" has deleted page %u with tuples")
            } else {
                None
            }
        } else if max_off(p) > MAX_INDEX_TUPLES_PER_PAGE {
            Some("index \"%s\" has page %u with exceeding count of tuples")
        } else {
            None
        };
        match msg {
            Some(m) => Err(err(m)),
            None => Ok(()),
        }
    }

    /// `gin_check_posting_tree_parent_keys_consistency`.
    fn check_posting_tree(&self, root: u32) -> Result<()> {
        let name = self.name();
        let mut leafdepth = -1;
        let mut stack = vec![GinItem::<Tid> {
            depth: 0,
            parent: None,
            parentblk: INVALID_BLOCK,
            blkno: root,
        }];
        while let Some(it) = stack.pop() {
            let p = self.page(it.blkno)?;
            let p = &p[..];
            // ItemPointerIsValid: the rightmost downlink's key is (0, 0)
            let parentkey = it.parent.filter(|k| k.1 != 0);
            if flags(p) & GIN_LEAF != 0 {
                if leafdepth == -1 {
                    leafdepth = it.depth;
                } else if it.depth != leafdepth {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "index \"%s\": internal pages traversal encountered leaf page unexpectedly on block %u",
                        name,
                        it.blkno
                    ));
                }
                let list = leaf_items(p);
                if let (Some(k), Some(last)) = (parentkey, list.last())
                    && k < *last
                {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "index \"%s\": tid exceeds parent's high key in postingTree leaf on block %u",
                        name,
                        it.blkno
                    ));
                }
                continue;
            }
            let maxoff = opaque_maxoff(p);
            let rightlink = rightlink(p);
            let pd_lower = u16_at(p, 12);
            // the C divides in size_t, so a short pd_lower wraps around
            let lowersize = pd_lower as i64 - HEADER_SIZE as i64;
            if (lowersize - 8) as u64 / 10 != maxoff as u64 {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" has unexpected pd_lower %u in posting tree block %u with maxoff %u)",
                    name,
                    pd_lower as u32,
                    it.blkno,
                    maxoff as u32
                ));
            }
            let bound = right_bound(p);
            if let Some(k) = parentkey
                && rightlink != INVALID_BLOCK
                && k != bound
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\": posting tree page's high key (%u, %u) doesn't match the downlink on block %u (parent blk %u, key (%u, %u))",
                    name,
                    bound.0,
                    bound.1 as u32,
                    it.blkno,
                    it.parentblk,
                    k.0,
                    k.1 as u32
                ));
            }
            for i in 1..=maxoff {
                let (child, key) = posting_item(p, i);
                if i == maxoff && rightlink == INVALID_BLOCK {
                    if key != (0, 0) {
                        return Err(error!(
                            sqlstate::INDEX_CORRUPTED,
                            "index \"%s\": rightmost posting tree page (blk %u) has unexpected last key (%u, %u)",
                            name,
                            it.blkno,
                            key.0,
                            key.1 as u32
                        ));
                    }
                } else if i != 1 && key < posting_item(p, i - 1).1 {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "index \"%s\" has wrong tuple order in posting tree, block %u, offset %u",
                        name,
                        it.blkno,
                        i as u32
                    ));
                }
                if i == maxoff
                    && let Some(k) = parentkey
                    && k < key
                {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "index \"%s\": posting item exceeds parent's high key in postingTree internal page on block %u offset %u",
                        name,
                        it.blkno,
                        i as u32
                    ));
                }
                stack.push(GinItem {
                    depth: it.depth + 1,
                    parent: Some(key),
                    parentblk: it.blkno,
                    blkno: child,
                });
            }
        }
        Ok(())
    }

    /// `gin_refind_parent`.
    fn refind_parent(&self, parentblk: u32, child: u32) -> Result<Option<Vec<u8>>> {
        let p = self.page(parentblk)?;
        if flags(&p[..]) & GIN_LEAF != 0 {
            return Ok(None);
        }
        for o in 1..=max_off(&p[..]) {
            let t = self.item(parentblk, &p[..], o)?;
            if tuple_block(t) == child {
                return Ok(Some(t.to_vec()));
            }
        }
        Ok(None)
    }
}

/// `GinScanItem` / `GinPostingTreeScanItem`.
struct GinItem<K> {
    depth: i32,
    parent: Option<K>,
    parentblk: u32,
    blkno: u32,
}

/// `gin_index_check` (`gin_check_parent_keys_consistency`). The stack is a
/// Vec popped from the end, which visits pages in the C's order.
// matches contrib/amcheck/verify_gin.c gin_check_parent_keys_consistency
pub(super) fn gin_index_check(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let (st, rel) = open_index(cx, a, GIN_AM_OID)?;
    let g = Gin {
        st,
        keys: st.attributes(&rel)?,
        order: st.index_key_order(&rel)?,
        rel,
    };
    let name = g.name();
    let mut leafdepth = -1;
    let mut stack = vec![GinItem::<Vec<u8>> {
        depth: 0,
        parent: None,
        parentblk: INVALID_BLOCK,
        blkno: GIN_ROOT_BLKNO,
    }];
    while let Some(mut it) = stack.pop() {
        let p = g.page(it.blkno)?;
        let p = &p[..];
        let maxoff = max_off(p);
        let rightlink = rightlink(p);
        let leaf = flags(p) & GIN_LEAF != 0;
        g.check_page(p, it.blkno)?;
        // the page split since we read the parent: visit the right sibling too
        if let Some(pt) = &it.parent {
            let pk = g.tuple_key(pt)?;
            let mk = g.tuple_key(g.item(it.blkno, p, maxoff)?)?;
            if rightlink != INVALID_BLOCK && g.compare(&mk, &pk)? < 0 {
                stack.push(GinItem {
                    depth: it.depth,
                    parent: it.parent.clone(),
                    parentblk: it.parentblk,
                    blkno: rightlink,
                });
            }
        }
        if leaf {
            if leafdepth == -1 {
                leafdepth = it.depth;
            } else if it.depth != leafdepth {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\": internal pages traversal encountered leaf page unexpectedly on block %u",
                    name,
                    it.blkno
                ));
            }
        }
        let mut prev: Option<Key> = None;
        for i in 1..=maxoff {
            let id = item_id(p, i);
            let t = g.item(it.blkno, p, i)?;
            if (id.len as usize).next_multiple_of(8) != tuple_size(t).next_multiple_of(8) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" has inconsistent tuple sizes, block %u, offset %u",
                    name,
                    it.blkno,
                    i as u32
                ));
            }
            let cur = g.tuple_key(t)?;
            if let Some(pk) = &prev
                && !(i == maxoff && rightlink == INVALID_BLOCK && !leaf)
                && g.compare(pk, &cur)? >= 0
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" has wrong tuple order on entry tree page, block %u, offset %u, rightlink %u",
                    name,
                    it.blkno,
                    i as u32,
                    rightlink
                ));
            }
            if i == maxoff
                && let Some(pt) = &it.parent
                && g.compare(&cur, &g.tuple_key(pt)?)? > 0
            {
                // maybe a concurrent split: re-read the parent's downlink
                it.parent = g.refind_parent(it.parentblk, it.blkno)?;
                match &it.parent {
                    None => cx.notice(report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "Unable to find parent tuple for block %u on block %u due to concurrent split",
                        it.blkno,
                        it.parentblk
                    )),
                    Some(pt) => {
                        if g.compare(&cur, &g.tuple_key(pt)?)? > 0 {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "index \"%s\" has inconsistent records on page %u offset %u",
                                name,
                                it.blkno,
                                i as u32
                            ));
                        }
                    }
                }
            }
            if !leaf {
                stack.push(GinItem {
                    depth: it.depth + 1,
                    // the last tuple of a level has no high key
                    parent: (i != maxoff || rightlink != INVALID_BLOCK).then(|| t.to_vec()),
                    parentblk: it.blkno,
                    blkno: tuple_block(t),
                });
            } else if is_posting_tree(t) {
                g.check_posting_tree(tuple_block(t))?;
            } else if g.read_posting(t)?.iter().any(|tid| tid.1 == 0) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\": posting list contains invalid heap pointer on block %u",
                    name,
                    it.blkno
                ));
            }
            prev = Some(cur);
        }
    }
    Ok(Some(Datum::from_word(0)))
}
