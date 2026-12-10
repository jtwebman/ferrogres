//! contrib/amcheck (verify_common.c, verify_nbtree.c, verify_gin.c, verify_heapam.c).
//!
//! ponytail: no heavyweight locks (a check sees whatever pages are on disk at
//! each read); heapallindexed fingerprints in a HashSet, not a Bloom filter.

use super::funcs::{FnCx, Native, Rows};
use errors::{PgError, Result, args, error, sqlstate};
use std::collections::HashSet;
use storage::nbtree::{self, BtIndex, ScanInsert};
use storage::{BLCKSZ, Fork, RelFileLocator, Snapshot, Tid, gin, heap, page};
use types::Datum;

// ---- relation and page access ----

type Row = Vec<Option<Datum>>;

fn rows(v: Vec<Row>) -> Result<Rows> {
    Ok(Box::new(v.into_iter().map(Ok)))
}

fn s(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

fn txt(v: impl AsRef<str>) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_ref().as_bytes().to_vec()))
}

fn i32d(v: i64) -> Option<Datum> {
    Some(Datum::from_i32(v as i32))
}

fn i64d(v: i64) -> Option<Datum> {
    Some(Datum::from_i64(v))
}

fn max_off(p: &[u8]) -> u16 {
    page::max_offset(p)
}

struct BtOpaque {
    prev: u32,
    next: u32,
    level: u32,
    flags: u16,
}

fn bt_opaque(p: &[u8]) -> BtOpaque {
    let o = BLCKSZ - 16;
    let u32_at = |o: usize| u32::from_le_bytes(p[o..o + 4].try_into().unwrap());
    BtOpaque {
        prev: u32_at(o),
        next: u32_at(o + 4),
        level: u32_at(o + 8),
        flags: u16::from_le_bytes([p[o + 12], p[o + 13]]),
    }
}

struct Rel<'a> {
    relid: storage::Oid,
    /// `None` for a relation without storage.
    loc: Option<RelFileLocator>,
    cluster: &'a storage::Cluster,
    name: String,
    relkind: u8,
    relam: storage::Oid,
}

fn open<'a>(cx: &'a FnCx, relid: storage::Oid) -> Result<Rel<'a>> {
    let cat = cx.io.cat;
    let r = cat.rel(relid).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not open relation with OID %u", relid
        )
    })?;
    let c = cx.env()?.xact.cluster();
    Ok(Rel {
        relid,
        loc: if matches!(r.relkind, b'r' | b'i' | b'S' | b't' | b'm') {
            Some(cat.locator(c, relid)?)
        } else {
            None
        },
        cluster: c,
        name: r.relname.clone(),
        relkind: r.relkind,
        relam: r.relam,
    })
}

impl Rel<'_> {
    fn nblocks(&self, f: Fork) -> Result<u32> {
        self.cluster.fork_nblocks(self.loc.unwrap(), f)
    }
    fn page(&self, f: Fork, blk: u32) -> Result<Box<[u8; BLCKSZ]>> {
        self.cluster.read_page(self.loc.unwrap(), f, blk)
    }
}

const BTREE_AM_OID: u32 = 403;
const GIN_AM_OID: u32 = 2742;
const BTP_LEAF: u16 = 1;
const BTP_DELETED: u16 = 4;
const BTP_META: u16 = 8;

fn am_name(am: u32) -> &'static str {
    match am {
        403 => "btree",
        405 => "hash",
        783 => "gist",
        2742 => "gin",
        3580 => "brin",
        4000 => "spgist",
        _ => "unknown",
    }
}

/// `amcheck_index_mainfork_expected` and the checks before it in verify_common.c.
fn open_index<'a>(cx: &'a FnCx, a: &[Option<Datum>], am: u32) -> Result<Rel<'a>> {
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'i' | b'I') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "\"%s\" is not an index",
            r.name.as_str()
        ));
    }
    if r.relkind == b'I' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "expected index as targets for verification"
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if r.relam != am {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "expected \"%s\" index as targets for verification",
            am_name(am)
        )
        .detail(
            "Relation \"%s\" is a %s index.",
            args![r.name.as_str(), am_name(r.relam)],
        ));
    }
    if !cx.io.cat.index(r.relid).is_some_and(|i| i.indisvalid) {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "cannot check index \"%s\"",
            r.name.as_str()
        )
        .detail("Index is not valid.", vec![]));
    }
    Ok(r)
}

// ---- verify_nbtree.c ----

const INVALID_BLOCK: u32 = u32::MAX;
const P_NONE: u32 = 0;
const P_HIKEY: u16 = 1;
const BTP_ROOT: u16 = 2;
const BTP_HALF_DEAD: u16 = 16;
const BTP_HAS_GARBAGE: u16 = 64;
const BTP_INCOMPLETE_SPLIT: u16 = 128;
const BTP_HAS_FULLXID: u16 = 256;
const BT_SPECIAL: usize = BLCKSZ - 16;
/// `MaxIndexTuplesPerPage`.
const MAX_INDEX_TUPLES_PER_PAGE: u16 = ((BLCKSZ - page::HEADER_SIZE) / (8 + 4)) as u16;
/// `MaxTIDsPerBTreePage`.
const MAX_TIDS_PER_BTREE_PAGE: i64 = ((BLCKSZ - page::HEADER_SIZE - 16) / 6) as i64;

type Page = Box<[u8; BLCKSZ]>;

fn first_data_key(o: &BtOpaque) -> u16 {
    if o.next == P_NONE { 1 } else { 2 }
}
fn is_leaf(o: &BtOpaque) -> bool {
    o.flags & BTP_LEAF != 0
}
fn is_deleted(o: &BtOpaque) -> bool {
    o.flags & BTP_DELETED != 0
}
fn is_half_dead(o: &BtOpaque) -> bool {
    o.flags & BTP_HALF_DEAD != 0
}
fn p_ignore(o: &BtOpaque) -> bool {
    o.flags & (BTP_DELETED | BTP_HALF_DEAD) != 0
}
/// `offset_is_negative_infinity`.
fn neg_inf(o: &BtOpaque, off: u16) -> bool {
    !is_leaf(o) && off == first_data_key(o)
}
fn lsn(p: &[u8]) -> (u32, u32) {
    let l = page::header(p).lsn;
    ((l >> 32) as u32, l as u32)
}
/// The raw `t_tid` (`BTreeTupleGetPointsToTID` of a pivot tuple).
fn raw_tid(t: &[u8]) -> (u32, u16) {
    (
        u32::from_le_bytes([t[2], t[3], t[0], t[1]]),
        u16::from_le_bytes([t[4], t[5]]),
    )
}
/// `BTreeTupleGetPointsToTID`, formatted.
fn points_to(t: &[u8]) -> String {
    let (b, o) = if nbtree::is_pivot(t) {
        raw_tid(t)
    } else {
        nbtree::heap_tid(t).unwrap()
    };
    format!("({b},{o})")
}
fn heap_or_index(o: &BtOpaque) -> &'static str {
    if is_leaf(o) { "heap" } else { "index" }
}

/// `BtreeLastVisibleEntry`.
struct LastVisible {
    blkno: u32,
    offset: u16,
    posting: i32,
    tid: Option<Tid>,
}

impl LastVisible {
    fn new() -> Self {
        LastVisible {
            blkno: INVALID_BLOCK,
            offset: 0,
            posting: -1,
            tid: None,
        }
    }
}

/// `BtreeCheckState`.
struct BtCheck<'a> {
    r: Rel<'a>,
    ix: BtIndex,
    heap_name: String,
    allequalimage: bool,
    readonly: bool,
    heapallindexed: bool,
    rootdescend: bool,
    /// `checkunique` on a unique index: the heap and the snapshot to check
    /// visibility with.
    unique: Option<(RelFileLocator, Snapshot, &'a storage::Transaction)>,
    /// ponytail: a set of 64-bit fingerprints instead of the Bloom filter
    /// (lib/bloomfilter.c); exact but 8 bytes per index tuple.
    filter: HashSet<u64>,
    target: Page,
    targetblock: u32,
    targetlsn: (u32, u32),
    prevrightlink: u32,
    previncompletesplit: bool,
    lowkey: Option<Vec<u8>>,
}

fn bt_index_check(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let flag = |i: usize| {
        a.get(i)
            .and_then(|d| d.as_ref())
            .is_some_and(|d| d.as_bool())
    };
    bt_check(cx, a, false, flag(1), false, flag(2))
}

fn bt_index_parent_check(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let flag = |i: usize| {
        a.get(i)
            .and_then(|d| d.as_ref())
            .is_some_and(|d| d.as_bool())
    };
    bt_check(cx, a, true, flag(1), flag(2), flag(3))
}

/// `bt_index_check_callback` + `bt_check_every_level`.
// matches contrib/amcheck/verify_nbtree.c bt_index_check_callback
fn bt_check(
    cx: &FnCx,
    a: &[Option<Datum>],
    readonly: bool,
    heapallindexed: bool,
    rootdescend: bool,
    checkunique: bool,
) -> Result<Option<Datum>> {
    // ponytail: no heavyweight lock (AccessShareLock / ShareLock on the
    // table and index); bt_index_parent_check under concurrent writes can
    // report a false positive.
    let r = open_index(cx, a, BTREE_AM_OID)?;
    let cat = cx.io.cat;
    let ind = cat.index(r.relid).unwrap();
    let heap = ind.indrelid;
    if r.nblocks(Fork::Main)? == 0 {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" lacks a main relation fork",
            r.name.as_str()
        ));
    }
    let ix = crate::partsupport::btree(cat, r.cluster, r.relid)?;
    let heap_name = cat.rel(heap).map_or(String::new(), |h| h.relname.clone());
    let mut ecx = crate::brinutil::fn_cx(cx)?;
    let _restricted = restrict(&mut ecx, heap);
    let x = ecx.xact;
    let unique = (checkunique && ind.indisunique)
        .then(|| Ok::<_, errors::PgError>((cat.locator(r.cluster, heap)?, x.snapshot(), x)))
        .transpose()?;
    let mut st = BtCheck {
        r,
        ix,
        heap_name,
        allequalimage: false,
        readonly,
        heapallindexed,
        rootdescend,
        unique,
        filter: HashSet::new(),
        target: Box::new([0; BLCKSZ]),
        targetblock: 0,
        targetlsn: (0, 0),
        prevrightlink: INVALID_BLOCK,
        previncompletesplit: false,
        lowkey: None,
    };
    let metapage = st.page(0)?;
    // (_bt_metaversion: version 4 only, see storage::nbtree::read_meta)
    let meta = nbtree::read_meta(&metapage[..], &st.ix.name)?;
    st.allequalimage = meta.allequalimage;
    if meta.allequalimage && !cat.index_allequalimage(st.r.relid) {
        return Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "index \"%s\" metapage incorrectly indicates that deduplication is safe",
            st.r.name.as_str()
        ));
    }
    let snap = heapallindexed.then(|| x.snapshot());
    if heapallindexed {
        let n = st.r.nblocks(Fork::Main)? as i64;
        let reltuples = cat.rel(st.r.relid).map_or(0.0, |r| r.reltuples) as i64;
        st.filter.reserve(
            (n * (MAX_TIDS_PER_BTREE_PAGE / 3))
                .max(reltuples)
                .min(1 << 20) as usize,
        );
    }
    // Start from the true root, not the fast root.
    let mut previouslevel = INVALID_BLOCK;
    let (mut leftmost, mut level, mut istrueroot) = (meta.root, meta.level, true);
    while leftmost != P_NONE {
        (leftmost, level) = st.check_level_from_leftmost(leftmost, level, istrueroot)?;
        if leftmost == INVALID_BLOCK {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" has no valid pages on level below %u or first level",
                st.r.name.as_str(),
                previouslevel
            ));
        }
        previouslevel = level;
        istrueroot = false;
    }
    if let Some(snap) = &snap {
        for (tid, values) in crate::indexcmds::index_rows(&ecx, st.r.relid, Some(snap))? {
            if !st.filter.contains(&fingerprint(&st.ix.atts, tid, &values)) {
                let mut e = error!(
                    sqlstate::DATA_CORRUPTED,
                    "heap tuple (%u,%u) from table \"%s\" lacks matching index tuple within index \"%s\"",
                    tid.0,
                    tid.1 as u32,
                    st.heap_name.as_str(),
                    st.r.name.as_str()
                );
                if !st.readonly {
                    e = e.hint(
                        "Retrying verification using the function bt_index_parent_check() might provide a more specific error.",
                        vec![],
                    );
                }
                return Err(e);
            }
        }
    }
    Ok(Some(Datum::ByVal(0))) // PG_RETURN_VOID, not NULL
}

