//! CREATE TABLE and DROP TABLE: the catalog rows stock 19 writes
//! (src/backend/catalog/heap.c `heap_create_with_catalog`, pg_type.c,
//! toasting.c, index.c, dependency.c, pg_constraint.c), inserted and deleted
//! with the storage crate's heap writes in the caller's transaction (and
//! catalog index entries, `crate::indexing`).
//!
//! # Also not here
//!
//! The `adbin` text of defaults and the objects it depends on come from
//! the caller (the query crate's `cookDefault`).
//! Inheritance (pg_inherits, `attinhcount`, inherited NOT NULL constraints)
//! comes merged from the caller (the query crate's `MergeAttributes`).
//! Partition keys and bounds are `crate::partition`'s. No ACLs, CHECK/UNIQUE/PK/FK constraints,
//! tablespaces, or `IF NOT EXISTS`
//! (check `rel_by_name` first). A same-named auto-generated array type is renamed
//! (`moveArrayTypeName`).

use crate::rows::make_array;
use crate::{AclKind, CatalogSnapshot, PG_CATALOG_NAMESPACE, Row};
use errors::{Arg, Msg, Result, args, error, sqlstate};
use std::collections::HashSet;
use storage::xact::FIRST_NORMAL_OBJECT_ID;
use storage::{Attr, Oid, RelFileLocator, Transaction, heapam};
use types::Datum;

// Catalog OIDs (pg_*.h `CATALOG(..., oid)`).
pub(crate) const PG_TYPE: Oid = 1247;
pub(crate) const PG_ATTRIBUTE: Oid = 1249;
pub(crate) const PG_CLASS: Oid = 1259;
pub(crate) const PG_AUTHID: Oid = 1260;
pub(crate) const PG_SHDEPEND: Oid = 1214;
pub(crate) const PG_NAMESPACE: Oid = 2615;
pub(crate) const PG_ATTRDEF: Oid = 2604;
pub(crate) const PG_CONSTRAINT: Oid = 2606;
pub(crate) const PG_DEPEND: Oid = 2608;
pub(crate) const PG_DESCRIPTION: Oid = 2609;
pub(crate) const PG_INDEX: Oid = 2610;
pub(crate) const PG_INHERITS: Oid = 2611;
pub(crate) const PG_PARTITIONED_TABLE: Oid = 3350;
pub(crate) const PG_STATISTIC: Oid = 2619;
pub(crate) const PG_REWRITE: Oid = 2618;
pub(crate) const PG_COLLATION: Oid = 3456;
pub(crate) const PG_TOAST_NAMESPACE: Oid = 99;
pub(crate) const BTREE_AM: Oid = 403;
pub(crate) const BOOTSTRAP_SUPERUSERID: Oid = 10;
pub(crate) const DEFAULT_COLLATION_OID: Oid = 100;
/// `FirstUnpinnedObjectId`: dependencies on objects below it aren't recorded.
pub(crate) const FIRST_UNPINNED_OBJECT_ID: Oid = 12000;
pub(crate) const MAX_HEAP_ATTRIBUTE_NUMBER: usize = 1600;
/// `TOAST_TUPLE_THRESHOLD` for 8 kB pages.
pub(crate) const TOAST_TUPLE_THRESHOLD: usize = 2032;
pub(crate) const NAMEDATALEN: usize = 64;

/// A column of CREATE TABLE, resolved by the analyzer.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub typid: Oid,
    /// -1 if none.
    pub typmod: i32,
    /// Declared array dimensions (`int[][]` = 2), as stock stores it.
    pub ndims: i16,
    /// `COLLATE`, else the type's collation.
    pub collation: Option<Oid>,
    /// A NOT NULL constraint of its own (inherited ones are in
    /// [`CreateTable::inherited_not_nulls`]).
    pub not_null: bool,
    /// The NOT NULL constraint's own name (`CONSTRAINT name NOT NULL`, or
    /// copied by LIKE), else one is chosen.
    pub not_null_name: Option<String>,
    /// `pg_attrdef.adbin`: `nodeToString` of the cooked default.
    pub default: Option<String>,
    /// What the default uses, `(classid, objid, objsubid)`, sorted and
    /// without duplicates (dependency.c `find_expr_references_walker`);
    /// recorded as normal dependencies unless pinned.
    pub default_deps: Vec<(Oid, Oid, i32)>,
    /// `attgenerated`: `s` (STORED), `v` (VIRTUAL) or 0; `default` is then the
    /// generation expression.
    pub generated: u8,
    /// `attinhcount`: the parents it comes from.
    pub inhcount: i16,
    /// `attislocal`: also defined by the table itself.
    pub is_local: bool,
    /// `attcompression`: `p` (pglz), `l` (lz4) or 0 for the default.
    pub compression: u8,
    /// `attstorage` from a parent or LIKE ... INCLUDING STORAGE (stock's
    /// `ColumnDef.storage`); 0 if none.
    pub storage: u8,
    /// `attstorage` from the column's own STORAGE clause (`storage_name`,
    /// resolved); used when `storage` is 0.
    pub storage_clause: u8,
}

/// CREATE TABLE (heap).
#[derive(Clone, Debug, PartialEq)]
pub struct CreateTable {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    pub columns: Vec<ColumnDef>,
    /// `relpersistence`: `p`, `u` (unlogged: init forks) or `t` (in the
    /// session's `pg_temp_N`, TOAST in `pg_toast_temp_N`).
    pub persistence: u8,
    /// `reloptions` (`name=value` items, already validated), if any.
    pub options: Vec<String>,
    /// The TOAST table's `reloptions` (`toast.` options).
    pub toast_options: Vec<String>,
    /// `reltablespace`: 0 for the database's default tablespace.
    pub tablespace: Oid,
    /// `INHERITS`: the parents, in order (pg_inherits `inhseqno`).
    pub parents: Vec<Oid>,
    /// The parents' NOT NULL constraints, `(attnum here, name)`
    /// (MergeAttributes' `supnotnulls`).
    pub inherited_not_nulls: Vec<(i16, String)>,
    /// Names of CHECK constraints the statement names itself: generated
    /// NOT NULL names avoid them.
    pub reserved_constraint_names: Vec<String>,
    /// `relkind`: `r`, `p` (partitioned: no storage), or `c` for a
    /// composite type (`CREATE TYPE ... AS (...)`, no storage, no system
    /// columns).
    pub kind: u8,
    /// `relam`: the table access method (0 for relations without one).
    pub am: Oid,
    /// `anyarray` columns are allowed (`CHKATYPE_ANYARRAY`, with
    /// `allow_system_table_mods`: system_views.sql's pg_stats).
    pub allow_anyarray: bool,
}

/// `pg_class.reloptions` / `attoptions` from `name=value` items.
pub(crate) fn text_array(items: &[String]) -> Option<Datum> {
    let elems: Vec<Datum> = items
        .iter()
        .map(|s| Datum::from_bytes(s.as_bytes()))
        .collect();
    (!items.is_empty()).then(|| make_array(25, 1, &elems, -1, b'i'))
}

/// A value list for one catalog row, by column name.
pub(crate) type Vals = Vec<(&'static str, Option<Datum>)>;

pub(crate) fn oid(v: Oid) -> Option<Datum> {
    Some(Datum::from_oid(v))
}
pub(crate) fn int2(v: i16) -> Option<Datum> {
    Some(Datum::from_i16(v))
}
pub(crate) fn float4(v: f32) -> Option<Datum> {
    Some(Datum::from_f32(v))
}
pub(crate) fn int4(v: i32) -> Option<Datum> {
    Some(Datum::from_i32(v))
}
pub(crate) fn boolean(v: bool) -> Option<Datum> {
    Some(Datum::from_bool(v))
}
pub(crate) fn ch(v: u8) -> Option<Datum> {
    Some(Datum::from_char(v))
}
/// A `name` column value; names reaching the catalog are truncated already
/// (lexer, [`make_object_name`]).
pub(crate) fn name(v: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::name_padded(v)))
}
pub(crate) fn text(v: &str) -> Option<Datum> {
    Some(Datum::from_bytes(v.as_bytes()))
}

/// One row to insert into a catalog, and the typed row to add to the
/// snapshot.
pub(crate) struct Writer<'a> {
    pub snap: &'a CatalogSnapshot,
    pub x: &'a Transaction,
}

