//! The catalog side of sequences (src/backend/commands/sequence.c
//! `DefineSequence`, `AlterSequence`, `process_owned_by`; pg_sequence.h):
//! the pg_class/pg_attribute rows of a relkind `S` relation, its
//! `pg_sequence` row, and its one-tuple page (the `storage::sequence`
//! module).
//!
//! `pg_sequence` is read with a heap scan, not kept in the snapshot.
// ponytail: one scan of pg_sequence per nextval of a cache miss; keep the
// rows in `Rows` if a workload makes that visible.

use crate::ddl::{
    AttRow, ClassRow, PG_ATTRIBUTE, PG_CLASS, PG_DEPEND, PG_NAMESPACE, PG_SHDEPEND, Writer,
    attribute_vals, boolean, ch, class_vals, int4, oid, with_col,
};
use crate::tablecmds::swap_in;
use crate::{AclKind, CatalogSnapshot, PgAttribute};
use errors::{Result, error, sqlstate};
use storage::sequence::SeqData;
use storage::{Oid, RelFileLocator, Transaction};

pub const PG_SEQUENCE: Oid = 2224;

fn int8(v: i64) -> Option<types::Datum> {
    Some(types::Datum::from_i64(v))
}

/// `FormData_pg_sequence` less the OID.
#[derive(Clone, Debug, PartialEq)]
pub struct SeqForm {
    pub seqtypid: Oid,
    pub seqstart: i64,
    pub seqincrement: i64,
    pub seqmax: i64,
    pub seqmin: i64,
    pub seqcache: i64,
    pub seqcycle: bool,
}

/// A `pg_sequence` row with its tid and all its values.
type SeqRow = (storage::Tid, SeqForm, Vec<Option<types::Datum>>);

/// A sequence to make.
pub struct NewSequence {
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    /// `p`, `u` or `t`.
    pub persistence: u8,
    pub form: SeqForm,
    pub data: SeqData,
}

fn form_vals(relid: Oid, f: &SeqForm) -> crate::ddl::Vals {
    vec![
        ("seqrelid", oid(relid)),
        ("seqtypid", oid(f.seqtypid)),
        ("seqstart", int8(f.seqstart)),
        ("seqincrement", int8(f.seqincrement)),
        ("seqmax", int8(f.seqmax)),
        ("seqmin", int8(f.seqmin)),
        ("seqcache", int8(f.seqcache)),
        ("seqcycle", boolean(f.seqcycle)),
    ]
}

/// The columns of a `pg_depend` row `read_identity_seqs` needs.
struct DepRow {
    objid: Oid,
    refobjid: Oid,
    refobjsubid: i32,
    classes_and_type: (Oid, Oid, i32, u8),
}

impl crate::Row for DepRow {
    const RELID: Oid = PG_DEPEND;
    const COLUMNS: &'static [&'static str] = &[
        "classid",
        "objid",
        "objsubid",
        "refclassid",
        "refobjid",
        "refobjsubid",
        "deptype",
    ];
    fn from_values(v: &[Option<types::Datum>]) -> Result<Self, &'static str> {
        let o = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let n = |i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
        Ok(DepRow {
            objid: o(1),
            refobjid: o(4),
            refobjsubid: n(5),
            classes_and_type: (o(0), o(3), n(2), v[6].as_ref().map_or(0, |d| d.as_char())),
        })
    }
}

/// The identity sequences of the database `s` is for, from `pg_depend`.
pub(crate) fn read_identity_seqs(
    c: &storage::Cluster,
    s: &CatalogSnapshot,
) -> Result<Vec<(Oid, Oid, i16)>> {
    let desc = s.tuple_desc(PG_DEPEND);
    let deps: Vec<DepRow> = crate::read(c, s.locator(c, PG_DEPEND)?, &desc, "pg_depend")?;
    Ok(deps
        .into_iter()
        .filter(|d| d.classes_and_type == (PG_CLASS, PG_CLASS, 0, b'i') && d.refobjsubid > 0)
        .filter(|d| s.rel(d.objid).is_some_and(|r| r.relkind == b'S'))
        .map(|d| (d.objid, d.refobjid, d.refobjsubid as i16))
        .collect())
}