/// Index expressions and predicates run as the table's owner in a
/// security-restricted operation with `search_path = pg_catalog, pg_temp`
/// (`amcheck_lock_relation_and_check`); hold the guard while checking.
// matches contrib/amcheck/verify_common.c amcheck_lock_relation_and_check
fn restrict<'a>(ecx: &mut super::ExecCx<'a>, heap: u32) -> Option<crate::SecRestricted<'a>> {
    let cat = ecx.io.cat;
    let owner = cat.rel(heap)?.relowner;
    let env = ecx.io.env.as_mut()?;
    env.role = owner;
    env.superuser = cat.is_superuser(owner);
    let mut guard = env.session.restricted();
    let level = {
        let mut g = env.guc.guc();
        let level = g.new_nest_level();
        let _ = g.set(
            "search_path",
            Some("pg_catalog, pg_temp"),
            guc::Context::Userset,
            guc::Source::Session,
            guc::Action::Save,
        );
        level
    };
    guard.guc = Some((env.guc, level));
    let temp = env.session.temp_namespace(env.xact);
    if let Ok(sp) = cat.search_path("pg_catalog, pg_temp", owner, temp) {
        ecx.io.sp = env.session.intern_search_path(sp);
    }
    Some(guard)
}

/// The fingerprint `bt_normalize_tuple` + `bloom_add_element` take of a
/// plain index tuple: its heap TID and its detoasted values, so the
/// compressed/short-header representation doesn't matter.
fn fingerprint(atts: &[storage::Attr], tid: Tid, values: &[Option<Datum>]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tid.hash(&mut h);
    for (a, v) in atts.iter().zip(values) {
        match v {
            None => 0u8.hash(&mut h),
            Some(Datum::ByVal(x)) => {
                let bits = 8 * (a.len.clamp(1, 8) as u32);
                let mask = if bits == 64 { !0 } else { (1u64 << bits) - 1 };
                (1u8, x & mask).hash(&mut h)
            }
            Some(d) => {
                let mut b = d.as_bytes();
                if a.len == -2 {
                    // a cstring key (name_ops) is the name up to its NUL
                    b = &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())];
                }
                (2u8, b).hash(&mut h)
            }
        }
    }
    h.finish()
}