impl Writer<'_> {
    fn loc(&self, relid: Oid) -> Result<RelFileLocator> {
        self.snap.write_locator(self.x, relid)
    }

    /// `CatalogTupleInsert`; every column must be named in `vals`.
    pub(crate) fn insert(&self, relid: Oid, vals: Vals) -> Result<(Vec<Attr>, Vec<Option<Datum>>)> {
        let desc = self.snap.tuple_desc(relid);
        // (callers mostly list the columns in order: try that slot first)
        let values: Option<Vec<Option<Datum>>> = (desc.iter().enumerate())
            .map(|(i, a)| {
                let v = (vals.get(i).filter(|v| v.0 == a.name))
                    .or_else(|| vals.iter().find(|v| v.0 == a.name))?;
                Some(v.1.clone())
            })
            .collect();
        let Some(values) = values.filter(|_| vals.len() == desc.len()) else {
            // a caller's bug or a broken catalog snapshot (P1-393): an
            // internal error like stock's elog(ERROR), logged with the
            // descriptor
            let e = error!(
                sqlstate::INTERNAL_ERROR,
                "%d values for the %d columns of catalog %u",
                vals.len(),
                desc.len(),
                relid
            );
            let names: Vec<&str> = desc.iter().map(|a| a.name.as_str()).collect();
            eprintln!("{e}: columns {names:?}");
            return Err(e);
        };
        if relid == PG_DEPEND || relid == PG_SHDEPEND {
            self.lock_referenced(relid, &desc, &values)?;
        }
        (self.snap).tuple_insert(self.x, relid, self.loc(relid)?, &desc, &values)?;
        Ok((desc, values))
    }

    /// A new `pg_depend` / `pg_shdepend` row's referenced object is locked
    /// first, so a concurrent DROP waits for us or we see it gone
    /// (pg_depend.c `recordMultipleDependencies`, pg_shdepend.c
    /// `shdepAddDependency` / `shdepChangeDep`).
    fn lock_referenced(&self, relid: Oid, desc: &[Attr], values: &[Option<Datum>]) -> Result<()> {
        let col = |n: &str| {
            let i = desc.iter().position(|a| a.name == n).unwrap();
            values[i].as_ref().map_or(0, |d| d.as_oid())
        };
        let (class, obj) = (col("refclassid"), col("refobjid"));
        if is_pinned(class, obj) {
            return Ok(());
        }
        if relid == PG_DEPEND {
            self.snap.dependency_lock_and_check(self.x, class, obj)
        } else {
            self.snap.shdep_lock_and_check(self.x, class, obj)
        }
    }

    /// Insert and return the snapshot's typed row.
    pub(crate) fn insert_row<R: Row>(&self, vals: Vals) -> Result<R> {
        let (desc, values) = self.insert(R::RELID, vals)?;
        let picked: Vec<Option<Datum>> = (R::COLUMNS.iter().enumerate())
            .map(|(i, c)| {
                let at = (desc.get(i).filter(|a| a.name == *c).map(|_| i))
                    .unwrap_or_else(|| desc.iter().position(|a| a.name == *c).unwrap());
                values[at].clone()
            })
            .collect();
        Ok(R::from_values(&picked).expect("row we just built"))
    }

    /// `recordDependencyOn` (skipping pinned referenced objects).
    pub(crate) fn depend(
        &self,
        obj: (Oid, Oid, i32),
        refobj: (Oid, Oid, i32),
        deptype: u8,
    ) -> Result<()> {
        if is_pinned(refobj.0, refobj.1) {
            return Ok(());
        }
        self.insert(
            PG_DEPEND,
            vec![
                ("classid", oid(obj.0)),
                ("objid", oid(obj.1)),
                ("objsubid", int4(obj.2)),
                ("refclassid", oid(refobj.0)),
                ("refobjid", oid(refobj.1)),
                ("refobjsubid", int4(refobj.2)),
                ("deptype", ch(deptype)),
            ],
        )
        .map(drop)
    }
}

/// catalog.c `IsPinnedObject`.
pub(crate) fn is_pinned(class: Oid, obj: Oid) -> bool {
    const PG_DATABASE: Oid = 1262;
    obj < FIRST_UNPINNED_OBJECT_ID
        && class != PG_DATABASE
        && !(class == PG_NAMESPACE && obj == 2200)
}

/// `pg_encoding_max_length` for server encodings (src/common/wchar.c).
fn encoding_max_length(enc: i32) -> i32 {
    match enc {
        4 | 6 | 7 => 4, // EUC_TW, UTF8, MULE_INTERNAL
        1 | 3 | 5 => 3, // EUC_JP, EUC_KR, EUC_JIS_2004
        2 => 2,         // EUC_CN
        _ => 1,
    }
}

/// format_type.c `type_maximum_size`, -1 = unbounded.
fn type_maximum_size(typid: Oid, typmod: i32, enc: i32) -> i32 {
    if typmod < 0 {
        return -1;
    }
    match typid {
        1042 | 1043 => (typmod - 4) * encoding_max_length(enc) + 4, // bpchar, varchar
        1700 if typmod >= 4 => 8 + (((typmod - 4) >> 16 & 0xffff) + 6) / 4 * 2, // numeric
        1560 | 1562 => (typmod + 7) / 8 + 8,                        // bit, varbit
        _ => -1,
    }
}

/// `heapam_relation_needs_toast_table`.
pub(crate) fn needs_toast_table(atts: &[Attr], typmods: &[i32], enc: i32) -> bool {
    let (mut len, mut unknown, mut toastable) = (0usize, false, false);
    for (a, &m) in atts.iter().zip(typmods) {
        len = len.next_multiple_of(storage::heap::alignby(a.align));
        if a.len > 0 {
            len += a.len as usize;
        } else {
            match type_maximum_size(a.typid, m, enc) {
                n if n < 0 => unknown = true,
                n => len += n as usize,
            }
            toastable |= a.storage != b'p';
        }
    }
    if !toastable {
        return false;
    }
    unknown
        || (23 + atts.len().div_ceil(8)).next_multiple_of(8) + len.next_multiple_of(8)
            > TOAST_TUPLE_THRESHOLD
}

/// `pg_mbcliplen`: the longest prefix of at most `n` bytes of database
/// encoding `enc`.
pub(crate) fn clip<'a>(s: &'a str, n: usize, enc: &str) -> &'a str {
    types::mb::clip_stored(s, n, enc).0
}

/// indexcmds.c `makeObjectName`, in database encoding `enc`.
pub fn make_object_name(name1: &str, name2: &str, label: &str, enc: &str) -> String {
    let overhead =
        if name2.is_empty() { 0 } else { 1 } + if label.is_empty() { 0 } else { label.len() + 1 };
    let avail = NAMEDATALEN - 1 - overhead;
    let (mut n1, mut n2) = (
        types::mb::stored_len(name1, enc),
        types::mb::stored_len(name2, enc),
    );
    while n1 + n2 > avail {
        if n1 > n2 { n1 -= 1 } else { n2 -= 1 }
    }
    let mut s = clip(name1, n1, enc).to_string();
    if !name2.is_empty() {
        s.push('_');
        s.push_str(clip(name2, n2, enc));
    }
    if !label.is_empty() {
        s.push('_');
        s.push_str(label);
    }
    s
}

/// The system columns every heap has (heap.c `SysAtt`): name, attnum,
/// type, len, byval, align.
const SYSTEM_COLUMNS: [(&str, i16, Oid, i16, bool, u8); 6] = [
    ("ctid", -1, 27, 6, false, b's'),
    ("xmin", -2, 28, 4, true, b'i'),
    ("cmin", -3, 29, 4, true, b'i'),
    ("xmax", -4, 28, 4, true, b'i'),
    ("cmax", -5, 29, 4, true, b'i'),
    ("tableoid", -6, 26, 4, true, b'i'),
];

/// The TOAST table to make for a relation.
pub(crate) struct NewToast {
    pub oid: Oid,
    /// The relfilenumbers of the table and its index.
    pub files: [Oid; 2],
    /// The parent's `relam` (create_toast_table).
    pub am: Oid,
    pub index: Oid,
    pub namespace: Oid,
    pub owner: Oid,
    pub persistence: u8,
    pub frozenxid: u32,
    pub minmxid: u32,
    pub options: Vec<String>,
    /// The parent's `reltablespace`.
    pub tablespace: Oid,
}

/// An index build on an empty heap: the metapage, also in the init fork
/// of an unlogged index (`btbuildempty`).
pub fn build_empty_btree(
    c: &storage::Cluster,
    loc: RelFileLocator,
    persistence: u8,
    allequalimage: bool,
) -> Result<()> {
    heapam::init_block(c, loc, storage::Fork::Main, |p| {
        btree_metapage(p, allequalimage)
    })?;
    if persistence == b'u' {
        heapam::init_block(c, loc, storage::Fork::Init, |p| {
            btree_metapage(p, allequalimage)
        })?;
    }
    Ok(())
}

/// The system columns' pg_attribute rows.
pub(crate) fn system_columns(w: &Writer, rows: &mut crate::Rows, rel: Oid) -> Result<()> {
    for (n, num, typid, len, byval, align) in SYSTEM_COLUMNS {
        rows.attribute.push(w.insert_row(attribute_vals(
            rel,
            &AttRow {
                name: n,
                num,
                typid,
                typmod: -1,
                ndims: 0,
                len,
                byval,
                align,
                storage: b'p',
                notnull: true,
                hasdef: false,
                generated: 0,
                collation: 0,
                options: None,
                islocal: true,
                inhcount: 0,
                compression: 0,
            },
        ))?);
    }
    Ok(())
}

/// One pg_attribute row's own fields.
pub(crate) struct AttRow<'a> {
    pub(crate) name: &'a str,
    pub(crate) num: i16,
    pub(crate) typid: Oid,
    pub(crate) typmod: i32,
    pub(crate) ndims: i16,
    pub(crate) len: i16,
    pub(crate) byval: bool,
    pub(crate) align: u8,
    pub(crate) storage: u8,
    pub(crate) notnull: bool,
    pub(crate) hasdef: bool,
    pub(crate) generated: u8,
    pub(crate) collation: Oid,
    pub(crate) options: Option<Datum>,
    pub(crate) islocal: bool,
    pub(crate) inhcount: i16,
    pub(crate) compression: u8,
}