impl CatalogSnapshot {
    /// `getIdentitySequence`: the sequence of an identity column.
    pub fn identity_sequence(&self, relid: Oid, attnum: i16) -> Option<Oid> {
        // a partition's identity is the topmost partitioned table's
        let (mut relid, mut attnum) = (relid, attnum);
        if self.rel(relid).is_some_and(|r| r.relispartition) {
            let name = self.attribute(relid, attnum)?.attname.clone();
            while let Some(p) = self.partition_parent(relid) {
                relid = p;
            }
            attnum = self.attribute_by_name(relid, &name)?.attnum;
        }
        (self.rows.identity_seqs.iter())
            .find(|s| s.1 == relid && s.2 == attnum)
            .map(|s| s.0)
    }

    /// The `pg_sequence` row of `relid` (syscache `SEQRELID`) with its tid.
    fn sequence_row(&self, x: &Transaction, relid: Oid) -> Result<Option<SeqRow>> {
        let desc = self.tuple_desc(PG_SEQUENCE);
        let snap = x.snapshot();
        for t in x.scan(self.locator(x.cluster(), PG_SEQUENCE)?, &snap)? {
            let t = t?;
            let v = t.deform(x.cluster(), self, &desc)?;
            let i = |n: usize| v[n].as_ref().map_or(0, |d| d.as_i64());
            if v[0].as_ref().map(|d| d.as_oid()) == Some(relid) {
                let f = SeqForm {
                    seqtypid: v[1].as_ref().map_or(0, |d| d.as_oid()),
                    seqstart: i(2),
                    seqincrement: i(3),
                    seqmax: i(4),
                    seqmin: i(5),
                    seqcache: i(6),
                    seqcycle: v[7].as_ref().is_some_and(|d| d.as_bool()),
                };
                return Ok(Some((t.tid, f, v)));
            }
        }
        Ok(None)
    }

    /// The `pg_sequence` row of a sequence, `None` if there is none.
    pub fn sequence_form(&self, x: &Transaction, relid: Oid) -> Result<Option<SeqForm>> {
        Ok(self.sequence_row(x, relid)?.map(|r| r.1))
    }