impl BtCheck<'_> {
    fn name(&self) -> &str {
        self.r.name.as_str()
    }

    /// `ReadBufferExtended` + `_bt_checkpage`.
    fn read(&self, blk: u32) -> Result<Page> {
        let p = self.r.page(Fork::Main, blk)?;
        if page::is_new(&p[..]) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains unexpected zero page at block %u",
                self.name(),
                blk
            )
            .hint("Please REINDEX it.", vec![]));
        }
        if page::header(&p[..]).special as usize != BT_SPECIAL {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "index \"%s\" contains corrupted page at block %u",
                self.name(),
                blk
            )
            .hint("Please REINDEX it.", vec![]));
        }
        Ok(p)
    }

    /// `palloc_btree_page`.
    fn page(&self, blk: u32) -> Result<Page> {
        let p = self.read(blk)?;
        let o = bt_opaque(&p[..]);
        let name = self.name();
        if o.flags & BTP_META != 0 && blk != 0 {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "invalid meta page found at block %u in index \"%s\"", blk, name
            ));
        }
        if blk == 0 {
            let version = u32::from_le_bytes(p[28..32].try_into().unwrap());
            if o.flags & BTP_META == 0
                || u32::from_le_bytes(p[24..28].try_into().unwrap()) != nbtree::BTREE_MAGIC
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" meta page is corrupt", name
                ));
            }
            if !(2..=4).contains(&version) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "version mismatch in index \"%s\": file version %d, current version %d, minimum supported version %d",
                    name,
                    version as i32,
                    4,
                    2
                ));
            }
            return Ok(p);
        }
        if !is_deleted(&o) || o.flags & BTP_HAS_FULLXID != 0 {
            if is_leaf(&o) && o.level != 0 {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid leaf page level %u for block %u in index \"%s\"", o.level, blk, name
                ));
            }
            if !is_leaf(&o) && o.level == 0 {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid internal page level 0 for block %u in index \"%s\"", blk, name
                ));
            }
        }
        let maxoff = max_off(&p[..]);
        if maxoff > MAX_INDEX_TUPLES_PER_PAGE {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "Number of items on block %u of index \"%s\" exceeds MaxIndexTuplesPerPage (%u)",
                blk,
                name,
                MAX_INDEX_TUPLES_PER_PAGE as u32
            ));
        }
        if !is_leaf(&o) && !is_deleted(&o) && maxoff < first_data_key(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal block %u in index \"%s\" lacks high key and/or at least one downlink",
                blk,
                name
            ));
        }
        if is_leaf(&o) && !is_deleted(&o) && o.next != P_NONE && maxoff < P_HIKEY {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "non-rightmost leaf block %u in index \"%s\" lacks high key item", blk, name
            ));
        }
        if !is_leaf(&o) && is_half_dead(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal page block %u in index \"%s\" is half-dead",
                blk,
                name
            )
            .hint(
                "This can be caused by an interrupted VACUUM in version 9.3 or older, before upgrade. Please REINDEX it.",
                vec![],
            ));
        }
        if !is_leaf(&o) && o.flags & BTP_HAS_GARBAGE != 0 {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "internal page block %u in index \"%s\" has garbage items", blk, name
            ));
        }
        if o.flags & BTP_HAS_FULLXID != 0 && !is_deleted(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "full transaction id page flag appears in non-deleted block %u in index \"%s\"",
                blk,
                name
            ));
        }
        if is_deleted(&o) && is_half_dead(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "deleted page block %u in index \"%s\" is half-dead", blk, name
            ));
        }
        Ok(p)
    }

    /// `PageGetItemIdCareful` + `PageGetItem`.
    fn item<'p>(&self, blk: u32, p: &'p [u8], off: u16) -> Result<&'p [u8]> {
        let id = page::item_id(p, off);
        let bad = |msg| {
            let e = match msg {
                0 => error!(
                    sqlstate::INDEX_CORRUPTED,
                    "line pointer points past end of tuple space in index \"%s\"",
                    self.name()
                ),
                _ => error!(
                    sqlstate::INDEX_CORRUPTED,
                    "invalid line pointer storage in index \"%s\"",
                    self.name()
                ),
            };
            Err(e.detail(
                "Index tid=(%u,%u) lp_off=%u, lp_len=%u lp_flags=%u.",
                args![
                    blk,
                    off as u32,
                    id.off as u32,
                    id.len as u32,
                    id.flags as u32
                ],
            ))
        };
        if id.off as usize + id.len as usize > BT_SPECIAL {
            return bad(0);
        }
        if id.flags == page::LP_REDIRECT || id.flags == page::LP_UNUSED || id.len == 0 {
            return bad(1);
        }
        Ok(&p[id.off as usize..id.off as usize + id.len as usize])
    }

    /// `bt_check_level_from_leftmost`: the leftmost block and level of the
    /// next level down.
    fn check_level_from_leftmost(
        &mut self,
        leftmost: u32,
        level: u32,
        istrueroot: bool,
    ) -> Result<(u32, u32)> {
        let (mut leftcurrent, mut current) = (P_NONE, leftmost);
        let mut next = (INVALID_BLOCK, INVALID_BLOCK);
        self.prevrightlink = INVALID_BLOCK;
        self.previncompletesplit = false;
        loop {
            self.targetblock = current;
            self.target = self.page(current)?;
            self.targetlsn = lsn(&self.target[..]);
            let o = bt_opaque(&self.target[..]);
            if p_ignore(&o) {
                if self.readonly && is_deleted(&o) {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "downlink or sibling link points to deleted block in index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Block=%u left block=%u left link from block=%u.",
                        args![current, leftcurrent, o.prev],
                    ));
                }
                if o.next == P_NONE {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "block %u fell off the end of index \"%s\"",
                        current,
                        self.name()
                    ));
                }
            } else {
                if next.0 == INVALID_BLOCK {
                    if self.readonly {
                        if !self.leftmost_ignoring_half_dead(current, &o)? {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "block %u is not leftmost in index \"%s\"",
                                current,
                                self.name()
                            ));
                        }
                        if istrueroot && o.flags & (BTP_ROOT | BTP_INCOMPLETE_SPLIT) == 0 {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "block %u is not true root in index \"%s\"",
                                current,
                                self.name()
                            ));
                        }
                    }
                    next = if is_leaf(&o) {
                        (P_NONE, INVALID_BLOCK)
                    } else {
                        let t = self.item(current, &self.target[..], first_data_key(&o))?;
                        (nbtree::downlink(t), o.level.wrapping_sub(1))
                    };
                }
                if o.prev != leftcurrent && leftcurrent != P_NONE {
                    self.recheck_sibling_links(o.prev, leftcurrent)?;
                }
                if level != o.level {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "leftmost down link for level points to block in index \"%s\" whose level is not one level down",
                        self.name()
                    )
                    .detail(
                        "Block pointed to=%u expected level=%u level in pointed to block=%u.",
                        args![current, level, o.level],
                    ));
                }
                self.target_page_check()?;
            }
            if current == leftcurrent || current == o.prev {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "circular link chain found in block %u of index \"%s\"",
                    current,
                    self.name()
                ));
            }
            leftcurrent = current;
            current = o.next;
            self.lowkey = None;
            if self.readonly && o.next != P_NONE {
                let t = self.item(self.targetblock, &self.target[..], P_HIKEY)?;
                self.lowkey = Some(t.to_vec());
            }
            if current == P_NONE {
                break;
            }
        }
        self.lowkey = None;
        Ok(next)
    }

    /// `bt_leftmost_ignoring_half_dead`.
    fn leftmost_ignoring_half_dead(&self, start: u32, o: &BtOpaque) -> Result<bool> {
        let (mut reached, mut from) = (o.prev, start);
        let mut all_half_dead = true;
        while reached != P_NONE && all_half_dead {
            let p = self.page(reached)?;
            let ro = bt_opaque(&p[..]);
            all_half_dead =
                is_half_dead(&ro) && reached != start && reached != from && ro.next == from;
            if all_half_dead {
                from = reached;
                reached = ro.prev;
            }
        }
        Ok(all_half_dead)
    }

    /// `bt_recheck_sibling_links`.
    fn recheck_sibling_links(&mut self, mut prev_from_target: u32, leftcurrent: u32) -> Result<()> {
        if !self.readonly {
            let lp = self.read(leftcurrent)?;
            let lo = bt_opaque(&lp[..]);
            if is_deleted(&lo) {
                return Ok(());
            }
            let newtarget = lo.next;
            prev_from_target = if newtarget != leftcurrent {
                bt_opaque(&self.read(newtarget)?[..]).prev
            } else {
                INVALID_BLOCK
            };
            if prev_from_target == leftcurrent {
                return Ok(()); // harmless concurrent page split
            }
            self.targetblock = newtarget;
        }
        Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "left link/right link pair in index \"%s\" not in agreement",
            self.name()
        )
        .detail(
            "Block=%u left block=%u left link from block=%u.",
            args![self.targetblock, leftcurrent, prev_from_target],
        ))
    }

    /// `_bt_check_natts` (nbtutils.c), heapkeyspace.
    fn check_natts(&self, p: &[u8], off: u16) -> bool {
        let o = bt_opaque(p);
        if p_ignore(&o) {
            return true;
        }
        let (natts, nkeyatts) = (self.ix.atts.len(), self.ix.keys.len());
        let t = nbtree::item(p, off);
        let tupnatts = nbtree::tuple_natts(t, &self.ix);
        let posting = nbtree::is_posting(t);
        if posting && raw_tid(t).1 & 0x1000 != 0 {
            return false;
        }
        if natts != nkeyatts && posting {
            return false;
        }
        if is_leaf(&o) {
            if off >= first_data_key(&o) {
                return !nbtree::is_pivot(t) && tupnatts == natts;
            }
        } else if off == first_data_key(&o) {
            return tupnatts == 0;
        }
        if !nbtree::is_pivot(t) || posting {
            return false;
        }
        if nbtree::heap_tid(t).is_some() && tupnatts != nkeyatts {
            return false;
        }
        tupnatts > 0 && tupnatts <= nkeyatts
    }

    /// `bt_mkscankey_pivotsearch`.
    fn scankey(&self, t: &[u8]) -> Result<ScanInsert> {
        let mut k = nbtree::mkscankey(&self.ix, t, self.allequalimage)?;
        k.backward = true;
        Ok(k)
    }

    /// `BTreeTupleGetHeapTIDCareful`.
    fn heap_tid_careful(&self, t: &[u8], nonpivot: bool) -> Result<Option<Tid>> {
        let pivot = nbtree::is_pivot(t);
        if pivot && nonpivot {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" has unexpected pivot tuple",
                self.targetblock,
                self.name()
            ));
        }
        if !pivot && !nonpivot {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" has unexpected non-pivot tuple",
                self.targetblock,
                self.name()
            ));
        }
        let htid = nbtree::heap_tid(t);
        if nonpivot && htid.is_none_or(|t| t.1 == 0) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "block %u or its right sibling block or child block in index \"%s\" contains non-pivot tuple that lacks a heap TID",
                self.targetblock,
                self.name()
            ));
        }
        Ok(htid)
    }

    /// `invariant_l_offset` / `invariant_l_nontarget_offset`: `key` is
    /// strictly less than the item at `upper` of `p`.
    fn invariant_l(&self, key: &ScanInsert, blk: u32, p: &[u8], upper: u16) -> Result<bool> {
        let t = self.item(blk, p, upper)?;
        let cmp = nbtree::compare(&self.ix, key, p, upper)?;
        if cmp == 0 {
            let o = bt_opaque(p);
            let nonpivot = is_leaf(&o) && upper >= first_data_key(&o);
            let uppnkeyatts = self.ix.keys.len().min(nbtree::tuple_natts(t, &self.ix));
            let rheaptid = self.heap_tid_careful(t, nonpivot)?;
            if key.keys.len() == uppnkeyatts {
                return Ok(key.scantid.is_none() && rheaptid.is_some());
            }
            return Ok(key.keys.len() < uppnkeyatts);
        }
        Ok(cmp < 0)
    }

    /// `bt_target_page_check`.
    fn target_page_check(&mut self) -> Result<()> {
        let target = self.target.clone();
        let p = &target[..];
        let tb = self.targetblock;
        let (lh, ll) = self.targetlsn;
        let mut o = bt_opaque(p);
        let max = max_off(p);
        if o.next != P_NONE {
            let t = self.item(tb, p, P_HIKEY)?;
            if !self.check_natts(p, P_HIKEY) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "wrong number of high key index tuple attributes in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index block=%u natts=%u block type=%s page lsn=%X/%08X.",
                    args![
                        tb,
                        nbtree::tuple_natts(t, &self.ix) as u32,
                        heap_or_index(&o),
                        lh,
                        ll
                    ],
                ));
            }
        }
        let mut lvis = LastVisible::new();
        let mut off = first_data_key(&o);
        while off <= max {
            let id = page::item_id(p, off);
            let t = self.item(tb, p, off)?;
            let tupsize = nbtree::tuple_size(t);
            let itid = format!("({tb},{off})");
            let mut unique_checked = false;
            if tupsize != id.len as usize {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index tuple size does not equal lp_len in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=(%u,%u) tuple size=%zu lp_len=%u page lsn=%X/%08X.",
                    args![tb, off as u32, tupsize, id.len as u32, lh, ll],
                )
                .hint("This could be a torn page problem.", vec![]));
            }
            if !self.check_natts(p, off) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "wrong number of index tuple attributes in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s natts=%u points to %s tid=%s page lsn=%X/%08X.",
                    args![
                        itid,
                        nbtree::tuple_natts(t, &self.ix) as u32,
                        heap_or_index(&o),
                        points_to(t),
                        lh,
                        ll
                    ],
                ));
            }
            if neg_inf(&o, off) {
                if self.readonly {
                    self.child_highkey_check(Some(off), None, o.level)?;
                }
                off += 1;
                continue;
            }
            if self.rootdescend && is_leaf(&o) && !self.root_descend(t)? {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "could not find tuple using search from root page in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s points to heap tid=%s page lsn=%X/%08X.",
                    args![itid, points_to(t), lh, ll],
                ));
            }
            if nbtree::is_posting(t) {
                let tids = nbtree::heap_tids(t);
                for i in 1..tids.len() {
                    if tids[i] <= tids[i - 1] {
                        return Err(error!(
                            sqlstate::INDEX_CORRUPTED,
                            "posting list contains misplaced TID in index \"%s\"",
                            self.name()
                        )
                        .detail(
                            "Index tid=%s posting list offset=%d page lsn=%X/%08X.",
                            args![itid, i as i32, lh, ll],
                        ));
                    }
                }
            }
            let mut skey = self.scankey(t)?;
            let lowersizelimit = is_leaf(&o) || nbtree::heap_tid(t).is_none();
            let limit = if lowersizelimit {
                nbtree::MAX_ITEM_SIZE
            } else {
                nbtree::MAX_ITEM_SIZE_NO_HEAP_TID
            };
            if tupsize > limit {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index row size %zu exceeds maximum for index \"%s\"",
                    tupsize,
                    self.name()
                )
                .detail(
                    "Index tid=%s points to %s tid=%s page lsn=%X/%08X.",
                    args![itid, heap_or_index(&o), points_to(t), lh, ll],
                ));
            }
            // Fingerprint leaf page tuples (those that point to the heap).
            if self.heapallindexed && is_leaf(&o) && id.flags != page::LP_DEAD {
                let vals = self.ix.deform(t, self.ix.atts.len())?;
                for tid in nbtree::heap_tids(t) {
                    self.filter.insert(fingerprint(&self.ix.atts, tid, &vals));
                }
            }
            // High key check.
            let scantid = skey.scantid;
            if nbtree::is_posting(t) {
                skey.scantid = Some(nbtree::max_heap_tid(t));
            }
            if o.next != P_NONE
                && !(if is_leaf(&o) {
                    self.item(tb, p, P_HIKEY)?;
                    nbtree::compare(&self.ix, &skey, p, P_HIKEY)? <= 0
                } else {
                    self.invariant_l(&skey, tb, p, P_HIKEY)?
                })
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "high key invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Index tid=%s points to %s tid=%s page lsn=%X/%08X.",
                    args![itid, heap_or_index(&o), points_to(t), lh, ll],
                ));
            }
            skey.scantid = scantid;
            // Item order check.
            if off < max && !self.invariant_l(&skey, tb, p, off + 1)? {
                let nt = self.item(tb, p, off + 1)?;
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "item order invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Lower index tid=%s (points to %s tid=%s) higher index tid=%s (points to %s tid=%s) page lsn=%X/%08X.",
                    args![
                        itid.as_str(),
                        heap_or_index(&o),
                        points_to(t),
                        format!("({},{})", tb, off + 1),
                        heap_or_index(&o),
                        points_to(nt),
                        lh,
                        ll
                    ],
                ));
            }
            let unique = self.unique.is_some() && is_leaf(&o);
            if unique && !skey.anynullkeys && (nbtree::is_posting(t) || lvis.tid.is_some()) {
                self.entry_unique_check(t, tb, off, &mut lvis)?;
                unique_checked = true;
            }
            if unique && off < max {
                let scantid = skey.scantid.take();
                if nbtree::compare(&self.ix, &skey, p, off + 1)? != 0 || skey.anynullkeys {
                    lvis = LastVisible::new();
                } else if !unique_checked {
                    self.entry_unique_check(t, tb, off, &mut lvis)?;
                }
                skey.scantid = scantid;
            }
            // Last item check.
            if off == max {
                let right = self.right_page_check_scankey()?;
                if let Some((rightkey, _, _)) = &right
                    && nbtree::compare(&self.ix, rightkey, p, max)? <= 0
                {
                    if !self.readonly {
                        let p2 = self.page(tb)?;
                        o = bt_opaque(&p2[..]);
                        if p_ignore(&o) {
                            return Ok(());
                        }
                    }
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "cross page item order invariant violated for index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Last item on page tid=(%u,%u) page lsn=%X/%08X.",
                        args![tb, off as u32, lh, ll],
                    ));
                }
                if let Some((mut rightkey, rightblk, rightoff)) = right
                    && unique
                    && o.next != P_NONE
                {
                    rightkey.scantid = None;
                    if nbtree::compare(&self.ix, &rightkey, p, max)? == 0 && !rightkey.anynullkeys {
                        if !unique_checked {
                            self.entry_unique_check(t, tb, off, &mut lvis)?;
                        }
                        let rp = self.page(rightblk)?;
                        let ro = bt_opaque(&rp[..]);
                        if p_ignore(&ro) {
                            break;
                        }
                        if !is_leaf(&ro) {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "right block of leaf block is non-leaf for index \"%s\"",
                                self.name()
                            )
                            .detail("Block=%u page lsn=%X/%08X.", args![tb, lh, ll]));
                        }
                        let rt = self.item(rightblk, &rp[..], rightoff)?;
                        self.entry_unique_check(rt, rightblk, rightoff, &mut lvis)?;
                    }
                }
            }
            if !is_leaf(&o) && self.readonly {
                self.child_check(&skey, off)?;
            }
            off += 1;
        }
        if !is_leaf(&o) && o.next == P_NONE && self.readonly {
            self.child_highkey_check(None, None, o.level)?;
        }
        Ok(())
    }

    /// `bt_right_page_check_scankey`: the scan key of the right sibling's
    /// first data item, with its block and offset.
    fn right_page_check_scankey(&self) -> Result<Option<(ScanInsert, u32, u16)>> {
        let o = bt_opaque(&self.target[..]);
        if o.next == P_NONE {
            return Ok(None);
        }
        let mut targetnext = o.next;
        let (rp, ro) = loop {
            let rp = self.page(targetnext)?;
            let ro = bt_opaque(&rp[..]);
            if !p_ignore(&ro) || ro.next == P_NONE {
                break (rp, ro);
            }
            targetnext = ro.next;
        };
        let nline = max_off(&rp[..]);
        let off = if is_leaf(&ro) && nline >= first_data_key(&ro) {
            first_data_key(&ro)
        } else if !is_leaf(&ro) && nline > first_data_key(&ro) {
            first_data_key(&ro) + 1
        } else {
            return Ok(None);
        };
        let t = self.item(targetnext, &rp[..], off)?;
        Ok(Some((self.scankey(t)?, targetnext, off)))
    }

    /// `bt_child_highkey_check`.
    fn child_highkey_check(
        &mut self,
        target_downlinkoffnum: Option<u16>,
        loaded_child: Option<&[u8]>,
        target_level: u32,
    ) -> Result<()> {
        let target = self.target.clone();
        let (lh, ll) = self.targetlsn;
        let mut blkno = self.prevrightlink;
        let mut rightsplit = self.previncompletesplit;
        let mut first = true;
        let downlink = match target_downlinkoffnum {
            Some(off) => nbtree::downlink(self.item(self.targetblock, &target[..], off)?),
            None => P_NONE,
        };
        if blkno == INVALID_BLOCK {
            blkno = downlink;
            rightsplit = false;
        }
        loop {
            if blkno == P_NONE && downlink == P_NONE {
                self.prevrightlink = INVALID_BLOCK;
                self.previncompletesplit = false;
                return Ok(());
            }
            if blkno == P_NONE {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "can't traverse from downlink %u to downlink %u of index \"%s\"",
                    self.prevrightlink,
                    downlink,
                    self.name()
                ));
            }
            let owned;
            let page: &[u8] = match loaded_child {
                Some(c) if blkno == downlink => c,
                _ => {
                    owned = self.page(blkno)?;
                    &owned[..]
                }
            };
            let o = bt_opaque(page);
            if first
                && self.prevrightlink == INVALID_BLOCK
                && !self.leftmost_ignoring_half_dead(blkno, &o)?
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "the first child of leftmost target page is not leftmost of its level in index \"%s\"",
                    self.name()
                )
                .detail(
                    "Target block=%u child block=%u target page lsn=%X/%08X.",
                    args![self.targetblock, blkno, lh, ll],
                ));
            }
            if (!is_deleted(&o) || o.flags & BTP_HAS_FULLXID != 0)
                && o.level != target_level.wrapping_sub(1)
            {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "block found while following rightlinks from child of index \"%s\" has invalid level",
                    self.name()
                )
                .detail(
                    "Block pointed to=%u expected level=%u level in pointed to block=%u.",
                    args![blkno, target_level.wrapping_sub(1), o.level],
                ));
            }
            if (!first && blkno == self.prevrightlink) || blkno == o.prev {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "circular link chain found in block %u of index \"%s\"",
                    blkno,
                    self.name()
                ));
            }
            if blkno != downlink && !p_ignore(&o) {
                self.downlink_missing_check(rightsplit, blkno, page)?;
            }
            rightsplit = o.flags & BTP_INCOMPLETE_SPLIT != 0;
            if !rightsplit && o.next != P_NONE && !is_half_dead(&o) {
                let highkey = self.item(blkno, page, P_HIKEY)?;
                let mut pivotkey_offset = match target_downlinkoffnum {
                    Some(off) if blkno == downlink => off + 1,
                    Some(off) => off,
                    None => 0,
                };
                let to = bt_opaque(&target[..]);
                let itup: &[u8] = if !neg_inf(&to, pivotkey_offset) {
                    if pivotkey_offset > max_off(&target[..]) || pivotkey_offset == 0 {
                        if to.next == P_NONE {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "child high key is greater than rightmost pivot key on target level in index \"%s\"",
                                self.name()
                            )
                            .detail(
                                "Target block=%u child block=%u target page lsn=%X/%08X.",
                                args![self.targetblock, blkno, lh, ll],
                            ));
                        }
                        pivotkey_offset = P_HIKEY;
                    }
                    self.item(self.targetblock, &target[..], pivotkey_offset)?
                } else {
                    match &self.lowkey {
                        Some(k) => k,
                        None => {
                            return Err(error!(
                                sqlstate::INDEX_CORRUPTED,
                                "can't find left sibling high key in index \"%s\"",
                                self.name()
                            )
                            .detail(
                                "Target block=%u child block=%u target page lsn=%X/%08X.",
                                args![self.targetblock, blkno, lh, ll],
                            ));
                        }
                    }
                };
                // bt_pivot_tuple_identical (heapkeyspace: from ip_posid on)
                let n = nbtree::tuple_size(highkey);
                if n != nbtree::tuple_size(itup) || highkey[4..n] != itup[4..n] {
                    return Err(error!(
                        sqlstate::INDEX_CORRUPTED,
                        "mismatch between parent key and child high key in index \"%s\"",
                        self.name()
                    )
                    .detail(
                        "Target block=%u child block=%u target page lsn=%X/%08X.",
                        args![self.targetblock, blkno, lh, ll],
                    ));
                }
            }
            if blkno == downlink {
                self.prevrightlink = o.next;
                self.previncompletesplit = rightsplit;
                return Ok(());
            }
            blkno = o.next;
            first = false;
        }
    }

    /// `bt_child_check`.
    fn child_check(&mut self, targetkey: &ScanInsert, downlinkoffnum: u16) -> Result<()> {
        let target = self.target.clone();
        let (lh, ll) = self.targetlsn;
        let to = bt_opaque(&target[..]);
        let childblock =
            nbtree::downlink(self.item(self.targetblock, &target[..], downlinkoffnum)?);
        let child = self.page(childblock)?;
        let co = bt_opaque(&child[..]);
        let maxoff = max_off(&child[..]);
        self.child_highkey_check(Some(downlinkoffnum), Some(&child[..]), to.level)?;
        if is_deleted(&co) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "downlink to deleted page found in index \"%s\"",
                self.name()
            )
            .detail(
                "Parent block=%u child block=%u parent page lsn=%X/%08X.",
                args![self.targetblock, childblock, lh, ll],
            ));
        }
        for off in first_data_key(&co)..=maxoff {
            if neg_inf(&co, off) {
                continue;
            }
            if !self.invariant_l(targetkey, childblock, &child[..], off)? {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "down-link lower bound invariant violated for index \"%s\"",
                    self.name()
                )
                .detail(
                    "Parent block=%u child index tid=(%u,%u) parent page lsn=%X/%08X.",
                    args![self.targetblock, childblock, off as u32, lh, ll],
                ));
            }
        }
        Ok(())
    }

    /// `bt_downlink_missing_check`.
    fn downlink_missing_check(&self, rightsplit: bool, blkno: u32, p: &[u8]) -> Result<()> {
        let o = bt_opaque(p);
        if o.flags & BTP_ROOT != 0 || rightsplit {
            return Ok(());
        }
        let (ph, pl) = lsn(p);
        if is_leaf(&o) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "leaf index block lacks downlink in index \"%s\"",
                self.name()
            )
            .detail("Block=%u page lsn=%X/%08X.", args![blkno, ph, pl]));
        }
        let mut level = o.level;
        let mut childblk = nbtree::downlink(self.item(blkno, p, first_data_key(&o))?);
        let (child, co) = loop {
            let child = self.page(childblk)?;
            let co = bt_opaque(&child[..]);
            if is_leaf(&co) {
                break (child, co);
            }
            if co.level != level.wrapping_sub(1) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "downlink points to block in index \"%s\" whose level is not one level down",
                    self.name()
                )
                .detail(
                    "Top parent/under check block=%u block pointed to=%u expected level=%u level in pointed to block=%u.",
                    args![blkno, childblk, level.wrapping_sub(1), co.level],
                ));
            }
            level = co.level;
            childblk = nbtree::downlink(self.item(childblk, &child[..], first_data_key(&co))?);
        };
        if is_deleted(&co) {
            return Err(error!(
                sqlstate::INDEX_CORRUPTED,
                "downlink to deleted leaf page found in index \"%s\"",
                self.name()
            )
            .detail(
                "Top parent/target block=%u leaf block=%u top parent/under check lsn=%X/%08X.",
                args![blkno, childblk, ph, pl],
            ));
        }
        if is_half_dead(&co)
            && co.next != P_NONE
            && nbtree::downlink(self.item(childblk, &child[..], P_HIKEY)?) == blkno
        {
            return Ok(());
        }
        Err(error!(
            sqlstate::INDEX_CORRUPTED,
            "internal index block lacks downlink in index \"%s\"",
            self.name()
        )
        .detail(
            "Block=%u level=%u page lsn=%X/%08X.",
            args![blkno, o.level, ph, pl],
        ))
    }

    /// `bt_rootdescend`: `t` can be found by a search from the root
    /// (`_bt_search` + `_bt_binsrch_insert`).
    fn root_descend(&self, t: &[u8]) -> Result<bool> {
        let key = nbtree::mkscankey(&self.ix, t, self.allequalimage)?;
        let meta = nbtree::read_meta(&self.read(0)?[..], &self.ix.name)?;
        if meta.root == P_NONE {
            return Ok(false);
        }
        let mut blk = meta.fastroot;
        let mut p = self.read(blk)?;
        loop {
            // _bt_moveright
            loop {
                let o = bt_opaque(&p[..]);
                if o.next == P_NONE
                    || !(p_ignore(&o) || nbtree::compare(&self.ix, &key, &p[..], P_HIKEY)? >= 1)
                {
                    break;
                }
                blk = o.next;
                p = self.read(blk)?;
            }
            if is_leaf(&bt_opaque(&p[..])) {
                break;
            }
            let off = nbtree::binsrch(&self.ix, &key, &p[..])?;
            blk = nbtree::downlink(nbtree::item(&p[..], off));
            p = self.read(blk)?;
        }
        let off = nbtree::binsrch(&self.ix, &key, &p[..])?;
        if off > max_off(&p[..]) || nbtree::compare(&self.ix, &key, &p[..], off)? != 0 {
            return Ok(false);
        }
        // _bt_binsrch_posting: found only as the posting list's first TID
        let it = nbtree::item(&p[..], off);
        if !nbtree::is_posting(it) || page::item_id(&p[..], off).flags == page::LP_DEAD {
            return Ok(true);
        }
        let (scantid, tids) = (key.scantid.unwrap(), nbtree::heap_tids(it));
        let (mut low, mut high) = (0, tids.len());
        while high > low {
            let mid = low + (high - low) / 2;
            match scantid.cmp(&tids[mid]) {
                std::cmp::Ordering::Greater => low = mid + 1,
                std::cmp::Ordering::Less => high = mid,
                std::cmp::Ordering::Equal => return Ok(mid == 0),
            }
        }
        Ok(low == 0)
    }

    /// `heap_entry_is_visible`.
    fn visible(&self, tid: Tid) -> Result<bool> {
        let (heap, snap, x) = self.unique.as_ref().unwrap();
        match storage::heapam::read_tuple(self.r.cluster, *heap, tid)? {
            Some(t) => storage::heap::satisfies_mvcc(&t, snap, x),
            None => Ok(false),
        }
    }

    /// `bt_report_duplicate`.
    fn report_duplicate(
        &self,
        lvis: &LastVisible,
        nexttid: Tid,
        nblock: u32,
        noffset: u16,
        nposting: i32,
    ) -> PgError {
        let (lh, ll) = self.targetlsn;
        let t = lvis.tid.unwrap();
        let htid = format!("tid=({},{})", t.0, t.1);
        let nhtid = format!("tid=({},{})", nexttid.0, nexttid.1);
        let itid = format!("tid=({},{})", lvis.blkno, lvis.offset);
        let nitid = if nblock != lvis.blkno || noffset != lvis.offset {
            format!(" tid=({nblock},{noffset})")
        } else {
            String::new()
        };
        let pposting = if lvis.posting >= 0 {
            format!(" posting {}", lvis.posting)
        } else {
            String::new()
        };
        let pnposting = if nposting >= 0 {
            format!(" posting {nposting}")
        } else {
            String::new()
        };
        error!(
            sqlstate::INDEX_CORRUPTED,
            "index uniqueness is violated for index \"%s\"",
            self.name()
        )
        .detail(
            "Index %s%s and%s%s (point to heap %s and %s) page lsn=%X/%08X.",
            args![itid, pposting, nitid, pnposting, htid, nhtid, lh, ll],
        )
    }

    /// `bt_entry_unique_check`.
    fn entry_unique_check(
        &self,
        t: &[u8],
        blk: u32,
        off: u16,
        lvis: &mut LastVisible,
    ) -> Result<()> {
        if nbtree::is_posting(t) {
            for (i, tid) in nbtree::heap_tids(t).into_iter().enumerate() {
                if self.visible(tid)? {
                    if lvis.tid.is_some() {
                        return Err(self.report_duplicate(lvis, tid, blk, off, i as i32));
                    }
                    if lvis.blkno != blk && lvis.tid.is_some() {
                        return Ok(());
                    }
                    *lvis = LastVisible {
                        blkno: blk,
                        offset: off,
                        posting: i as i32,
                        tid: Some(tid),
                    };
                }
            }
        } else {
            let tid = nbtree::heap_tid(t).unwrap();
            if self.visible(tid)? {
                if lvis.tid.is_some() {
                    return Err(self.report_duplicate(lvis, tid, blk, off, -1));
                }
                *lvis = LastVisible {
                    blkno: blk,
                    offset: off,
                    posting: -1,
                    tid: Some(tid),
                };
            }
        }
        Ok(())
    }
}