pub(crate) fn attribute_vals(relid: Oid, a: &AttRow) -> Vals {
    vec![
        ("attrelid", oid(relid)),
        ("attname", name(a.name)),
        ("atttypid", oid(a.typid)),
        ("attlen", int2(a.len)),
        ("attnum", int2(a.num)),
        ("atttypmod", int4(a.typmod)),
        ("attndims", int2(a.ndims)),
        ("attbyval", boolean(a.byval)),
        ("attalign", ch(a.align)),
        ("attstorage", ch(a.storage)),
        ("attcompression", ch(a.compression)),
        ("attnotnull", boolean(a.notnull)),
        ("atthasdef", boolean(a.hasdef)),
        ("atthasmissing", boolean(false)),
        ("attidentity", ch(0)),
        ("attgenerated", ch(a.generated)),
        ("attisdropped", boolean(false)),
        ("attislocal", boolean(a.islocal)),
        ("attinhcount", int2(a.inhcount)),
        ("attcollation", oid(a.collation)),
        ("attstattarget", None),
        ("attacl", None),
        ("attoptions", a.options.clone()),
        ("attfdwoptions", None),
        ("attmissingval", None),
    ]
}

/// A NOT NULL constraint's pg_constraint row (`StoreRelNotNull`).
pub(crate) fn not_null_vals(
    con: Oid,
    conname: &str,
    nsp: Oid,
    relid: Oid,
    attnum: i16,
    (islocal, inhcount): (bool, i16),
) -> Vals {
    vec![
        ("oid", oid(con)),
        ("conname", name(conname)),
        ("connamespace", oid(nsp)),
        ("contype", ch(b'n')),
        ("condeferrable", boolean(false)),
        ("condeferred", boolean(false)),
        ("conenforced", boolean(true)),
        ("convalidated", boolean(true)),
        ("conrelid", oid(relid)),
        ("contypid", oid(0)),
        ("conindid", oid(0)),
        ("conparentid", oid(0)),
        ("confrelid", oid(0)),
        ("confupdtype", ch(b' ')),
        ("confdeltype", ch(b' ')),
        ("confmatchtype", ch(b' ')),
        ("conislocal", boolean(islocal)),
        ("coninhcount", int2(inhcount)),
        ("connoinherit", boolean(false)),
        ("conperiod", boolean(false)),
        (
            "conkey",
            Some(make_array(21, 1, &[Datum::from_i16(attnum)], 2, b's')),
        ),
        ("confkey", None),
        ("conpfeqop", None),
        ("conppeqop", None),
        ("conffeqop", None),
        ("confdelsetcols", None),
        ("conexclop", None),
        ("conbin", None),
    ]
}

/// pg_class fields that differ between the relations we create.
pub(crate) struct ClassRow<'a> {
    pub(crate) oid: Oid,
    /// `relfilenode` where not the OID (pg_upgrade preserves it).
    pub(crate) filenode: Oid,
    pub(crate) name: &'a str,
    pub(crate) namespace: Oid,
    pub(crate) reltype: Oid,
    pub(crate) owner: Oid,
    pub(crate) am: Oid,
    pub(crate) pages: i32,
    pub(crate) tuples: f32,
    pub(crate) toastrelid: Oid,
    pub(crate) hasindex: bool,
    pub(crate) kind: u8,
    pub(crate) natts: i16,
    pub(crate) replident: u8,
    pub(crate) frozenxid: u32,
    pub(crate) minmxid: u32,
    pub(crate) persistence: u8,
    pub(crate) options: Option<Datum>,
    pub(crate) tablespace: Oid,
}

/// `vals` with column `col` set to `v`.
pub(crate) fn with_col(mut vals: Vals, col: &str, v: Option<Datum>) -> Vals {
    for e in vals.iter_mut().filter(|e| e.0 == col) {
        e.1 = v.clone();
    }
    vals
}

pub(crate) fn class_vals(c: &ClassRow) -> Vals {
    vec![
        ("oid", oid(c.oid)),
        ("relname", name(c.name)),
        ("relnamespace", oid(c.namespace)),
        ("reltype", oid(c.reltype)),
        ("reloftype", oid(0)),
        ("relowner", oid(c.owner)),
        ("relam", oid(c.am)),
        (
            "relfilenode",
            oid(if matches!(c.kind, b'c' | b'v' | b'p' | b'I') {
                0
            } else if c.filenode != 0 {
                c.filenode
            } else {
                c.oid
            }),
        ),
        ("reltablespace", oid(c.tablespace)),
        ("relpages", int4(c.pages)),
        ("reltuples", Some(Datum::from_f32(c.tuples))),
        ("relallvisible", int4(0)),
        ("relallfrozen", int4(0)),
        ("reltoastrelid", oid(c.toastrelid)),
        ("relhasindex", boolean(c.hasindex)),
        ("relisshared", boolean(false)),
        ("relpersistence", ch(c.persistence)),
        ("relkind", ch(c.kind)),
        ("relnatts", int2(c.natts)),
        ("relchecks", int2(0)),
        ("relhasrules", boolean(matches!(c.kind, b'v' | b'm'))),
        ("relhastriggers", boolean(false)),
        ("relhassubclass", boolean(false)),
        ("relrowsecurity", boolean(false)),
        ("relforcerowsecurity", boolean(false)),
        ("relispopulated", boolean(c.kind != b'm')),
        ("relreplident", ch(c.replident)),
        ("relispartition", boolean(false)),
        ("relrewrite", oid(0)),
        ("relfrozenxid", oid(c.frozenxid)),
        ("relminmxid", oid(c.minmxid)),
        ("relacl", None),
        ("reloptions", c.options.clone()),
        ("relpartbound", None),
    ]
}

fn type_vals(
    t: &[(&'static str, Option<Datum>)],
    common: &[(&'static str, Option<Datum>)],
) -> Vals {
    t.iter().chain(common).cloned().collect()
}

/// The empty btree an index build on an empty heap writes: just the
/// metapage (nbtpage.c `_bt_initmetapage`, root `P_NONE`).
pub(crate) fn btree_metapage(p: &mut [u8], allequalimage: bool) {
    storage::nbtree::init_metapage(p, 0, 0, allequalimage);
}

/// pg_upgrade's "next" value `f` (`binary_upgrade_next_*`), taken (reset to
/// unset, as stock consumes it); `None` outside binary upgrade mode. Unset in
/// binary upgrade mode: stock's error `msg` (the dump script must say).
pub(crate) fn upgrade_next(
    x: &Transaction,
    f: fn(&storage::BinaryUpgrade) -> &std::cell::Cell<Oid>,
    msg: &'static str,
) -> Result<Option<Oid>> {
    let Some(b) = x.binary_upgrade() else {
        return Ok(None);
    };
    match f(&b).replace(0) {
        0 => Err(errors::PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_PARAMETER_VALUE,
            msg,
            vec![],
        )),
        o => Ok(Some(o)),
    }
}

/// The attribute version of each of a new relation's `natts` columns
/// (0: unversioned): `version`, but pg_upgrade's in binary upgrade mode.
// matches src/backend/catalog/heap.c SetBinaryUpgradeAttributeVersions
fn attribute_versions(
    x: &Transaction,
    relname: &str,
    natts: usize,
    version: u64,
) -> Result<Vec<u64>> {
    let Some(b) = x.binary_upgrade() else {
        return Ok(vec![version; natts]);
    };
    let Some(v) = b.attribute_versions.borrow_mut().take() else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "attribute version values not set for \"%s\" when in binary upgrade mode", relname
        ));
    };
    if v.len() != natts {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "expected %d attribute version values for \"%s\" when in binary upgrade mode, got %d",
            natts as i32,
            relname,
            v.len() as i32
        ));
    }
    Ok(v)
}

/// The heap tids index `bt` has for the OIDs `key` (its leading columns).
pub(crate) fn index_tids(
    c: &storage::Cluster,
    bt: &storage::nbtree::BtIndex,
    key: &[Oid],
) -> Result<Vec<storage::Tid>> {
    use storage::nbtree::scan::{BT_EQUAL, BtScan, ScanKey};
    let sk = (key.iter().enumerate())
        .map(|(i, &k)| ScanKey {
            attno: i + 1,
            strategy: BT_EQUAL,
            arg: Some(Datum::from_oid(k)),
            cmp: bt.keys[i].cmp.clone(),
        })
        .collect();
    (BtScan::new(c, bt, sk, false).tids_only())
        .map(|e| e.map(|(t, _)| t))
        .collect()
}

impl CatalogSnapshot {
    /// `GetNewOidWithIndex`: a fresh OID not used in `catalog`.
    pub(crate) fn new_oid(&self, x: &Transaction, used: impl Fn(Oid) -> bool) -> Result<Oid> {
        loop {
            let o = x.cluster().new_oid()?;
            if !used(o) {
                return Ok(o);
            }
        }
    }

    /// `GetNewRelFileNumber`: an OID unused in pg_class whose file doesn't
    /// exist yet (`backend`: a temporary relation's, see `RelFileLocator`).
    pub(crate) fn new_relfilenode(&self, x: &Transaction, backend: Option<u32>) -> Result<Oid> {
        let c = x.cluster();
        loop {
            let o = self.new_oid(x, |o| self.rel(o).is_some())?;
            let loc = RelFileLocator {
                spc: self.db.tablespace,
                db: self.db.oid,
                rel: o,
                backend,
            };
            if !c.smgr.file_number_taken(&loc) {
                return Ok(o);
            }
        }
    }