    /// `DefineSequence`'s `DefineRelation` (relkind `S`: no row type, no
    /// TOAST, system columns, NOT NULL but no constraint rows) with the
    /// page filled and the `pg_sequence` row. Returns the new OID.
    pub fn create_sequence(
        &self,
        x: &Transaction,
        def: &NewSequence,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let relname = def.name.as_str();
        if self.rel_by_name(relname, def.namespace).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_TABLE,
                "relation \"%s\" already exists", relname
            ));
        }
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        x.xid()?;
        let backend = (def.persistence == b't')
            .then(|| self.temp_backend(def.namespace))
            .flatten();
        let (relid, filenode) = self.heap_oids(x, backend, true)?;
        let loc = RelFileLocator {
            spc: self.db.tablespace,
            db: self.db.oid,
            rel: filenode,
            backend,
        };
        self.create_rel_storage(x, loc, def.persistence)?;
        storage::sequence::fill(x, loc, def.persistence == b'u', def.data)?;

        let (relacl, new_acl) =
            self.new_object_acl(AclKind::Sequence, b'S', def.owner, def.namespace);
        rows.class.push(w.insert_row(with_col(
            class_vals(&ClassRow {
                oid: relid,
                filenode,
                name: relname,
                namespace: def.namespace,
                reltype: 0,
                owner: def.owner,
                am: 0,
                pages: 1,
                tuples: 1.0,
                toastrelid: 0,
                hasindex: false,
                kind: b'S',
                natts: 3,
                replident: b'n',
                frozenxid: 0,
                minmxid: 0,
                persistence: def.persistence,
                options: None,
                tablespace: 0,
            }),
            "relacl",
            relacl,
        ))?);
        self.record_new_acl(x, &mut rows, 1259, relid, def.owner, &new_acl)?;
        let cols = [
            ("last_value", 20, 8, true, b'd'),
            ("log_cnt", 20, 8, true, b'd'),
            ("is_called", 16, 1, true, b'c'),
        ];
        for (i, (n, typid, len, byval, align)) in cols.into_iter().enumerate() {
            rows.attribute.push(w.insert_row(attribute_vals(
                relid,
                &AttRow {
                    name: n,
                    num: i as i16 + 1,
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
        crate::ddl::system_columns(&w, &mut rows, relid)?;
        if !crate::ddl::is_pinned(crate::ddl::PG_AUTHID, def.owner) {
            w.insert(
                PG_SHDEPEND,
                vec![
                    ("dbid", oid(self.db.oid)),
                    ("classid", oid(PG_CLASS)),
                    ("objid", oid(relid)),
                    ("objsubid", int4(0)),
                    ("refclassid", oid(crate::ddl::PG_AUTHID)),
                    ("refobjid", oid(def.owner)),
                    ("deptype", ch(b'o')),
                ],
            )?;
        }
        // (the columns' types are all pinned)
        w.depend((PG_CLASS, relid, 0), (PG_NAMESPACE, def.namespace, 0), b'n')?;
        w.insert(PG_SEQUENCE, form_vals(relid, &def.form))?;
        Ok((relid, CatalogSnapshot::new(self.db, rows)))
    }

    /// `AlterSequence`'s catalog changes: the `pg_sequence` row becomes
    /// `form`; with `rewrite`, the sequence gets a new file holding that
    /// state (`RelationSetNewRelfilenumber` + `fill_seq_with_data`).
    pub fn alter_sequence(
        &self,
        x: &Transaction,
        relid: Oid,
        form: &SeqForm,
        rewrite: Option<SeqData>,
    ) -> Result<CatalogSnapshot> {
        let (tid, _, _) = self.sequence_row(x, relid)?.ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for sequence %u", relid
            )
        })?;
        let mut rows = self.rows.clone();
        let mut snap = None;
        if let Some(d) = rewrite {
            x.xid()?;
            let new = self.set_new_relfilenode(x, &mut rows, relid)?;
            // a sequence has one block, relpages 1 and reltuples 1
            x.command_counter_increment()?;
            self.update_class(x, &mut rows, relid, |_, e| {
                e.set("relpages", int4(1));
                e.set("reltuples", Some(types::Datum::from_f32(1.0)));
                e.set("relfrozenxid", oid(0));
                e.set("relminmxid", oid(0));
            })?;
            let unlogged = self.rel_row(relid)?.relpersistence == b'u';
            storage::sequence::fill(x, new.new, unlogged, d)?;
            snap = Some(CatalogSnapshot::new(self.db, rows));
        }
        let desc = self.tuple_desc(PG_SEQUENCE);
        let vals: Vec<_> = form_vals(relid, form).into_iter().map(|v| v.1).collect();
        self.tuple_update(
            x,
            PG_SEQUENCE,
            self.write_locator(x, PG_SEQUENCE)?,
            tid,
            &desc,
            &vals,
        )?
        .map_err(|_| error!(sqlstate::INTERNAL_ERROR, "tuple concurrently updated"))?;
        Ok(snap.unwrap_or_else(|| CatalogSnapshot::new(self.db, self.rows.clone())))
    }

    /// `SequenceChangePersistence`: the sequence's state in new files of
    /// the new persistence (`p` or `u`).
    pub fn set_sequence_persistence(
        &self,
        x: &Transaction,
        relid: Oid,
        persistence: u8,
    ) -> Result<CatalogSnapshot> {
        let c = x.cluster();
        let old = self.locator(c, relid)?;
        let data = storage::sequence::read(c, old)?;
        x.xid()?;
        let mut rows = self.rows.clone();
        let new_rel = self.new_relfilenode(x, old.backend)?;
        let new = RelFileLocator {
            rel: new_rel,
            ..old
        };
        self.create_rel_storage(x, new, persistence)?;
        storage::sequence::fill(x, new, persistence == b'u', data)?;
        x.drop_storage(old);
        self.update_class(x, &mut rows, relid, |_, e| {
            e.set("relfilenode", oid(new_rel));
            e.set("relpersistence", ch(persistence));
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `sequenceIsOwned`: the table and column a sequence is owned by
    /// through a dependency of type `deptype` (`a` or `i`).
    pub fn sequence_is_owned(
        &self,
        x: &Transaction,
        seq: Oid,
        deptype: u8,
    ) -> Result<Option<(Oid, i32)>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            if g(0) == PG_CLASS
                && g(1) == seq
                && g(3) == PG_CLASS
                && v[6].as_ref().map(|d| d.as_char()) == Some(deptype)
                && v[2].as_ref().map_or(0, |d| d.as_i32()) == 0
            {
                return Ok(Some((g(4), v[5].as_ref().map_or(0, |d| d.as_i32()))));
            }
        }
        Ok(None)
    }

    /// `process_owned_by`'s dependency change: forget the sequence's
    /// ownership dependencies of type `deptype`, then record `owner`
    /// (table, column) if given.
    pub fn set_sequence_owner(
        &self,
        x: &Transaction,
        seq: Oid,
        owner: Option<(Oid, i16)>,
        deptype: u8,
    ) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_CLASS
                && o(v, 1) == seq
                && o(v, 3) == PG_CLASS
                && v[6].as_ref().map(|d| d.as_char()) == Some(deptype)
        })?;
        let mut rows = self.rows.clone();
        if deptype == b'i' {
            rows.identity_seqs.retain(|s| s.0 != seq);
        }
        if let Some((table, attnum)) = owner {
            Writer { snap: self, x }.depend(
                (PG_CLASS, seq, 0),
                (PG_CLASS, table, attnum as i32),
                deptype,
            )?;
            if deptype == b'i' {
                rows.identity_seqs.push((seq, table, attnum));
            }
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `pg_attribute.attidentity` of a column.
    pub fn set_attidentity(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i16,
        ident: u8,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgAttribute>(
            x,
            |a| a.attrelid == relid && a.attnum == attnum,
            |_, e| e.set("attidentity", ch(ident)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.attribute, new, |a| (a.attrelid, a.attnum));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `getIdentitySequence` / `getOwnedSequences` for one column: the
    /// sequences owned by `relid.attnum`, with their dependency type.
    pub fn owned_sequences(
        &self,
        x: &Transaction,
        relid: Oid,
        attnum: i32,
    ) -> Result<Vec<(Oid, u8)>> {
        let desc = self.tuple_desc(PG_DEPEND);
        let snap = x.snapshot();
        let mut out = Vec::new();
        for t in x.scan(self.locator(x.cluster(), PG_DEPEND)?, &snap)? {
            let v = t?.deform(x.cluster(), self, &desc)?;
            let g = |i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            let s = |i: usize| v[i].as_ref().map_or(0, |d| d.as_i32());
            let ty = v[6].as_ref().map_or(0, |d| d.as_char());
            if g(0) == PG_CLASS
                && s(2) == 0
                && g(3) == PG_CLASS
                && g(4) == relid
                && (attnum == 0 || s(5) == attnum)
                && matches!(ty, b'a' | b'i')
                && self.rel(g(1)).is_some_and(|r| r.relkind == b'S')
            {
                out.push((g(1), ty));
            }
        }
        Ok(out)
    }
}

#[allow(unused)]
const _: Oid = PG_ATTRIBUTE;