/// `GinScanItem` / `GinPostingTreeScanItem`.
struct GinItem<K> {
    depth: i32,
    parent: Option<K>,
    parentblk: u32,
    blkno: u32,
}

/// `PageGetItemIdCareful` (verify_gin.c): the item's bytes.
fn gin_item<'p>(r: &Rel, blk: u32, p: &'p [u8], off: u16) -> Result<&'p [u8]> {
    let id = page::item_id(p, off);
    let bad = |msg: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::INDEX_CORRUPTED,
            msg,
            args![r.name.as_str()],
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
    if id.off as usize + id.len as usize > BLCKSZ - 8 {
        return Err(bad(
            "line pointer points past end of tuple space in index \"%s\"",
        ));
    }
    if id.flags != page::LP_NORMAL || id.len == 0 {
        return Err(bad("invalid line pointer storage in index \"%s\""));
    }
    Ok(&p[id.off as usize..id.off as usize + id.len as usize])
}

/// `check_index_page`.
fn gin_check_page(r: &Rel, p: &[u8], blk: u32) -> Result<()> {
    let err = |msg: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::INDEX_CORRUPTED,
            msg,
            args![r.name.as_str(), blk],
        )
    };
    let corrupt = |msg| Err(err(msg).hint("Please REINDEX it.", vec![]));
    if page::is_new(p) {
        return corrupt("index \"%s\" contains unexpected zero page at block %u");
    }
    if page::header(p).special as usize != BLCKSZ - 8 {
        return corrupt("index \"%s\" contains corrupted page at block %u");
    }
    let flags = gin::flags(p);
    let msg = if flags & gin::GIN_DELETED != 0 {
        if flags & gin::GIN_LEAF == 0 {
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
fn gin_check_posting_tree(r: &Rel, root: u32) -> Result<()> {
    let name = r.name.as_str();
    let mut leafdepth = -1;
    let mut stack = vec![GinItem::<Tid> {
        depth: 0,
        parent: None,
        parentblk: INVALID_BLOCK,
        blkno: root,
    }];
    while let Some(it) = stack.pop() {
        let p = r.page(Fork::Main, it.blkno)?;
        let p = &p[..];
        // ItemPointerIsValid: the rightmost downlink's key is (0, 0)
        let parentkey = it.parent.filter(|k| k.1 != 0);
        if gin::flags(p) & gin::GIN_LEAF != 0 {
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
            let list = gin::btree::leaf_items(p);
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
        let maxoff = gin::opaque_maxoff(p);
        let rightlink = gin::rightlink(p);
        let pd_lower = page::header(p).lower;
        // the C divides in size_t, so a short pd_lower wraps around
        let lowersize = pd_lower as i64 - page::HEADER_SIZE as i64;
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
        let bound = gin::btree::right_bound(p);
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
            let (child, key) = gin::btree::posting_item(p, i);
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
            } else if i != 1 && key < gin::btree::posting_item(p, i - 1).1 {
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
fn gin_refind_parent(r: &Rel, parentblk: u32, child: u32) -> Result<Option<Vec<u8>>> {
    let p = r.page(Fork::Main, parentblk)?;
    if gin::flags(&p[..]) & gin::GIN_LEAF != 0 {
        return Ok(None);
    }
    for o in 1..=max_off(&p[..]) {
        let t = gin_item(r, parentblk, &p[..], o)?;
        if gin::tuple_block(t) == child {
            return Ok(Some(t.to_vec()));
        }
    }
    Ok(None)
}

/// `gin_index_check` (`gin_check_parent_keys_consistency`). The stack is a
/// Vec popped from the end, which visits pages in the C's order.
fn gin_check(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let r = open_index(cx, a, GIN_AM_OID)?;
    let name = r.name.as_str();
    let g = crate::ginutil::gin_info(
        cx.io.cat,
        r.cluster,
        r.relid,
        &crate::funccmds::ExtCx::new(None),
    )?;
    let ix = &g.ix;
    let mut leafdepth = -1;
    let mut stack = vec![GinItem::<Vec<u8>> {
        depth: 0,
        parent: None,
        parentblk: INVALID_BLOCK,
        blkno: gin::GIN_ROOT_BLKNO,
    }];
    while let Some(mut it) = stack.pop() {
        let p = r.page(Fork::Main, it.blkno)?;
        let p = &p[..];
        let maxoff = max_off(p);
        let rightlink = gin::rightlink(p);
        let leaf = gin::flags(p) & gin::GIN_LEAF != 0;
        gin_check_page(&r, p, it.blkno)?;
        // the page split since we read the parent: visit the right sibling too
        if let Some(pt) = &it.parent {
            let pk = gin::tuple_key(ix, pt)?;
            let mk = gin::tuple_key(ix, gin_item(&r, it.blkno, p, maxoff)?)?;
            if rightlink != INVALID_BLOCK && gin::compare_att_entries(ix, &mk, &pk)? < 0 {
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
        let mut prev: Option<gin::Key> = None;
        for i in 1..=maxoff {
            let id = page::item_id(p, i);
            let t = gin_item(&r, it.blkno, p, i)?;
            if (id.len as usize).next_multiple_of(8) != gin::tuple_size(t).next_multiple_of(8) {
                return Err(error!(
                    sqlstate::INDEX_CORRUPTED,
                    "index \"%s\" has inconsistent tuple sizes, block %u, offset %u",
                    name,
                    it.blkno,
                    i as u32
                ));
            }
            let cur = gin::tuple_key(ix, t)?;
            if let Some(pk) = &prev
                && !(i == maxoff && rightlink == INVALID_BLOCK && !leaf)
                && gin::compare_att_entries(ix, pk, &cur)? >= 0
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
                && gin::compare_att_entries(ix, &cur, &gin::tuple_key(ix, pt)?)? > 0
            {
                // maybe a concurrent split: re-read the parent's downlink
                it.parent = gin_refind_parent(&r, it.parentblk, it.blkno)?;
                match &it.parent {
                    None => cx.env()?.session.notices.borrow_mut().push(errors::report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "Unable to find parent tuple for block %u on block %u due to concurrent split",
                        it.blkno,
                        it.parentblk
                    )),
                    Some(pt) => {
                        if gin::compare_att_entries(ix, &cur, &gin::tuple_key(ix, pt)?)? > 0 {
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
                    blkno: gin::tuple_block(t),
                });
            } else if gin::is_posting_tree(t) {
                gin_check_posting_tree(&r, gin::tuple_block(t))?;
            } else if gin::read_posting(ix, t)?.iter().any(|tid| tid.1 == 0) {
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
    Ok(Some(Datum::ByVal(0)))
}

// ---- verify_heapam.c ----

/// `VARLENA_SIZE_LIMIT`.
const VARLENA_SIZE_LIMIT: i32 = 0x3FFF_FFFF;
/// `MAXALIGN(SizeofHeapTupleHeader)`.
const HEAP_HDR: u16 = 24;

/// `XidBoundsViolation`.
#[derive(Clone, Copy, PartialEq)]
enum Bounds {
    Invalid,
    InFuture,
    PrecedesClusterMin,
    PrecedesRelMin,
    Ok,
}

/// `XidCommitStatus`.
#[derive(Clone, Copy, PartialEq)]
enum XidStatus {
    Committed,
    IsCurrent,
    InProgress,
    Aborted,
}

/// `ToastedAttribute`: an on-disk TOAST pointer to look up after the page.
struct Toasted {
    valueid: u32,
    extsize: i32,
    blkno: u32,
    offnum: u16,
    attnum: i32,
}

/// `HeapCheckContext`.
struct HeapCheck<'a> {
    c: &'a storage::Cluster,
    x: &'a storage::Transaction,
    next_fxid: u64,
    oldest_fxid: u64,
    safe_xmin: u32,
    next_mxact: u32,
    oldest_mxact: u32,
    cached: Option<(u32, XidStatus)>,
    relfrozenxid: u32,
    relfrozenfxid: u64,
    relminmxid: u32,
    has_toast_rel: bool,
    /// The TOAST table and its index, when checking TOAST.
    toast: Option<(RelFileLocator, BtIndex)>,
    desc: Vec<storage::Attr>,
    blkno: u32,
    page: Page,
    offnum: u16,
    lp_off: usize,
    lp_len: usize,
    natts: usize,
    offset: usize,
    attnum: i32,
    tuple_could_be_pruned: bool,
    toasted: Vec<Toasted>,
    is_corrupt: bool,
    out: Vec<Vec<Option<Datum>>>,
}

fn u16_le(p: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([p[o], p[o + 1]])
}
fn u32_le(p: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([p[o], p[o + 1], p[o + 2], p[o + 3]])
}
/// `HeapTupleHeaderGetXmin` of the tuple at `off`.
fn xmin_at(p: &[u8], off: usize) -> u32 {
    if u16_le(p, off + 20) & heap::HEAP_XMIN_FROZEN == heap::HEAP_XMIN_FROZEN {
        2
    } else {
        u32_le(p, off)
    }
}
fn alignby(align: u8) -> usize {
    match align {
        b'd' => 8,
        b'i' => 4,
        b's' => 2,
        _ => 1,
    }
}
/// `VARSIZE_ANY` of the varlena at `v` (`att_addlength_pointer`, attlen -1).
fn varsize_any(v: &[u8]) -> usize {
    match v.first().copied().unwrap_or(0) {
        0x01 => {
            // VARHDRSZ_EXTERNAL + VARTAG_SIZE
            2 + match v.get(1).copied().unwrap_or(0) {
                1..=3 => 8,
                18 => 16,
                _ => 0,
            }
        }
        b if b & 1 == 1 => (b >> 1) as usize,
        _ if v.len() >= 4 => ((u32_le(v, 0) >> 2) & 0x3FFF_FFFF) as usize,
        _ => 0,
    }
}

impl HeapCheck<'_> {
    /// The tuple header bytes, `lp_len` long (more if corrupt, never past
    /// the page).
    fn hdr(&self) -> &[u8] {
        &self.page[self.lp_off..]
    }
    /// `HeapTupleHeaderGetXmin` (FrozenTransactionId when frozen).
    fn xmin(&self) -> u32 {
        xmin_at(&self.page[..], self.lp_off)
    }
    fn raw_xmax(&self) -> u32 {
        u32_le(self.hdr(), 4)
    }
    fn infomask(&self) -> u16 {
        u16_le(self.hdr(), 20)
    }
    fn infomask2(&self) -> u16 {
        u16_le(self.hdr(), 18)
    }
    fn hoff(&self) -> usize {
        self.hdr()[22] as usize
    }

    /// `report_corruption`.
    fn report(&mut self, msg: String) {
        self.report_at(self.blkno, self.offnum, self.attnum, msg);
    }
    fn report_at(&mut self, blkno: u32, offnum: u16, attnum: i32, msg: String) {
        self.out.push(vec![
            i64d(blkno as i64),
            i32d(offnum as i64),
            (attnum >= 0).then(|| Datum::from_i32(attnum)),
            txt(msg),
        ]);
        self.is_corrupt = true;
    }

    /// `FullTransactionIdFromXidAndCtx`.
    fn fxid(&self, xid: u32) -> u64 {
        if xid < 3 {
            return xid as u64;
        }
        let diff = (self.next_fxid as u32).wrapping_sub(xid) as i32;
        if diff > 0 && (self.next_fxid - 3) < diff as u64 {
            3
        } else {
            (self.next_fxid as i64 - diff as i64) as u64
        }
    }
    fn epoch_xid(f: u64) -> (u32, u32) {
        ((f >> 32) as u32, f as u32)
    }

    /// `update_cached_xid_range`.
    fn update_cached_xid_range(&mut self) {
        self.next_fxid = self.c.next_full_xid();
        self.oldest_fxid = self.fxid(self.c.xid_limits().oldest);
    }

    /// `update_cached_mxid_range` (`ReadMultiXactIdRange`).
    fn update_cached_mxid_range(&mut self) {
        let m = self.c.multixact_counters();
        (self.oldest_mxact, self.next_mxact) = (m.oldest, m.next);
    }

    /// `check_mxid_in_range`.
    fn check_mxid_in_range(&self, mxid: u32) -> Bounds {
        use storage::multixact::precedes;
        if mxid == 0 {
            Bounds::Invalid
        } else if precedes(mxid, self.relminmxid) {
            Bounds::PrecedesRelMin
        } else if precedes(mxid, self.oldest_mxact) {
            Bounds::PrecedesClusterMin
        } else if !precedes(mxid, self.next_mxact) {
            Bounds::InFuture
        } else {
            Bounds::Ok
        }
    }

    /// `check_mxid_valid_in_rel`.
    fn check_mxid_valid_in_rel(&mut self, mxid: u32) -> Bounds {
        if self.check_mxid_in_range(mxid) == Bounds::Ok {
            return Bounds::Ok;
        }
        self.update_cached_mxid_range();
        self.check_mxid_in_range(mxid)
    }

    /// `get_xid_status`.
    fn xid_status(&mut self, xid: u32) -> Result<(Bounds, XidStatus)> {
        if xid == 0 {
            return Ok((Bounds::Invalid, XidStatus::Committed));
        }
        if xid == 1 || xid == 2 {
            return Ok((Bounds::Ok, XidStatus::Committed));
        }
        let mut f = self.fxid(xid);
        if !(self.oldest_fxid <= f && f < self.next_fxid) {
            self.update_cached_xid_range();
            f = self.fxid(xid);
        }
        if self.next_fxid <= f {
            return Ok((Bounds::InFuture, XidStatus::Committed));
        }
        if f < self.oldest_fxid {
            return Ok((Bounds::PrecedesClusterMin, XidStatus::Committed));
        }
        if f < self.relfrozenfxid {
            return Ok((Bounds::PrecedesRelMin, XidStatus::Committed));
        }
        if let Some((x, s)) = self.cached
            && x == xid
        {
            return Ok((Bounds::Ok, s));
        }
        // ponytail: the clog horizon is oldestXid (pg_xact is truncated
        // to it), not TransamVariables->oldestClogXid.
        let s = if self.x.is_current(xid) {
            XidStatus::IsCurrent
        } else if self.c.xid_in_progress(xid) {
            XidStatus::InProgress
        } else if self.c.xid_did_commit(xid)? {
            XidStatus::Committed
        } else {
            XidStatus::Aborted
        };
        self.cached = Some((xid, s));
        Ok((Bounds::Ok, s))
    }

    /// `HeapTupleHeaderGetUpdateXid`.
    fn update_xid(&self) -> Result<u32> {
        let m = self.infomask();
        if m & heap::HEAP_XMAX_INVALID == 0
            && m & heap::HEAP_XMAX_IS_MULTI != 0
            && m & heap::HEAP_XMAX_LOCK_ONLY == 0
        {
            return heap::multi_update_xid(self.c, self.raw_xmax());
        }
        Ok(self.raw_xmax())
    }

    /// `check_tuple_header`.
    fn check_tuple_header(&mut self) -> Result<bool> {
        let infomask = self.infomask();
        let curr_xmax = self.update_xid()?;
        let hoff = self.hoff();
        let mut result = true;
        if hoff > self.lp_len {
            self.report(format!(
                "data begins at offset {hoff} beyond the tuple length {}",
                self.lp_len
            ));
            result = false;
        }
        if infomask & heap::HEAP_XMAX_COMMITTED != 0 && infomask & heap::HEAP_XMAX_IS_MULTI != 0 {
            self.report("multixact should not be marked committed".into());
        }
        if infomask & (heap::HEAP_XMAX_COMMITTED | heap::HEAP_XMAX_INVALID)
            == heap::HEAP_XMAX_COMMITTED | heap::HEAP_XMAX_INVALID
        {
            self.report("tuple marked as datum tuple in table".into());
        }
        if curr_xmax == 0 && self.infomask2() & heap::HEAP_HOT_UPDATED != 0 {
            self.report("tuple has been HOT updated, but xmax is 0".into());
        }
        if self.infomask2() & heap::HEAP_ONLY_TUPLE != 0 && infomask & heap::HEAP_UPDATED == 0 {
            self.report("tuple is heap only, but not the result of an update".into());
        }
        let hasnull = infomask & heap::HEAP_HASNULL != 0;
        let expected_hoff = if hasnull {
            (23 + self.natts.div_ceil(8)).next_multiple_of(8)
        } else {
            HEAP_HDR as usize
        };
        if hoff != expected_hoff {
            let n = self.natts;
            self.report(match (hasnull, n == 1) {
                (true, true) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} (1 attribute, has nulls)"
                ),
                (true, false) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} ({n} attributes, has nulls)"
                ),
                (false, true) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} (1 attribute, no nulls)"
                ),
                (false, false) => format!(
                    "tuple data should begin at byte {expected_hoff}, but actually begins at byte {hoff} ({n} attributes, no nulls)"
                ),
            });
            result = false;
        }
        Ok(result)
    }

    /// The report of an xid out of bounds: `what` (e.g. "xmin 5") and the
    /// limit it broke.
    fn bounds_msg(&self, b: Bounds, what: &str) -> String {
        let (lim, (e, x)) = match b {
            Bounds::InFuture => (
                "equals or exceeds next valid transaction ID",
                Self::epoch_xid(self.next_fxid),
            ),
            Bounds::PrecedesClusterMin => (
                "precedes oldest valid transaction ID",
                Self::epoch_xid(self.oldest_fxid),
            ),
            _ => (
                "precedes relation freeze threshold",
                Self::epoch_xid(self.relfrozenfxid),
            ),
        };
        format!("{what} {lim} {e}:{x}")
    }

    /// `check_tuple_visibility`: whether to check the attributes, and
    /// xmin's status if it is known.
    fn check_tuple_visibility(&mut self) -> Result<(bool, Option<XidStatus>)> {
        self.tuple_could_be_pruned = true;
        let infomask = self.infomask();
        let xmin = self.xmin();
        let (b, xmin_status) = self.xid_status(xmin)?;
        let status_ok = match b {
            Bounds::Invalid => return Ok((false, None)),
            Bounds::Ok => Some(xmin_status),
            b => {
                let m = self.bounds_msg(b, &format!("xmin {xmin}"));
                self.report(m);
                return Ok((false, None));
            }
        };
        if infomask & heap::HEAP_XMIN_COMMITTED == 0 {
            if infomask & (heap::HEAP_XMIN_COMMITTED | heap::HEAP_XMIN_INVALID)
                == heap::HEAP_XMIN_INVALID
            {
                return Ok((false, status_ok));
            }
            let moved = if infomask & 0x4000 != 0 {
                Some("off")
            } else if infomask & 0x8000 != 0 {
                Some("in")
            } else {
                None
            };
            if let Some(dir) = moved {
                let xvac = u32_le(self.hdr(), 8);
                let (b, xvac_status) = self.xid_status(xvac)?;
                let what =
                    format!("old-style VACUUM FULL transaction ID {xvac} for moved {dir} tuple");
                match b {
                    Bounds::Invalid => {
                        self.report(format!(
                            "old-style VACUUM FULL transaction ID for moved {dir} tuple is invalid"
                        ));
                        return Ok((false, status_ok));
                    }
                    Bounds::Ok => {}
                    b => {
                        let m = self.bounds_msg(b, &what);
                        self.report(m);
                        return Ok((false, status_ok));
                    }
                }
                match xvac_status {
                    XidStatus::IsCurrent => {
                        self.report(format!("{what} matches our current transaction ID"));
                        return Ok((false, status_ok));
                    }
                    XidStatus::InProgress => {
                        self.report(format!("{what} appears to be in progress"));
                        return Ok((false, status_ok));
                    }
                    XidStatus::Committed if dir == "off" => return Ok((true, status_ok)),
                    XidStatus::Aborted if dir == "in" => return Ok((true, status_ok)),
                    _ => {}
                }
            } else if xmin_status != XidStatus::Committed {
                return Ok((false, status_ok));
            }
        }
        if infomask & heap::HEAP_XMAX_IS_MULTI != 0 {
            let xmax = self.raw_xmax();
            match self.check_mxid_valid_in_rel(xmax) {
                Bounds::Invalid => {
                    self.report("multitransaction ID is invalid".into());
                    return Ok((true, status_ok));
                }
                Bounds::PrecedesRelMin => {
                    self.report(format!(
                        "multitransaction ID {xmax} precedes relation minimum multitransaction ID threshold {}",
                        self.relminmxid
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::PrecedesClusterMin => {
                    self.report(format!(
                        "multitransaction ID {xmax} precedes oldest valid multitransaction ID threshold {}",
                        self.oldest_mxact
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::InFuture => {
                    self.report(format!(
                        "multitransaction ID {xmax} equals or exceeds next valid multitransaction ID {}",
                        self.next_mxact
                    ));
                    return Ok((true, status_ok));
                }
                Bounds::Ok => {}
            }
        }
        if infomask & heap::HEAP_XMAX_INVALID != 0
            || infomask & heap::HEAP_XMAX_LOCK_ONLY != 0
            || infomask
                & (heap::HEAP_XMAX_IS_MULTI
                    | heap::HEAP_XMAX_EXCL_LOCK
                    | heap::HEAP_XMAX_KEYSHR_LOCK)
                == heap::HEAP_XMAX_EXCL_LOCK
        {
            self.tuple_could_be_pruned = false;
            return Ok((true, status_ok));
        }
        let multi = infomask & heap::HEAP_XMAX_IS_MULTI != 0;
        let xmax = if multi {
            heap::multi_update_xid(self.c, self.raw_xmax())?
        } else {
            self.raw_xmax()
        };
        let (b, xmax_status) = self.xid_status(xmax)?;
        match b {
            Bounds::Invalid if multi => {
                self.report("update xid is invalid".into());
                return Ok((true, status_ok));
            }
            Bounds::Invalid => {
                self.tuple_could_be_pruned = false;
                return Ok((true, status_ok));
            }
            Bounds::Ok => {}
            b => {
                let what = if multi { "update xid" } else { "xmax" };
                let m = self.bounds_msg(b, &format!("{what} {xmax}"));
                self.report(m);
                return Ok((multi, status_ok));
            }
        }
        self.tuple_could_be_pruned = xmax_status == XidStatus::Committed
            && storage::xact::xid_precedes(xmax, self.safe_xmin);
        Ok((true, status_ok))
    }

    /// `check_tuple_attribute`.
    fn check_tuple_attribute(&mut self) -> bool {
        let infomask = self.infomask();
        let hoff = self.hoff();
        let att = self.desc[self.attnum as usize].clone();
        let tp = self.lp_off + hoff;
        let byte = |o: usize| self.page.get(tp + o).copied().unwrap_or(0);
        if hoff + self.offset > self.lp_len {
            self.report(format!(
                "attribute with length {} starts at offset {} beyond total tuple length {}",
                att.len as u32,
                hoff + self.offset,
                self.lp_len
            ));
            return false;
        }
        if infomask & heap::HEAP_HASNULL != 0 {
            let a = self.attnum as usize;
            if self.hdr()[23 + a / 8] & (1 << (a % 8)) == 0 {
                return true;
            }
        }
        let rest = |s: &Self, o: usize| -> Vec<u8> { s.page[(tp + o).min(BLCKSZ)..].to_vec() };
        if att.len != -1 {
            self.offset = self.offset.next_multiple_of(alignby(att.align));
            self.offset += if att.len > 0 {
                att.len as usize
            } else {
                let r = rest(self, self.offset);
                r.iter().position(|&c| c == 0).map_or(r.len(), |n| n + 1)
            };
            if hoff + self.offset > self.lp_len {
                self.report(format!(
                    "attribute with length {} ends at offset {} beyond total tuple length {}",
                    att.len as u32,
                    hoff + self.offset,
                    self.lp_len
                ));
                return false;
            }
            return true;
        }
        if byte(self.offset) == 0 {
            self.offset = self.offset.next_multiple_of(alignby(att.align));
        }
        let v = rest(self, self.offset);
        let external = v.first() == Some(&0x01);
        if external {
            let tag = v.get(1).copied().unwrap_or(0);
            if tag != 18 {
                self.report(format!("toasted attribute has unexpected TOAST tag {tag}"));
                return false;
            }
        }
        self.offset += varsize_any(&v);
        if hoff + self.offset > self.lp_len {
            self.report(format!(
                "attribute with length {} ends at offset {} beyond total tuple length {}",
                att.len as u32,
                hoff + self.offset,
                self.lp_len
            ));
            return false;
        }
        if !external {
            return true;
        }
        // varatt_external after the two header bytes
        let rawsize = u32_le(&v, 2) as i32;
        let extinfo = u32_le(&v, 6);
        let valueid = u32_le(&v, 10);
        let extsize = (extinfo & 0x3FFF_FFFF) as i32;
        if rawsize > VARLENA_SIZE_LIMIT {
            self.report(format!(
                "toast value {valueid} rawsize {rawsize} exceeds limit {VARLENA_SIZE_LIMIT}"
            ));
        }
        if extsize < rawsize - 4 {
            let cmid = extinfo >> 30;
            if cmid > 1 {
                self.report(format!(
                    "toast value {valueid} has invalid compression method id {cmid}"
                ));
            }
        }
        if infomask & heap::HEAP_HASEXTERNAL == 0 {
            self.report(format!(
                "toast value {valueid} is external but tuple header flag HEAP_HASEXTERNAL not set"
            ));
            return true;
        }
        if !self.has_toast_rel {
            self.report(format!(
                "toast value {valueid} is external but relation has no toast relation"
            ));
            return true;
        }
        if self.toast.is_none() {
            return true;
        }
        if !self.tuple_could_be_pruned {
            self.toasted.push(Toasted {
                valueid,
                extsize,
                blkno: self.blkno,
                offnum: self.offnum,
                attnum: self.attnum,
            });
        }
        true
    }

    /// `check_tuple`.
    fn check_tuple(&mut self) -> Result<Option<XidStatus>> {
        if !self.check_tuple_header()? {
            return Ok(None);
        }
        let (ok, xmin_status) = self.check_tuple_visibility()?;
        if !ok {
            return Ok(xmin_status);
        }
        if self.desc.len() < self.natts {
            self.report(format!(
                "number of attributes {} exceeds maximum {} expected for table",
                self.natts,
                self.desc.len()
            ));
            return Ok(xmin_status);
        }
        self.offset = 0;
        self.attnum = 0;
        while (self.attnum as usize) < self.natts {
            if !self.check_tuple_attribute() {
                break;
            }
            self.attnum += 1;
        }
        self.attnum = -1;
        Ok(xmin_status)
    }

    /// `check_toasted_attribute` + `check_toast_tuple`.
    fn check_toasted_attribute(&mut self, ta: &Toasted) -> Result<()> {
        use storage::nbtree::scan::{BT_EQUAL, BtScan, ScanKey};
        let (loc, ix) = self.toast.as_ref().unwrap();
        let (loc, ix) = (*loc, ix.clone());
        let max = storage::toast::TOAST_MAX_CHUNK_SIZE;
        let last_chunk_seq = (ta.extsize - 1) / max;
        let key = ScanKey {
            attno: 1,
            strategy: BT_EQUAL,
            arg: Some(Datum::from_oid(ta.valueid)),
            cmp: types::builtin("btoidcmp").expect("btoidcmp").into(),
        };
        let mut expected = 0i32;
        let mut found = false;
        let rep = |s: &mut Self, m: String| s.report_at(ta.blkno, ta.offnum, ta.attnum, m);
        let id = ta.valueid;
        for r in BtScan::new(self.c, &ix, vec![key], false) {
            let (tid, _) = r?;
            let Some(t) = storage::heapam::read_tuple(self.c, loc, tid)? else {
                continue;
            };
            if !heap::satisfies_toast(&t) {
                continue;
            }
            found = true;
            let d = &t.data[t.hoff as usize..];
            let isnull = |a: usize| {
                t.infomask & heap::HEAP_HASNULL != 0 && t.data[23 + a / 8] & (1 << (a % 8)) == 0
            };
            if isnull(1) {
                rep(
                    self,
                    format!("toast value {id} has toast chunk with null sequence number"),
                );
                continue;
            }
            let chunk_seq = u32_le(d, 4) as i32;
            if chunk_seq != expected {
                rep(
                    self,
                    format!(
                        "toast value {id} index scan returned chunk {chunk_seq} when expecting chunk {expected}"
                    ),
                );
            }
            expected = chunk_seq + 1;
            if isnull(2) {
                rep(
                    self,
                    format!("toast value {id} chunk {chunk_seq} has null data"),
                );
                continue;
            }
            let chunk = &d[8..];
            let chunksize = if chunk[0] & 0x03 == 0 {
                ((u32_le(chunk, 0) >> 2) & 0x3FFF_FFFF) as i32 - 4
            } else if chunk[0] & 1 == 1 {
                (chunk[0] >> 1) as i32 - 1
            } else {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} has invalid varlena header {:x}",
                        u32_le(chunk, 0)
                    ),
                );
                continue;
            };
            if chunk_seq > last_chunk_seq {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} follows last expected chunk {last_chunk_seq}"
                    ),
                );
                continue;
            }
            let expected_size = if chunk_seq < last_chunk_seq {
                max
            } else {
                ta.extsize - last_chunk_seq * max
            };
            if chunksize != expected_size {
                rep(
                    self,
                    format!(
                        "toast value {id} chunk {chunk_seq} has size {}, but expected size {}",
                        chunksize as u32, expected_size as u32
                    ),
                );
            }
        }
        if !found {
            rep(self, format!("toast value {id} not found in toast table"));
        } else if expected <= last_chunk_seq {
            rep(
                self,
                format!(
                    "toast value {id} was expected to end at chunk {last_chunk_seq}, but ended while expecting chunk {expected}"
                ),
            );
        }
        Ok(())
    }

    /// One page of `verify_heapam`'s loop.
    fn check_page(&mut self) -> Result<()> {
        let maxoff = max_off(&self.page[..]) as usize;
        let mut predecessor = vec![0u16; maxoff + 2];
        let mut successor = vec![0u16; maxoff + 2];
        let mut lp_valid = vec![false; maxoff + 2];
        let mut xmin_status: Vec<Option<XidStatus>> = vec![None; maxoff + 2];
        for off in 1..=maxoff {
            self.offnum = off as u16;
            let id = page::item_id(&self.page[..], off as u16);
            if id.flags == page::LP_UNUSED || id.flags == page::LP_DEAD {
                continue;
            }
            if id.flags == page::LP_REDIRECT {
                let rd = id.off as usize;
                if rd < 1 {
                    self.report(format!(
                        "line pointer redirection to item at offset {rd} precedes minimum offset 1"
                    ));
                    continue;
                }
                if rd > maxoff {
                    self.report(format!(
                        "line pointer redirection to item at offset {rd} exceeds maximum offset {maxoff}"
                    ));
                    continue;
                }
                let rdi = page::item_id(&self.page[..], rd as u16);
                let m = match rdi.flags {
                    page::LP_UNUSED => "redirected line pointer points to an unused item",
                    page::LP_DEAD => "redirected line pointer points to a dead item",
                    page::LP_REDIRECT => {
                        "redirected line pointer points to another redirected line pointer"
                    }
                    _ => "",
                };
                if !m.is_empty() {
                    self.report(format!("{m} at offset {rd}"));
                    continue;
                }
                lp_valid[off] = true;
                successor[off] = rd as u16;
                continue;
            }
            self.lp_len = id.len as usize;
            self.lp_off = id.off as usize;
            if !self.lp_off.is_multiple_of(8) {
                self.report(format!(
                    "line pointer to page offset {} is not maximally aligned",
                    self.lp_off
                ));
                continue;
            }
            if self.lp_len < HEAP_HDR as usize {
                self.report(format!(
                    "line pointer length {} is less than the minimum tuple header size {HEAP_HDR}",
                    self.lp_len
                ));
                continue;
            }
            if self.lp_off + self.lp_len > BLCKSZ {
                self.report(format!(
                    "line pointer to page offset {} with length {} ends beyond maximum page offset {BLCKSZ}",
                    self.lp_off, self.lp_len
                ));
                continue;
            }
            lp_valid[off] = true;
            self.natts = (self.infomask2() & heap::HEAP_NATTS_MASK) as usize;
            xmin_status[off] = self.check_tuple()?;
            let h = self.hdr();
            let (nextblk, nextoff) = (
                (u16_le(h, 12) as u32) << 16 | u16_le(h, 14) as u32,
                u16_le(h, 16) as usize,
            );
            if nextblk == self.blkno && nextoff != off && (1..=maxoff).contains(&nextoff) {
                successor[off] = nextoff as u16;
            }
        }
        // HOT chains
        self.attnum = -1;
        for off in 1..=maxoff {
            self.offnum = off as u16;
            let next = successor[off] as usize;
            if next == 0 || !lp_valid[next] {
                continue;
            }
            let curr_lp = page::item_id(&self.page[..], off as u16);
            let next_lp = page::item_id(&self.page[..], next as u16);
            let heap_only = |p: &[u8], lp: &page::ItemId| {
                u16_le(p, lp.off as usize + 18) & heap::HEAP_ONLY_TUPLE != 0
            };
            if curr_lp.flags == page::LP_REDIRECT {
                if !heap_only(&self.page[..], &next_lp) {
                    self.report(format!(
                        "redirected line pointer points to a non-heap-only tuple at offset {next}"
                    ));
                }
                if predecessor[next] != 0 {
                    self.report(format!(
                        "redirect line pointer points to offset {next}, but offset {} also points there",
                        predecessor[next]
                    ));
                    continue;
                }
                predecessor[next] = off as u16;
                continue;
            }
            if next_lp.flags == page::LP_REDIRECT {
                continue;
            }
            self.lp_off = curr_lp.off as usize;
            let curr_xmax = self.update_xid()?;
            let curr_xmin = self.xmin();
            let curr_hot = self.infomask2() & heap::HEAP_HOT_UPDATED != 0;
            let next_xmin = xmin_at(&self.page[..], next_lp.off as usize);
            if curr_xmax == 0 || curr_xmax != next_xmin {
                continue;
            }
            if predecessor[next] != 0 {
                self.report(format!(
                    "tuple points to new version at offset {next}, but offset {} also points there",
                    predecessor[next]
                ));
                continue;
            }
            predecessor[next] = off as u16;
            let next_heap_only = heap_only(&self.page[..], &next_lp);
            if !curr_hot && next_heap_only {
                self.report(format!(
                    "non-heap-only update produced a heap-only tuple at offset {next}"
                ));
            }
            if curr_hot && !next_heap_only {
                self.report(format!(
                    "heap-only update produced a non-heap only tuple at offset {next}"
                ));
            }
            match (xmin_status[off], xmin_status[next]) {
                (Some(XidStatus::InProgress), Some(XidStatus::Committed))
                    if self.c.xid_in_progress(curr_xmin) =>
                {
                    self.report(format!(
                        "tuple with in-progress xmin {curr_xmin} was updated to produce a tuple at offset {off} with committed xmin {next_xmin}"
                    ));
                }
                (Some(XidStatus::Aborted), Some(XidStatus::InProgress)) => {
                    self.report(format!(
                        "tuple with aborted xmin {curr_xmin} was updated to produce a tuple at offset {off} with in-progress xmin {next_xmin}"
                    ));
                }
                (Some(XidStatus::Aborted), Some(XidStatus::Committed)) => {
                    self.report(format!(
                        "tuple with aborted xmin {curr_xmin} was updated to produce a tuple at offset {off} with committed xmin {next_xmin}"
                    ));
                }
                _ => {}
            }
        }
        for off in 1..=maxoff {
            self.offnum = off as u16;
            if matches!(
                xmin_status[off],
                Some(XidStatus::Committed | XidStatus::InProgress)
            ) && predecessor[off] == 0
            {
                let lp = page::item_id(&self.page[..], off as u16);
                if lp.flags != page::LP_REDIRECT
                    && u16_le(&self.page[..], lp.off as usize + 18) & heap::HEAP_ONLY_TUPLE != 0
                {
                    self.report("tuple is root of chain but is marked as heap-only tuple".into());
                }
            }
        }
        for ta in std::mem::take(&mut self.toasted) {
            self.check_toasted_attribute(&ta)?;
        }
        Ok(())
    }
}

// matches contrib/amcheck/verify_heapam.c verify_heapam
fn verify_heapam(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    for (i, what) in ["relation", "on_error_stop", "check_toast", "skip"]
        .iter()
        .enumerate()
    {
        if a[i].is_none() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "%s cannot be null", *what
            ));
        }
    }
    let skip = s(a[3].as_ref().unwrap()).to_ascii_lowercase();
    let skip_bits = match skip.as_str() {
        "all-visible" => 1,
        "all-frozen" => 2,
        "none" => 0,
        _ => {
            return Err(
                error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid skip option").hint(
                    "Valid skip options are \"all-visible\", \"all-frozen\", and \"none\".",
                    vec![],
                ),
            );
        }
    };
    let env = cx.env()?;
    let x = env.xact;
    let safe_xmin = x.snapshot().xmin;
    let r = open(cx, a[0].as_ref().unwrap().as_oid())?;
    if !matches!(r.relkind, b'r' | b'm' | b't' | b'S') {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot check relation \"%s\"",
            r.name.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    if r.relkind != b'S' && r.relam != 2 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "only heap AM is supported"
        ));
    }
    let n = r.nblocks(Fork::Main)?;
    if n == 0 {
        return rows(vec![]);
    }
    let range = |i: usize, what: &str, dflt: u32| -> Result<u32> {
        match &a[i] {
            None => Ok(dflt),
            Some(d) => {
                let v = d.as_i64();
                if v < 0 || v >= n as i64 {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "%s block number must be between 0 and %u",
                        what,
                        n - 1
                    ));
                }
                Ok(v as u32)
            }
        }
    };
    let (first, last) = (range(4, "starting", 0)?, range(5, "ending", n - 1)?);
    let stop = a[1].as_ref().unwrap().as_bool();
    let check_toast = a[2].as_ref().unwrap().as_bool();
    let cat = cx.io.cat;
    let pc = cat.rel(r.relid).unwrap();
    let toast = match pc.reltoastrelid {
        t if t != 0 && check_toast => {
            let ix = cat.indexes_of(t).next().map(|i| i.indexrelid);
            match ix {
                Some(ix) => Some((
                    cat.locator(r.cluster, t)?,
                    crate::partsupport::btree(cat, r.cluster, ix)?,
                )),
                None => None,
            }
        }
        _ => None,
    };
    let mut hc = HeapCheck {
        c: r.cluster,
        x,
        next_fxid: 0,
        oldest_fxid: 0,
        safe_xmin,
        next_mxact: 0,
        oldest_mxact: 0,
        cached: None,
        relfrozenxid: pc.relfrozenxid,
        relfrozenfxid: 0,
        relminmxid: pc.relminmxid,
        has_toast_rel: pc.reltoastrelid != 0,
        toast,
        desc: cat.tuple_desc(r.relid),
        blkno: 0,
        page: Box::new([0; BLCKSZ]),
        offnum: 0,
        lp_off: 0,
        lp_len: 0,
        natts: 0,
        offset: 0,
        attnum: -1,
        tuple_could_be_pruned: false,
        toasted: Vec::new(),
        is_corrupt: false,
        out: Vec::new(),
    };
    hc.update_cached_xid_range();
    hc.update_cached_mxid_range();
    hc.relfrozenfxid = hc.fxid(hc.relfrozenxid);
    let _ring = storage::bufmgr::bulkread_ring();
    for blk in first..=last {
        if skip_bits != 0 && vm_status(&r, blk)? & skip_bits != 0 {
            continue;
        }
        hc.blkno = blk;
        hc.page = r.page(Fork::Main, blk)?;
        hc.check_page()?;
        if stop && hc.is_corrupt {
            break;
        }
    }
    rows(hc.out)
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    Some(match prosrc {
        "bt_index_check" => Scalar(bt_index_check),
        "bt_index_parent_check" => Scalar(bt_index_parent_check),
        "gin_index_check" => Scalar(gin_check),
        "verify_heapam" => Set(verify_heapam),
        _ => return None,
    })
}

/// `visibilitymap_get_status` (contrib pg_visibility has its own on ext).
fn vm_status(r: &Rel, blk: u32) -> Result<u8> {
    const PER_PAGE: u32 = (BLCKSZ - page::HEADER_SIZE) as u32 * 4;
    let (map_blk, rest) = (blk / PER_PAGE, blk % PER_PAGE);
    if map_blk >= r.nblocks(Fork::Vm)? {
        return Ok(0);
    }
    let p = r.page(Fork::Vm, map_blk)?;
    Ok((p[page::HEADER_SIZE + rest as usize / 4] >> ((rest % 4) * 2)) & 3)
}