    /// `heap_create_with_catalog`'s OID and relfilenumber (none: `stored`
    /// false): pg_upgrade's in binary upgrade mode, else a fresh one.
    pub(crate) fn heap_oids(
        &self,
        x: &Transaction,
        backend: Option<u32>,
        stored: bool,
    ) -> Result<(Oid, Oid)> {
        // matches src/backend/catalog/heap.c heap_create_with_catalog
        let msg = "pg_class heap OID value not set when in binary upgrade mode";
        Ok(match upgrade_next(x, |b| &b.heap_class, msg)? {
            Some(o) if stored => {
                let msg = "relfilenumber value not set when in binary upgrade mode";
                (
                    o,
                    upgrade_next(x, |b| &b.heap_relfilenumber, msg)?.unwrap_or(o),
                )
            }
            Some(o) => (o, 0),
            None if !stored => (self.new_oid(x, |o| self.rel(o).is_some())?, 0),
            None => {
                let o = self.new_relfilenode(x, backend)?;
                (o, o)
            }
        })
    }

    /// `index_create`'s OID and relfilenumber (none: `stored` false):
    /// pg_upgrade's in binary upgrade mode, else a fresh relfilenumber.
    pub(crate) fn index_oids(
        &self,
        x: &Transaction,
        backend: Option<u32>,
        stored: bool,
    ) -> Result<(Oid, Oid)> {
        // matches src/backend/catalog/index.c index_create (binary upgrade)
        let msg = "pg_class index OID value not set when in binary upgrade mode";
        if let Some(o) = upgrade_next(x, |b| &b.index_class, msg)? {
            if !stored {
                return Ok((o, 0));
            }
            let msg = "index relfilenumber value not set when in binary upgrade mode";
            let f = upgrade_next(x, |b| &b.index_relfilenumber, msg)?.unwrap_or(o);
            return Ok((o, f));
        }
        let o = self.new_relfilenode(x, backend)?;
        Ok((o, o))
    }

    /// toasting.c `create_toast_table`'s OIDs and relfilenumbers of the
    /// TOAST table and its index, if one is made: when `needed`, but in
    /// binary upgrade mode iff pg_upgrade gave one.
    pub(crate) fn toast_oids(
        &self,
        x: &Transaction,
        backend: Option<u32>,
        needed: bool,
    ) -> Result<Option<([Oid; 2], [Oid; 2])>> {
        if let Some(b) = x.binary_upgrade() {
            let t = b.toast_class.replace(0);
            if t == 0 {
                return Ok(None);
            }
            let msg = "toast relfilenumber value not set when in binary upgrade mode";
            let tf = upgrade_next(x, |b| &b.toast_relfilenumber, msg)?.unwrap_or(t);
            let (i, f) = self.index_oids(x, backend, true)?;
            return Ok(Some(([t, i], [tf, f])));
        }
        if !needed {
            return Ok(None);
        }
        let t = self.new_relfilenode(x, backend)?;
        let i = self.new_relfilenode(x, backend)?;
        Ok(Some(([t, i], [t, i])))
    }

    pub(crate) fn proc_named(&self, name: &str) -> Oid {
        self.procs_named(name)
            .find(|p| p.pronamespace == PG_CATALOG_NAMESPACE)
            .map_or(0, |p| p.oid)
    }

    /// `ChooseConstraintName`: `name1_name2_label`, else with a number
    /// after the label, unused in namespace `nsp` and not in `others`.
    pub fn choose_constraint_name(
        &self,
        name1: &str,
        name2: &str,
        label: &str,
        nsp: Oid,
        others: &[String],
    ) -> String {
        let taken = |n: &str| {
            others.iter().any(|m| m == n)
                || (self.rows.constraint.iter()).any(|k| k.conname == n && k.connamespace == nsp)
        };
        let mut conname = make_object_name(name1, name2, label, self.encoding());
        for pass in 1.. {
            if !taken(&conname) {
                break;
            }
            conname = make_object_name(name1, name2, &format!("{label}{pass}"), self.encoding());
        }
        conname
    }

    /// `RelationCreateStorage` (+ the init fork of an unlogged relation,
    /// `heapam_relation_set_new_filelocator`).
    pub(crate) fn create_rel_storage(
        &self,
        x: &Transaction,
        loc: RelFileLocator,
        persistence: u8,
    ) -> Result<()> {
        x.create_storage(loc)?;
        if persistence == b'u' {
            x.create_init_fork(loc)?;
        }
        Ok(())
    }

    /// The TOAST namespace for tables in `nsp`: `pg_toast_temp_N` for
    /// `pg_temp_N`, else `pg_toast`.
    pub(crate) fn toast_namespace_for(&self, nsp: Oid) -> Oid {
        self.namespace(nsp)
            .and_then(|n| n.nspname.strip_prefix("pg_temp_"))
            .and_then(|n| self.namespace_by_name(&format!("pg_toast_temp_{n}")))
            .map_or(PG_TOAST_NAMESPACE, |n| n.oid)
    }

    /// The TOAST table of `relid` and its index (toasting.c
    /// `create_toast_table`): rows, dependencies, files, the empty btree.
    pub(crate) fn create_toast(
        &self,
        w: &Writer,
        rows: &mut crate::Rows,
        relid: Oid,
        t: &NewToast,
        backend: Option<u32>,
    ) -> Result<()> {
        let x = w.x;
        let spc = if t.tablespace == 0 {
            self.db.tablespace
        } else {
            t.tablespace
        };
        let loc = |rel| RelFileLocator {
            spc,
            db: self.db.oid,
            rel,
            backend,
        };
        let (toast_oid, toast_index) = (t.oid, t.index);
        let toast_name = format!("pg_toast_{relid}");
        self.create_rel_storage(x, loc(t.files[0]), t.persistence)?;
        rows.class.push(w.insert_row(class_vals(&ClassRow {
            oid: toast_oid,
            filenode: t.files[0],
            name: &toast_name,
            namespace: t.namespace,
            reltype: 0,
            owner: t.owner,
            am: t.am,
            pages: 0,
            tuples: -1.0,
            toastrelid: 0,
            hasindex: true,
            kind: b't',
            natts: 3,
            replident: b'n',
            frozenxid: t.frozenxid,
            minmxid: t.minmxid,
            persistence: t.persistence,
            options: text_array(&t.options),
            tablespace: t.tablespace,
        }))?);
        let toast_cols: [(&str, Oid, i16, bool); 3] = [
            ("chunk_id", 26, 4, true),
            ("chunk_seq", 23, 4, true),
            ("chunk_data", 17, -1, false),
        ];
        for (rel, cols) in [
            (toast_oid, &toast_cols[..]),
            (toast_index, &toast_cols[..2]),
        ] {
            if rel == toast_index {
                rows.class.push(w.insert_row(class_vals(&ClassRow {
                    oid: toast_index,
                    filenode: t.files[1],
                    name: &format!("{toast_name}_index"),
                    namespace: t.namespace,
                    reltype: 0,
                    owner: t.owner,
                    am: BTREE_AM,
                    pages: 1,
                    tuples: 0.0,
                    toastrelid: 0,
                    hasindex: false,
                    kind: b'i',
                    natts: 2,
                    replident: b'n',
                    frozenxid: 0,
                    minmxid: 0,
                    persistence: t.persistence,
                    options: None,
                    tablespace: t.tablespace,
                }))?);
            }
            for (i, &(n, typid, len, byval)) in cols.iter().enumerate() {
                rows.attribute.push(w.insert_row(attribute_vals(
                    rel,
                    &AttRow {
                        name: n,
                        num: i as i16 + 1,
                        typid,
                        typmod: -1,
                        ndims: 0,
                        len,
                        byval,
                        align: b'i',
                        storage: b'p',
                        notnull: false,
                        hasdef: false,
                        generated: 0,
                        collation: 0,
                        options: None,
                        islocal: true,
                        inhcount: 0,
                        compression: 0,
                    },
                ))?);
            }
            if rel == toast_oid {
                system_columns(w, rows, toast_oid)?;
            }
        }
        let opclass =
            |typ| -> Result<Oid> { Ok(self.default_opclass(typ, BTREE_AM)?.unwrap_or(0)) };
        let int2v = |v: [i16; 2]| Some(make_array(21, 0, &v.map(Datum::from_i16), 2, b's'));
        let oidv = |v: [Oid; 2]| Some(make_array(26, 0, &v.map(Datum::from_oid), 4, b'i'));
        rows.index.push(w.insert_row::<crate::PgIndex>(vec![
            ("indexrelid", oid(toast_index)),
            ("indrelid", oid(toast_oid)),
            ("indnatts", int2(2)),
            ("indnkeyatts", int2(2)),
            ("indisunique", boolean(true)),
            ("indnullsnotdistinct", boolean(false)),
            ("indisprimary", boolean(true)),
            ("indisexclusion", boolean(false)),
            ("indimmediate", boolean(true)),
            ("indisclustered", boolean(false)),
            ("indisvalid", boolean(true)),
            ("indcheckxmin", boolean(false)),
            ("indisready", boolean(true)),
            ("indislive", boolean(true)),
            ("indisreplident", boolean(false)),
            ("indkey", int2v([1, 2])),
            ("indcollation", oidv([0, 0])),
            ("indclass", oidv([opclass(26)?, opclass(23)?])),
            ("indoption", int2v([0, 0])),
            ("indexprs", None),
            ("indpred", None),
        ])?);
        w.depend((PG_CLASS, toast_index, 0), (PG_CLASS, toast_oid, 1), b'a')?;
        w.depend((PG_CLASS, toast_index, 0), (PG_CLASS, toast_oid, 2), b'a')?;
        w.depend((PG_CLASS, toast_oid, 0), (PG_CLASS, relid, 0), b'i')?;
        self.create_rel_storage(x, loc(t.files[1]), t.persistence)?;
        build_empty_btree(x.cluster(), loc(t.files[1]), t.persistence, true)
    }

    /// CREATE TABLE: write every catalog row stock writes (relation,
    /// attributes incl. system columns, row type and its array type,
    /// dependencies, NOT NULL constraints, defaults, and the TOAST table
    /// with its index if a column may need one) and create the files.
    /// Returns the new table's OID and a snapshot with the new rows. Call
    /// `command_counter_increment` afterwards like after any statement; on
    /// abort the files are removed and the old snapshot still holds.
    pub fn create_table(
        &self,
        x: &Transaction,
        def: &CreateTable,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let (relid, rows) = self.create_relation(x, def, def.kind)?;
        Ok((relid, CatalogSnapshot::new(self.db, rows)))
    }

    /// `heap_create_with_catalog` for a table (`r`) or a view (`v`: no
    /// storage, no system columns): the new OID and rows.
    pub(crate) fn create_relation(
        &self,
        x: &Transaction,
        def: &CreateTable,
        kind: u8,
    ) -> Result<(Oid, crate::Rows)> {
        let relname = def.name.as_str();
        if self.rel_by_name(relname, def.namespace).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists", relname
            ));
        }
        if def.columns.len() > MAX_HEAP_ATTRIBUTE_NUMBER {
            return Err(error!(
                sqlstate::TOO_MANY_COLUMNS,
                "tables can have at most %d columns", MAX_HEAP_ATTRIBUTE_NUMBER
            ));
        }
        if let Some(t) = self.typ_by_name(relname, def.namespace)
            && t.typisdefined
            && let Some(moved) = self.move_array_type_name(x, t.oid, relname, def.namespace)?
        {
            // heap_create_with_catalog: an automatic array type of the name moves aside
            x.command_counter_increment()?;
            return moved.create_relation(x, def, kind);
        }
        if self.typ_by_name(relname, def.namespace).is_some() {
            return Err(error!(sqlstate::DUPLICATE_OBJECT, "type \"%s\" already exists", relname).hint(
                "A relation has an associated type of the same name, so you must use a name that doesn't conflict with any existing type.",
                args![],
            ));
        }
        let mut atts = Vec::new();
        let mut seen = HashSet::new();
        for col in &def.columns {
            if !seen.insert(col.name.as_str()) {
                return Err(error!(
                    sqlstate::DUPLICATE_COLUMN,
                    "column \"%s\" specified more than once", &col.name
                ));
            }
            let t = self.typ(col.typid).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for type %u", col.typid
                )
            })?;
            if t.typtype == b'p' && !(def.allow_anyarray && col.typid == 2277) {
                // format_type_be: an array type is "element[]"
                let shown = match self.typ(t.typelem) {
                    Some(e) if t.typelem != 0 && t.typname.starts_with('_') => {
                        format!("{}[]", e.typname)
                    }
                    _ => t.typname.clone(),
                };
                return Err(error!(
                    sqlstate::INVALID_TABLE_DEFINITION,
                    "column \"%s\" has pseudo-type %s", &col.name, &shown
                ));
            }
            atts.push(Attr {
                name: col.name.clone(),
                typid: col.typid,
                len: t.typlen,
                byval: t.typbyval,
                align: t.typalign,
                storage: [col.storage, col.storage_clause, t.typstorage]
                    .into_iter()
                    .find(|&s| s != 0)
                    .unwrap(),
            });
        }
        let typmods: Vec<i32> = def.columns.iter().map(|c| c.typmod).collect();
        let encoding = self.database(self.db.oid).map_or(6, |d| d.encoding);
        let array_name = (1..NAMEDATALEN - 1)
            .map(|i| {
                let n = format!("{}{relname}", "_".repeat(i));
                clip(&n, NAMEDATALEN - 1, self.encoding()).to_string()
            })
            .find(|n| self.typ_by_name(n, def.namespace).is_none())
            .ok_or_else(|| {
                error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "could not form array type name for type \"%s\"", relname
                )
            })?;

        let c = x.cluster().clone();
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let xid = x.xid()?;
        let _ = xid; // assigned first so RecentXmin includes it
        let recent_xmin = x.snapshot().xmin;
        let minmxid = c.oldest_multixact();
        let version = c.insert_lsn()?;

        // OIDs in stock's order: relation, array type, row type, defaults,
        // NOT NULL constraints, TOAST table, TOAST index.
        let persistence = def.persistence;
        let backend = (persistence == b't')
            .then(|| self.temp_backend(def.namespace))
            .flatten();
        let composite = kind == b'c';
        let stored = matches!(kind, b'r' | b'm');
        let (relid, filenode) = self.heap_oids(x, backend, stored)?;
        let array_oid = self.array_type_oid(x, &[])?;
        let type_oid = self.type_oid(x, &[array_oid])?;
        let spc = if def.tablespace == 0 {
            self.db.tablespace
        } else {
            def.tablespace
        };
        let loc = |rel| RelFileLocator {
            spc,
            db: self.db.oid,
            rel,
            backend,
        };
        if stored {
            self.create_rel_storage(x, loc(filenode), persistence)?;
        }
        // matches src/backend/catalog/heap.c heap_create_with_catalog: the
        // new relation is AccessExclusiveLock'ed until the end
        x.lock_relation(self.db.oid, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        let toast = stored && needs_toast_table(&atts, &typmods, encoding);
        let versions = attribute_versions(x, relname, def.columns.len(), version)?;

        // Defaults and constraints get their OIDs before the toast table.
        let mut attrdefs = Vec::new();
        for (i, col) in def.columns.iter().enumerate() {
            if let Some(adbin) = &col.default {
                let used: HashSet<Oid> = self.rows.attrdef.iter().map(|d| d.oid).collect();
                let deps = &col.default_deps;
                attrdefs.push((
                    self.new_oid(x, |o| used.contains(&o))?,
                    i as i16 + 1,
                    adbin,
                    deps,
                    col.generated,
                ));
            }
        }
        // AddRelationNotNullConstraints: the table's own, counting the
        // inherited ones on the same column, then the inherited rest (one
        // per column, the first parent's name unless taken).
        let mut nn_names: Vec<String> = Vec::new();
        let reserved = &def.reserved_constraint_names;
        let mut notnulls = Vec::new();
        let mut old = def.inherited_not_nulls.clone();
        for (i, col) in def.columns.iter().enumerate().filter(|(_, c)| c.not_null) {
            let attnum = i as i16 + 1;
            let inh = old.iter().filter(|o| o.0 == attnum).count() as i16;
            old.retain(|o| o.0 != attnum);
            let conname = match &col.not_null_name {
                Some(n) if !nn_names.contains(n) => n.clone(),
                _ => self.choose_constraint_name(
                    relname,
                    &col.name,
                    "not_null",
                    def.namespace,
                    &[nn_names.as_slice(), reserved.as_slice()].concat(),
                ),
            };
            nn_names.push(conname.clone());
            let con_oid = self.new_oid(x, |o| self.constraint(o).is_some())?;
            notnulls.push((con_oid, attnum, conname, (true, inh)));
        }
        while let Some((attnum, name)) = old.first().cloned() {
            let inh = old.iter().filter(|o| o.0 == attnum).count() as i16;
            old.retain(|o| o.0 != attnum);
            let conname = if nn_names.contains(&name) {
                let col = &def.columns[attnum as usize - 1].name;
                self.choose_constraint_name(relname, col, "not_null", def.namespace, &nn_names)
            } else {
                name
            };
            nn_names.push(conname.clone());
            let con_oid = self.new_oid(x, |o| self.constraint(o).is_some())?;
            notnulls.push((con_oid, attnum, conname, (false, inh)));
        }
        let toast = if stored {
            self.toast_oids(x, backend, toast)?
        } else {
            None
        };
        let (toast_oid, toast_index) = toast.map_or((0, 0), |t| (t.0[0], t.0[1]));

        // pg_type: the row type, then its array type (TypeCreate).
        let common = |owner| -> Vals {
            vec![
                ("typnamespace", oid(def.namespace)),
                ("typowner", oid(owner)),
                ("typlen", int2(-1)),
                ("typbyval", boolean(false)),
                ("typispreferred", boolean(false)),
                ("typisdefined", boolean(true)),
                ("typdelim", ch(b',')),
                ("typmodin", oid(0)),
                ("typmodout", oid(0)),
                ("typalign", ch(b'd')),
                ("typstorage", ch(b'x')),
                ("typnotnull", boolean(false)),
                ("typbasetype", oid(0)),
                ("typtypmod", int4(-1)),
                ("typndims", int4(0)),
                ("typcollation", oid(0)),
                ("typdefaultbin", None),
                ("typdefault", None),
                ("typacl", None),
            ]
        };
        let rowtype = [
            ("oid", oid(type_oid)),
            ("typname", name(relname)),
            ("typtype", ch(b'c')),
            ("typcategory", ch(b'C')),
            ("typrelid", oid(relid)),
            ("typsubscript", oid(0)),
            ("typelem", oid(0)),
            ("typarray", oid(array_oid)),
            ("typinput", oid(self.proc_named("record_in"))),
            ("typoutput", oid(self.proc_named("record_out"))),
            ("typreceive", oid(self.proc_named("record_recv"))),
            ("typsend", oid(self.proc_named("record_send"))),
            ("typanalyze", oid(0)),
        ];
        rows.typ
            .push(w.insert_row(type_vals(&rowtype, &common(def.owner)))?);
        if composite {
            // TypeCreate: the type depends on its schema (the class on the type)
            w.depend(
                (PG_TYPE, type_oid, 0),
                (PG_NAMESPACE, def.namespace, 0),
                b'n',
            )?;
            w.depend((PG_CLASS, relid, 0), (PG_TYPE, type_oid, 0), b'i')?;
        } else {
            w.depend((PG_TYPE, type_oid, 0), (PG_CLASS, relid, 0), b'i')?;
        }
        let arraytype = [
            ("oid", oid(array_oid)),
            ("typname", name(&array_name)),
            ("typtype", ch(b'b')),
            ("typcategory", ch(b'A')),
            ("typrelid", oid(0)),
            (
                "typsubscript",
                oid(self.proc_named("array_subscript_handler")),
            ),
            ("typelem", oid(type_oid)),
            ("typarray", oid(0)),
            ("typinput", oid(self.proc_named("array_in"))),
            ("typoutput", oid(self.proc_named("array_out"))),
            ("typreceive", oid(self.proc_named("array_recv"))),
            ("typsend", oid(self.proc_named("array_send"))),
            ("typanalyze", oid(self.proc_named("array_typanalyze"))),
        ];
        rows.typ
            .push(w.insert_row(type_vals(&arraytype, &common(def.owner)))?);
        w.depend((PG_TYPE, array_oid, 0), (PG_TYPE, type_oid, 0), b'i')?;

        // pg_class
        let (relacl, new_acl) = if matches!(kind, b'r' | b'v' | b'm' | b'p' | b'f') {
            self.new_object_acl(AclKind::Table, b'r', def.owner, def.namespace)
        } else {
            (None, None)
        };
        rows.class.push(w.insert_row(with_col(
            class_vals(&ClassRow {
                oid: relid,
                filenode,
                name: relname,
                namespace: def.namespace,
                reltype: type_oid,
                owner: def.owner,
                am: def.am,
                pages: 0,
                tuples: -1.0,
                toastrelid: toast_oid,
                hasindex: false,
                kind,
                natts: atts.len() as i16,
                replident: if matches!(kind, b'r' | b'm' | b'p') {
                    b'd'
                } else {
                    b'n'
                },
                frozenxid: if stored { recent_xmin } else { 0 },
                minmxid: if stored { minmxid } else { 0 },
                persistence,
                options: text_array(&def.options),
                tablespace: def.tablespace,
            }),
            "relacl",
            relacl,
        ))?);
        self.record_new_acl(x, &mut rows, PG_CLASS, relid, def.owner, &new_acl)?;

        // pg_attribute: user columns (with the attribute version), then the
        // system columns.
        let attver = |v: u64| {
            (v != 0).then(|| {
                let o = Datum::from_bytes(format!("pg_attver={v}").into_bytes());
                make_array(25, 1, &[o], -1, b'i')
            })
        };
        for (i, (col, a)) in def.columns.iter().zip(&atts).enumerate() {
            let typcoll = self.typ(col.typid).map_or(0, |t| t.typcollation);
            let collation = col.collation.unwrap_or(typcoll);
            rows.attribute.push(w.insert_row(attribute_vals(
                relid,
                &AttRow {
                    name: &col.name,
                    num: i as i16 + 1,
                    typid: col.typid,
                    typmod: col.typmod,
                    ndims: col.ndims,
                    len: a.len,
                    byval: a.byval,
                    align: a.align,
                    storage: a.storage,
                    notnull: notnulls.iter().any(|n| n.1 == i as i16 + 1),
                    hasdef: col.default.is_some(),
                    generated: col.generated,
                    islocal: col.is_local,
                    inhcount: col.inhcount,
                    compression: col.compression,
                    collation,
                    options: attver(versions[i]),
                },
            ))?);
        }
        if matches!(kind, b'r' | b'm' | b'p' | b'f') {
            system_columns(&w, &mut rows, relid)?;
        }

        // pg_depend / pg_shdepend for the relation and its columns.
        // (a composite type's owner is recorded for its pg_type row)
        if !is_pinned(PG_AUTHID, def.owner) {
            let (class, obj) = if composite {
                (PG_TYPE, type_oid)
            } else {
                (PG_CLASS, relid)
            };
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(class)),
                    ("objid", oid(obj)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(PG_AUTHID)),
                    ("refobjid", oid(def.owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        if kind == b'p' {
            self.change_tablespace_dep(x, relid, def.tablespace)?;
        }
        for (i, col) in def.columns.iter().enumerate() {
            let att = (PG_CLASS, relid, i as i32 + 1);
            self.lock_column_type(x, col.typid)?;
            w.depend(att, (PG_TYPE, col.typid, 0), b'n')?;
            if let Some(coll) = col
                .collation
                .filter(|&c| c != DEFAULT_COLLATION_OID && c != 0)
            {
                const PG_COLLATION: Oid = 3456;
                w.depend(att, (PG_COLLATION, coll, 0), b'n')?;
            }
        }
        if !composite {
            w.depend((PG_CLASS, relid, 0), (PG_NAMESPACE, def.namespace, 0), b'n')?;
        }
        // heap.c: the access method (not for TOAST, whose table depends on it)
        if def.am != 0 {
            w.depend(
                (PG_CLASS, relid, 0),
                (crate::opcmds::PG_AM, def.am, 0),
                b'n',
            )?;
        }

        // pg_attrdef (StoreAttrDefault)
        for &(def_oid, attnum, adbin, deps, generated) in &attrdefs {
            rows.attrdef.push(w.insert_row(vec![
                ("oid", oid(def_oid)),
                ("adrelid", oid(relid)),
                ("adnum", int2(attnum)),
                ("adbin", text(adbin)),
            ])?);
            w.depend(
                (PG_ATTRDEF, def_oid, 0),
                (PG_CLASS, relid, attnum as i32),
                if generated != 0 { b'i' } else { b'a' },
            )?;
            // recordDependencyOnSingleRelExpr
            for &d in deps {
                w.depend((PG_ATTRDEF, def_oid, 0), d, b'n')?;
            }
        }

        // pg_constraint 'n' (StoreRelNotNull)
        for (con_oid, attnum, conname, inh) in &notnulls {
            rows.constraint.push(w.insert_row(not_null_vals(
                *con_oid,
                conname,
                def.namespace,
                relid,
                *attnum,
                *inh,
            ))?);
            w.depend(
                (PG_CONSTRAINT, *con_oid, 0),
                (PG_CLASS, relid, *attnum as i32),
                b'a',
            )?;
        }

        // StoreCatalogInheritance: a partition's dependency on its parent
        // is automatic (child_dependency_type).
        for (seq, &parent) in def.parents.iter().enumerate() {
            let deptype = match self.rel(parent) {
                Some(p) if p.relkind == b'p' => b'a',
                _ => b'n',
            };
            rows.inherits.push(w.insert_row(vec![
                ("inhrelid", oid(relid)),
                ("inhparent", oid(parent)),
                ("inhseqno", int4(seq as i32 + 1)),
                ("inhdetachpending", boolean(false)),
            ])?);
            w.depend((PG_CLASS, relid, 0), (PG_CLASS, parent, 0), deptype)?;
            self.set_has_subclass(x, &mut rows, parent)?;
        }

        if let Some((_, files)) = toast {
            let t = NewToast {
                oid: toast_oid,
                files,
                am: def.am,
                index: toast_index,
                namespace: self.toast_namespace_for(def.namespace),
                owner: def.owner,
                persistence,
                frozenxid: recent_xmin,
                minmxid,
                options: def.toast_options.clone(),
                tablespace: def.tablespace,
            };
            self.create_toast(&w, &mut rows, relid, &t, backend)?;
        }
        Ok((relid, rows))
    }

    /// Delete the visible rows of a catalog matching `pred` (which sees the
    /// first `ncols` columns); returns them.
    pub(crate) fn delete_where(
        &self,
        x: &Transaction,
        relid: Oid,
        ncols: usize,
        pred: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<Vec<Vec<Option<Datum>>>> {
        self.delete_where_via(x, relid, ncols, &[], pred)
    }

    /// [`Self::delete_where`] reading only the rows `probes` lead to, as
    /// stock's `systable_beginscan` with the catalog's index does: each
    /// probe is the leading index columns and the key values to look up;
    /// every row `pred` accepts must match some probe. With no probes, or
    /// no usable index on the columns, the whole catalog is scanned.
    pub(crate) fn delete_where_via(
        &self,
        x: &Transaction,
        relid: Oid,
        ncols: usize,
        probes: &[(&[i16], Vec<Vec<Oid>>)],
        pred: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<Vec<Vec<Option<Datum>>>> {
        let loc = self.write_locator(x, relid)?;
        let desc = self.tuple_desc(relid);
        let hits = self.select_via(x, loc, relid, ncols, probes, pred)?;
        let mut out = Vec::new();
        for (tid, vals) in hits {
            // simple_heap_delete
            x.count_catalog_write(relid, 2);
            if let Err(f) = heapam::delete_toasted(x, loc, tid, &desc)? {
                return Err(match f {
                    storage::TmFailure::SelfModified { .. } => {
                        error!(sqlstate::INTERNAL_ERROR, "tuple already updated by self")
                    }
                    _ => error!(sqlstate::INTERNAL_ERROR, "tuple concurrently updated"),
                });
            }
            out.push(vals);
        }
        Ok(out)
    }

    /// The visible rows `pred` accepts, with their tids: through the
    /// index as [`Self::delete_where_via`] says, else by a full scan.
    pub(crate) fn select_via(
        &self,
        x: &Transaction,
        loc: RelFileLocator,
        relid: Oid,
        ncols: usize,
        probes: &[(&[i16], Vec<Vec<Oid>>)],
        pred: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<Vec<(storage::Tid, Vec<Option<Datum>>)>> {
        self.select_via_snap(x, &x.snapshot(), loc, relid, ncols, probes, pred)
    }

    /// [`Self::select_via`] as of snapshot `snap`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn select_via_snap(
        &self,
        x: &Transaction,
        snap: &storage::xact::Snapshot,
        loc: RelFileLocator,
        relid: Oid,
        ncols: usize,
        probes: &[(&[i16], Vec<Vec<Oid>>)],
        pred: impl Fn(&[Option<Datum>]) -> bool,
    ) -> Result<Vec<(storage::Tid, Vec<Option<Datum>>)>> {
        let desc = self.tuple_desc(relid);
        let mut hits = Vec::new();
        let ixs: Option<Vec<Oid>> = (probes.iter())
            .map(|(cols, _)| self.index_on(relid, cols))
            .collect();
        match ixs.filter(|v| !v.is_empty()) {
            None => {
                for t in x.scan(loc, snap)? {
                    let t = t?;
                    let vals = t.deform(x.cluster(), self, &desc[..ncols])?;
                    if pred(&vals) {
                        hits.push((t.tid, vals));
                    }
                }
            }
            Some(ixs) => {
                let fetch = heapam::IndexFetch::new(x.cluster().clone(), loc);
                let mut seen = HashSet::new();
                for ((cols, keys), ix) in probes.iter().zip(ixs) {
                    let bt = self.btree(x.cluster(), ix)?;
                    for key in keys {
                        debug_assert_eq!(key.len(), cols.len());
                        for itid in index_tids(x.cluster(), &bt, key)? {
                            let Some(t) = x.fetch_hot(&fetch, itid, snap)? else {
                                continue;
                            };
                            if !seen.insert(t.tid) {
                                continue;
                            }
                            let vals = t.deform(x.cluster(), self, &desc[..ncols])?;
                            if pred(&vals) {
                                hits.push((t.tid, vals));
                            }
                        }
                    }
                }
            }
        }
        Ok(hits)
    }

    /// A valid, ready index of catalog `relid` leading with columns `cols`.
    pub(crate) fn index_on(&self, relid: Oid, cols: &[i16]) -> Option<Oid> {
        self.indexes_of(relid)
            .find(|i| {
                i.indisvalid
                    && i.indisready
                    && !self.rows.pending_reindex.contains(&i.indexrelid)
                    && i.indkey.starts_with(cols)
            })
            .map(|i| i.indexrelid)
    }

    /// The tables that would go with `roots` (dependency.c
    /// `findDependentObjects`, following only tables' normal dependencies
    /// on whole tables, such as inheritance children's): in deletion order
    /// (dependents first), each with the table it was reached from, `None`
    /// for the roots. Reversed, it is the order stock reports them in.
    pub fn find_dependent_tables(
        &self,
        x: &Transaction,
        roots: &[Oid],
    ) -> Result<Vec<(Oid, Option<Oid>)>> {
        let loc = self.locator(x.cluster(), PG_DEPEND)?;
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        // refobjid -> dependent tables
        let mut deps: std::collections::HashMap<Oid, Vec<Oid>> = Default::default();
        for t in x.scan(loc, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            let deptype = v[6].as_ref().map_or(0, |d| d.as_char());
            if g(0) == PG_CLASS
                && g(3) == PG_CLASS
                && deptype == b'n'
                && g(1) != g(4)
                && self
                    .rel(g(1))
                    .is_some_and(|r| matches!(r.relkind, b'r' | b'f'))
            {
                deps.entry(g(4)).or_default().push(g(1));
            }
            // A view's rule on what its query reads: the view depends on it.
            if g(0) == PG_REWRITE
                && g(3) == PG_CLASS
                && deptype == b'n'
                && let Some(r) = self.rows.rewrite.iter().find(|r| r.oid == g(1))
                && r.ev_class != g(4)
                && r.ev_type == b'1'
            {
                deps.entry(g(4)).or_default().push(r.ev_class);
            }
        }
        fn visit(
            deps: &std::collections::HashMap<Oid, Vec<Oid>>,
            rel: Oid,
            from: Option<Oid>,
            stack: &mut Vec<Oid>,
            out: &mut Vec<(Oid, Option<Oid>)>,
        ) {
            if stack.contains(&rel) || out.iter().any(|o| o.0 == rel) {
                return;
            }
            let mut kids = deps.get(&rel).cloned().unwrap_or_default();
            // object_address_comparator: OID descending.
            kids.sort_unstable_by(|a, b| b.cmp(a));
            kids.dedup();
            stack.push(rel);
            for k in kids {
                visit(deps, k, Some(rel), stack, out);
            }
            stack.pop();
            out.push((rel, from));
        }
        let mut out = Vec::new();
        // The roots are all marked first (performMultipleDeletions).
        let mut stack = Vec::new();
        for &r in roots {
            if !out.iter().any(|o: &(Oid, Option<Oid>)| o.0 == r) {
                visit(&deps, r, None, &mut stack, &mut out);
            }
        }
        for o in &mut out {
            if roots.contains(&o.0) {
                o.1 = None;
            }
        }
        Ok(out)
    }

    /// DROP TABLE (RESTRICT): delete the table, its row and array types,
    /// TOAST table and index, NOT NULL/CHECK constraints, defaults, indexes,
    /// and the pg_depend/pg_shdepend/pg_description/pg_statistic rows about
    /// them (dependency.c `performDeletion`); the files go at commit.
    /// Anything else depending on the table (views, foreign keys,
    /// triggers, ...) is an error. Returns the snapshot without those rows.
    pub fn drop_table(&self, x: &Transaction, relid: Oid) -> Result<CatalogSnapshot> {
        self.drop_table_with(x, relid, &[])
    }

    /// [`drop_table`](Self::drop_table) as one of the tables `also` that
    /// go in the same command: what they (their rules, constraints, ...)
    /// have on this one doesn't block it (views that use each other).
    pub fn drop_table_with(
        &self,
        x: &Transaction,
        relid: Oid,
        also: &[Oid],
    ) -> Result<CatalogSnapshot> {
        let rel = self.rel(relid).ok_or_else(|| crate::lookup_failed(relid))?;
        let relname = rel.relname.clone();
        if relid < FIRST_NORMAL_OBJECT_ID {
            // (the caller checked allow_system_table_mods) findDependentObjects:
            // the catalog is pinned
            let kind = match rel.relkind {
                b'v' => "view",
                b'm' => "materialized view",
                b'S' => "sequence",
                b'f' => "foreign table",
                _ => "table",
            };
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because it is required by the database system",
                format!("{kind} {relname}").as_str()
            ));
        }
        if !matches!(rel.relkind, b'r' | b'v' | b'm' | b'S' | b'p' | b'f') {
            // ponytail: no "Use DROP ... to remove" hint (DropErrorMsgWrongType's table).
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a table", &relname
            ));
        }
        // pg_depend rows referencing `obj` (pg_depend_reference_index):
        // (classid, objid, refclassid, refobjid, deptype)
        let depend_loc = self.locator(x.cluster(), PG_DEPEND)?;
        let refs = |obj: (Oid, Oid)| -> Result<Vec<_>> {
            let rows = self.select_via(
                x,
                depend_loc,
                PG_DEPEND,
                7,
                &[(&[4, 5], vec![vec![obj.0, obj.1]])],
                |v| {
                    let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
                    (g(3), g(4)) == obj
                },
            )?;
            Ok(rows
                .into_iter()
                .map(|(_, v)| {
                    let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
                    (
                        g(0),
                        g(1),
                        g(3),
                        g(4),
                        v[6].as_ref().map_or(0, |d| d.as_char()),
                    )
                })
                .collect())
        };
        // Objects to delete: the table and everything auto/internal on it.
        let mut doomed: Vec<(Oid, Oid)> = vec![(PG_CLASS, relid)];
        let mut deps = Vec::new();
        let mut i = 0;
        while i < doomed.len() {
            for d in refs(doomed[i])? {
                let (c, o, _, _, t) = d;
                if matches!(t, b'a' | b'i' | b'P' | b'S') && !doomed.contains(&(c, o)) {
                    doomed.push((c, o));
                }
                deps.push(d);
            }
            i += 1;
        }
        let owner_in_also = |c: Oid, o: Oid| -> bool {
            let r = match c {
                PG_CLASS => Some(o),
                2618 => self
                    .rows
                    .rewrite
                    .iter()
                    .find(|r| r.oid == o)
                    .map(|r| r.ev_class),
                PG_CONSTRAINT => self.constraint(o).map(|k| k.conrelid),
                PG_ATTRDEF => self
                    .rows
                    .attrdef
                    .iter()
                    .find(|a| a.oid == o)
                    .map(|a| a.adrelid),
                _ => None,
            };
            r.is_some_and(|r| also.contains(&r))
        };
        let blocked = deps.iter().any(|&(c, o, rc, ro, _)| {
            doomed.contains(&(rc, ro)) && !doomed.contains(&(c, o)) && !owner_in_also(c, o)
        });
        if blocked {
            // ponytail: no DETAIL listing the dependents (needs getObjectDescription).
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because other objects depend on it",
                Arg::Msg(Msg {
                    id: if rel.relkind == b'v' {
                        "view %s"
                    } else if rel.relkind == b'm' {
                        "materialized view %s"
                    } else {
                        "table %s"
                    },
                    args: vec![Arg::from(&relname)],
                })
            )
            .hint(
                "Use DROP ... CASCADE to drop the dependent objects too.",
                args![],
            ));
        }
        if let Some(&(c, _)) = doomed.iter().find(|d| {
            ![
                PG_CLASS,
                PG_TYPE,
                PG_CONSTRAINT,
                PG_ATTRDEF,
                PG_REWRITE,
                crate::PG_TRIGGER,
                crate::PG_POLICY,
                crate::PG_PUBLICATION_REL,
                crate::PG_STATISTIC_EXT,
            ]
            .contains(&d.0)
        }) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "DROP TABLE of a table with dependent objects in catalog %u is not supported yet",
                c
            ));
        }
        let ids = |class: Oid| -> HashSet<Oid, crate::FastHash> {
            doomed
                .iter()
                .filter(|d| d.0 == class)
                .map(|d| d.1)
                .collect()
        };
        let rules = ids(PG_REWRITE);
        let (rels, types, cons, defs) = (
            ids(PG_CLASS),
            ids(PG_TYPE),
            ids(PG_CONSTRAINT),
            ids(PG_ATTRDEF),
        );
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        // SSI: index_drop's TransferPredicateLocksToHeapRelation, then
        // heap_drop_with_catalog's CheckTableForSerializableConflictIn
        let c = x.cluster();
        for r in &rels {
            if let Some(i) = self.index(*r)
                && self.rel(*r).is_some_and(|c| c.relkind == b'i')
            {
                let heap = self.locator(c, i.indrelid)?;
                storage::predicate::transfer_to_heap(c, &self.locator(c, *r)?, &heap);
            }
        }
        for r in &rels {
            if self
                .rel(*r)
                .is_some_and(|c| matches!(c.relkind, b'r' | b'm' | b't'))
            {
                storage::predicate::check_table_conflict_in(x, &self.locator(c, *r)?)?;
            }
        }
        for r in &rels {
            if self
                .rel(*r)
                .is_some_and(|c| !matches!(c.relkind, b'v' | b'p' | b'I' | b'f'))
            {
                x.drop_storage(self.locator(x.cluster(), *r)?);
            }
        }
        self.delete_where_via(
            x,
            PG_CLASS,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_ATTRIBUTE,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_INDEX,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            crate::PG_SEQUENCE,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_STATISTIC,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where(x, crate::PG_FOREIGN_TABLE, 1, |v| rels.contains(&o(v, 0)))?;
        self.delete_where_via(
            x,
            PG_INHERITS,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_PARTITIONED_TABLE,
            1,
            &[(&[1], rels.iter().map(|&r| vec![r]).collect())],
            |v| rels.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_TYPE,
            1,
            &[(&[1], types.iter().map(|&r| vec![r]).collect())],
            |v| types.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_CONSTRAINT,
            1,
            &[(&[1], cons.iter().map(|&r| vec![r]).collect())],
            |v| cons.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_ATTRDEF,
            1,
            &[(&[1], defs.iter().map(|&r| vec![r]).collect())],
            |v| defs.contains(&o(v, 0)),
        )?;
        self.delete_where_via(
            x,
            PG_REWRITE,
            1,
            &[(&[1], rules.iter().map(|&r| vec![r]).collect())],
            |v| rules.contains(&o(v, 0)),
        )?;
        let trigs = ids(crate::PG_TRIGGER);
        self.delete_where(x, crate::PG_TRIGGER, 1, |v| trigs.contains(&o(v, 0)))?;
        let pols = ids(crate::PG_POLICY);
        self.delete_where(x, crate::PG_POLICY, 1, |v| pols.contains(&o(v, 0)))?;
        let stxs = ids(crate::PG_STATISTIC_EXT);
        self.delete_where(x, crate::PG_STATISTIC_EXT_DATA, 1, |v| {
            stxs.contains(&o(v, 0))
        })?;
        self.delete_where(x, crate::PG_STATISTIC_EXT, 1, |v| stxs.contains(&o(v, 0)))?;
        let prels = ids(crate::PG_PUBLICATION_REL);
        self.delete_where(x, crate::PG_PUBLICATION_REL, 1, |v| {
            prels.contains(&o(v, 0))
        })?;
        // (pg_depend_depender_index, pg_depend_reference_index,
        // pg_description_o_c_o_index, pg_shdepend_depender_index)
        let pairs = |swap: bool| -> Vec<Vec<Oid>> {
            let d = doomed.iter();
            d.map(|&(c, i)| if swap { vec![i, c] } else { vec![c, i] })
                .collect()
        };
        self.delete_where_via(
            x,
            PG_DEPEND,
            5,
            &[(&[1, 2], pairs(false)), (&[4, 5], pairs(false))],
            |v| doomed.contains(&(o(v, 0), o(v, 1))) || doomed.contains(&(o(v, 3), o(v, 4))),
        )?;
        self.delete_where_via(x, PG_DESCRIPTION, 2, &[(&[1, 2], pairs(true))], |v| {
            doomed.contains(&(o(v, 1), o(v, 0)))
        })?;
        self.delete_seclabels_of(x, &doomed)?;
        self.delete_init_privs(x, &doomed)?;
        let sh = (doomed.iter())
            .map(|&(c, i)| vec![self.db.oid, c, i])
            .collect();
        self.delete_where_via(x, PG_SHDEPEND, 3, &[(&[1, 2, 3], sh)], |v| {
            o(v, 0) == self.db.oid && doomed.contains(&(o(v, 1), o(v, 2)))
        })?;

        let mut rows = self.rows.clone();
        // heap_drop_with_catalog: a dropped default partition is no
        // longer its parent's.
        for p in &self.rows.partitioned_table {
            if p.partdefid != 0 && rels.contains(&p.partdefid) && !rels.contains(&p.partrelid) {
                self.set_default_partition(x, &mut rows, p.partrelid, 0)?;
            }
        }
        rows.partitioned_table
            .retain(|p| !rels.contains(&p.partrelid));
        rows.class.retain(|c| !rels.contains(&c.oid));
        rows.attribute.remove_rels(rels.iter().copied());
        rows.acls
            .retain(|k, _| !(matches!(k.0, PG_CLASS | PG_ATTRIBUTE) && rels.contains(&k.1)));
        rows.typ.retain(|t| !types.contains(&t.oid));
        rows.inherits.retain(|i| !rels.contains(&i.inhrelid));
        rows.foreign_table.retain(|f| !rels.contains(&f.ftrelid));
        rows.constraint.retain(|c| !cons.contains(&c.oid));
        rows.attrdef.retain(|d| !defs.contains(&d.oid));
        rows.rewrite.retain(|r| !rules.contains(&r.oid));
        rows.trigger.retain(|t| !trigs.contains(&t.oid));
        rows.policy.retain(|p| !pols.contains(&p.oid));
        rows.statistic_ext.retain(|p| !stxs.contains(&p.oid));
        rows.publication_rel.retain(|p| !prels.contains(&p.oid));
        rows.index.retain(|i| !rels.contains(&i.indexrelid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_names() {
        assert_eq!(
            make_object_name("a", "x", "not_null", "UTF8"),
            "a_x_not_null"
        );
        let long = "t".repeat(60);
        let n = make_object_name(&long, "col", "not_null", "UTF8");
        assert_eq!(n.len(), 63);
        assert!(n.ends_with("_col_not_null"));
        let n = make_object_name(&"é".repeat(40), "c", "not_null", "UTF8");
        assert!(n.len() <= 63 && n.ends_with("_c_not_null"));
    }

    #[test]
    fn toast_decision() {
        let a = |typid, len, storage| Attr {
            name: String::new(),
            typid,
            len,
            byval: len > 0,
            align: b'i',
            storage,
        };
        assert!(!needs_toast_table(&[a(23, 4, b'p')], &[-1], 6));
        assert!(needs_toast_table(&[a(25, -1, b'x')], &[-1], 6));
        // varchar(10) in UTF8: at most 44 bytes, no toast table.
        assert!(!needs_toast_table(&[a(1043, -1, b'x')], &[14], 6));
        assert!(needs_toast_table(&[a(1043, -1, b'x')], &[1004], 6));
    }
}
