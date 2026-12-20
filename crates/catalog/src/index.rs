//! Index catalog rows (src/backend/catalog/index.c `index_create`,
//! `ConstructTupleDescriptor`, `UpdateIndexRelation`, `index_update_stats`,
//! `index_drop`; nbtutils.c `_bt_allequalimage`) and the btree
//! descriptor the storage crate works with ([`storage::nbtree::BtIndex`]).
//!
//! The query crate resolves the columns, opclasses and expressions and
//! builds the index; these write the rows. Differences from stock: the
//! pg_class stats updates are MVCC updates, not in-place ones (so an
//! aborted CREATE INDEX leaves `relhasindex` as it was).

use crate::ddl::*;
use crate::rows::make_array;
use crate::{CatalogSnapshot, PgIndex};
use errors::{Result, error, sqlstate};
use storage::nbtree::{BtIndex, KeyCol};
use storage::{Oid, RelFileLocator, Transaction};
use types::Datum;

pub(crate) const PG_OPCLASS: Oid = 2616;

/// `INDOPTION_DESC`, `INDOPTION_NULLS_FIRST`.
pub const INDOPTION_DESC: i16 = 1;
pub const INDOPTION_NULLS_FIRST: i16 = 2;

/// One column of a new index, resolved (`ConstructTupleDescriptor`'s
/// inputs): its pg_attribute fields and pg_index entries.
#[derive(Clone, Debug, PartialEq)]
pub struct IndexColumn {
    /// The heap column, or 0 for an expression.
    pub attnum: i16,
    pub name: String,
    pub typid: Oid,
    pub typmod: i32,
    pub ndims: i16,
    pub len: i16,
    pub byval: bool,
    pub align: u8,
    pub storage: u8,
    /// Key columns: the collation (0 if the type has none); INCLUDE: 0.
    pub collation: Oid,
    /// Key columns: the operator class; INCLUDE: 0.
    pub opclass: Oid,
    /// `indoption` bits (key columns).
    pub option: i16,
    /// Operator class options (`attoptions`, `name=value`).
    pub attoptions: Vec<String>,
}

/// CREATE INDEX, resolved by the analyzer.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateIndex {
    pub name: String,
    pub heap: Oid,
    /// The access method (`relam`).
    pub am: Oid,
    pub columns: Vec<IndexColumn>,
    pub nkeyatts: usize,
    pub unique: bool,
    pub nulls_not_distinct: bool,
    /// `indexprs`: `nodeToString` of the expression list.
    pub exprs: Option<String>,
    /// `indpred`: `nodeToString` of the predicate (implicit-AND made explicit).
    pub pred: Option<String>,
    /// What the expressions and the predicate use (`(classid, objid,
    /// objsubid)`, the heap's columns included), each list sorted.
    pub expr_deps: Vec<(Oid, Oid, i32)>,
    pub pred_deps: Vec<(Oid, Oid, i32)>,
    pub options: Vec<String>,
    pub tablespace: Oid,
    /// A PRIMARY KEY or UNIQUE constraint this index implements.
    pub constraint: Option<crate::IndexConstraint>,
    /// On a partitioned table: a partitioned index (relkind `I`, no
    /// storage).
    pub partitioned: bool,
    /// An index partition: the parent index and its constraint, if any
    /// (`parentIndexRelid`, `parentConstraintId`).
    pub parent: Option<(Oid, Option<Oid>)>,
    /// CREATE INDEX CONCURRENTLY: not ready for inserts nor valid yet
    /// (`INDEX_CREATE_CONCURRENT`).
    pub concurrent: bool,
}

/// `object_address_comparator` order: OID descending, then class, then
/// sub-id.
pub(crate) fn sort_deps(v: &mut Vec<(Oid, Oid, i32)>) {
    v.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then(a.0.cmp(&b.0))
            .then((a.2 as u32).cmp(&(b.2 as u32)))
    });
    v.dedup();
}

impl CatalogSnapshot {
    /// `index_create` (no constraint): the pg_class, pg_attribute,
    /// pg_index and pg_depend rows and an empty file. The caller builds
    /// the index and then calls [`CatalogSnapshot::index_update_stats`].
    pub fn create_index(
        &self,
        x: &Transaction,
        def: &CreateIndex,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let (ioid, snap) = self.create_index_rows(x, def)?;
        let Some(c) = def.constraint.as_ref().filter(|c| c.deferrable) else {
            return Ok((ioid, snap));
        };
        x.command_counter_increment()?;
        Ok((ioid, snap.unique_recheck_trigger(x, ioid, c)?))
    }

    /// index.c `index_constraint_create`'s deferred uniqueness checking
    /// trigger of a DEFERRABLE constraint on index `index`.
    pub(crate) fn unique_recheck_trigger(
        &self,
        x: &Transaction,
        index: Oid,
        c: &crate::IndexConstraint,
    ) -> Result<CatalogSnapshot> {
        let relid = self.index(index).map_or(0, |i| i.indrelid);
        let con = (self.constraints_of(relid))
            .find(|k| k.conindid == index && matches!(k.contype, b'p' | b'u' | b'x'))
            .map_or(0, |k| k.oid);
        let t = crate::NewTrigger {
            relid,
            name: if c.primary {
                "PK_ConstraintTrigger"
            } else {
                "Unique_ConstraintTrigger"
            }
            .into(),
            funcoid: self.proc_named("unique_key_recheck"),
            // TRIGGER_TYPE_ROW | INSERT | UPDATE
            tgtype: 1 | 4 | 16,
            deferrable: true,
            initdeferred: c.initdeferred,
            internal_for: con,
            constrindid: index,
            ..Default::default()
        };
        Ok(self.create_trigger(x, &t)?.1)
    }

    fn create_index_rows(
        &self,
        x: &Transaction,
        def: &CreateIndex,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let heap = self.rel_row(def.heap)?.clone();
        let backend = if def.partitioned {
            (heap.relpersistence == b't')
                .then(|| self.temp_backend(heap.relnamespace))
                .flatten()
        } else {
            self.locator(x.cluster(), def.heap)?.backend
        };
        let (ioid, filenode) = self.index_oids(x, backend, !def.partitioned)?;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        rows.class.push(w.insert_row(class_vals(&ClassRow {
            oid: ioid,
            filenode,
            name: &def.name,
            namespace: heap.relnamespace,
            reltype: 0,
            owner: heap.relowner,
            am: def.am,
            pages: 0,
            tuples: 0.0,
            toastrelid: 0,
            hasindex: false,
            kind: if def.partitioned { b'I' } else { b'i' },
            natts: def.columns.len() as i16,
            replident: b'n',
            frozenxid: 0,
            minmxid: 0,
            persistence: heap.relpersistence,
            options: text_array(&def.options),
            tablespace: def.tablespace,
        }))?);
        if def.partitioned {
            self.change_tablespace_dep(x, ioid, def.tablespace)?;
        }
        for (i, c) in def.columns.iter().enumerate() {
            rows.attribute.push(w.insert_row(attribute_vals(
                ioid,
                &AttRow {
                    name: &c.name,
                    num: i as i16 + 1,
                    typid: c.typid,
                    typmod: c.typmod,
                    ndims: c.ndims,
                    len: c.len,
                    byval: c.byval,
                    align: c.align,
                    storage: c.storage,
                    notnull: false,
                    hasdef: false,
                    generated: 0,
                    collation: c.collation,
                    options: if c.attoptions.is_empty() {
                        None
                    } else {
                        text_array(&c.attoptions)
                    },
                    islocal: true,
                    inhcount: 0,
                    compression: 0,
                },
            ))?);
        }
        let keys = &def.columns[..def.nkeyatts];
        let int2v = |v: Vec<i16>| {
            let d: Vec<Datum> = v.into_iter().map(Datum::from_i16).collect();
            Some(make_array(21, 0, &d, 2, b's'))
        };
        let oidv = |v: Vec<Oid>| {
            let d: Vec<Datum> = v.into_iter().map(Datum::from_oid).collect();
            Some(make_array(26, 0, &d, 4, b'i'))
        };
        rows.index.push(w.insert_row::<PgIndex>(vec![
            ("indexrelid", oid(ioid)),
            ("indrelid", oid(def.heap)),
            ("indnatts", int2(def.columns.len() as i16)),
            ("indnkeyatts", int2(def.nkeyatts as i16)),
            ("indisunique", boolean(def.unique)),
            ("indnullsnotdistinct", boolean(def.nulls_not_distinct)),
            (
                "indisprimary",
                boolean(def.constraint.as_ref().is_some_and(|c| c.primary)),
            ),
            (
                "indisexclusion",
                boolean(def.constraint.as_ref().is_some_and(|c| c.exclop.is_some())),
            ),
            (
                "indimmediate",
                boolean(def.constraint.as_ref().is_none_or(|c| !c.deferrable)),
            ),
            ("indisclustered", boolean(false)),
            ("indisvalid", boolean(!def.concurrent)),
            ("indcheckxmin", boolean(false)),
            ("indisready", boolean(!def.concurrent)),
            ("indislive", boolean(true)),
            ("indisreplident", boolean(false)),
            (
                "indkey",
                int2v(def.columns.iter().map(|c| c.attnum).collect()),
            ),
            (
                "indcollation",
                oidv(keys.iter().map(|c| c.collation).collect()),
            ),
            ("indclass", oidv(keys.iter().map(|c| c.opclass).collect())),
            ("indoption", int2v(keys.iter().map(|c| c.option).collect())),
            ("indexprs", def.exprs.as_deref().and_then(text)),
            ("indpred", def.pred.as_deref().and_then(text)),
        ])?);
        // Dependencies, in index_create's order.
        let me = (PG_CLASS, ioid, 0);
        if let Some(c) = &def.constraint {
            // index_constraint_create: the constraint depends on the
            // columns, the index on the constraint.
            // CreateConstraintEntry: ConstraintNameIsUsed
            if self
                .constraints_of(def.heap)
                .any(|k| k.contypid == 0 && k.conname == c.name)
            {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "constraint \"%s\" for relation \"%s\" already exists", &c.name, &heap.relname
                ));
            }
            let con = self.new_oid(x, |o| self.constraint(o).is_some())?;
            let keys: Vec<i16> = def.columns[..def.nkeyatts]
                .iter()
                .map(|c| c.attnum)
                .collect();
            let parent_con = def.parent.and_then(|p| p.1);
            let mut vals = crate::constraint::constraint_vals(
                con,
                &c.name,
                heap.relnamespace,
                if c.primary {
                    b'p'
                } else if def.unique {
                    b'u'
                } else {
                    b'x'
                },
                (c.deferrable, c.initdeferred),
                (true, true),
                def.heap,
                ioid,
                match parent_con {
                    Some(_) => (false, 1, false),
                    None => (true, 0, true),
                },
                &keys,
                None,
            );
            if let Some(pc) = parent_con {
                for v in vals.iter_mut().filter(|v| v.0 == "conparentid") {
                    v.1 = oid(pc);
                }
            }
            for v in vals.iter_mut() {
                match v.0 {
                    "conperiod" => v.1 = boolean(c.period),
                    "conexclop" => {
                        v.1 = c.exclop.as_ref().map(|ops| {
                            let d: Vec<Datum> = ops.iter().map(|&o| Datum::from_oid(o)).collect();
                            make_array(26, 1, &d, 4, b'i')
                        })
                    }
                    _ => {}
                }
            }
            rows.constraint.push(w.insert_row(vals)?);
            let cme = (PG_CONSTRAINT, con, 0);
            for col in &def.columns {
                w.depend(cme, (PG_CLASS, def.heap, col.attnum as i32), b'a')?;
            }
            w.depend(me, cme, b'i')?;
            if let Some(pc) = parent_con {
                w.depend(cme, (PG_CONSTRAINT, pc, 0), b'P')?;
                w.depend(cme, (PG_CLASS, def.heap, 0), b'S')?;
            }
        } else {
            let mut cols: Vec<(Oid, Oid, i32)> = (def.columns.iter())
                .filter(|c| c.attnum != 0)
                .map(|c| (PG_CLASS, def.heap, c.attnum as i32))
                .collect();
            if cols.is_empty() {
                cols.push((PG_CLASS, def.heap, 0));
            }
            sort_deps(&mut cols);
            for d in cols {
                w.depend(me, d, b'a')?;
            }
        }
        if let Some((pidx, _)) = def.parent {
            w.depend(me, (PG_CLASS, pidx, 0), b'P')?;
            w.depend(me, (PG_CLASS, def.heap, 0), b'S')?;
        }
        let mut normal: Vec<(Oid, Oid, i32)> = (keys.iter())
            .filter(|c| c.collation != 0 && c.collation != DEFAULT_COLLATION_OID)
            .map(|c| (PG_COLLATION, c.collation, 0))
            .chain(keys.iter().map(|c| (PG_OPCLASS, c.opclass, 0)))
            .collect();
        sort_deps(&mut normal);
        for d in normal {
            w.depend(me, d, b'n')?;
        }
        for deps in [&def.expr_deps, &def.pred_deps] {
            // recordDependencyOnSingleRelExpr: the table's columns (auto)
            // first, then the rest (normal).
            let (mut own, mut other): (Vec<_>, Vec<_>) = deps
                .iter()
                .partition(|d| d.0 == PG_CLASS && d.1 == def.heap);
            sort_deps(&mut own);
            sort_deps(&mut other);
            for d in own {
                w.depend(me, d, b'a')?;
            }
            for d in other {
                w.depend(me, d, b'n')?;
            }
        }
        if let Some((pidx, _)) = def.parent {
            // index_create: StoreSingleInheritance, relispartition.
            rows.inherits.push(w.insert_row(vec![
                ("inhrelid", oid(ioid)),
                ("inhparent", oid(pidx)),
                ("inhseqno", int4(1)),
                ("inhdetachpending", boolean(false)),
            ])?);
            self.set_has_subclass(x, &mut rows, pidx)?;
            x.command_counter_increment()?;
            let snap = CatalogSnapshot::new(self.db, rows);
            rows = snap.rows.clone();
            snap.update_class(x, &mut rows, ioid, |_, e| {
                e.set("relispartition", boolean(true))
            })?;
        }
        if def.partitioned {
            return Ok((ioid, CatalogSnapshot::new(self.db, rows)));
        }
        let loc = RelFileLocator {
            spc: if def.tablespace == 0 {
                self.db.tablespace
            } else {
                def.tablespace
            },
            db: self.db.oid,
            rel: filenode,
            backend,
        };
        x.create_storage(loc)?;
        if heap.relpersistence == b'u' {
            x.create_init_fork(loc)?;
        }
        let snap = CatalogSnapshot::new(self.db, rows);
        // ambuildempty
        let am = snap.am_kind(def.am);
        if heap.relpersistence == b'u' && am == storage::gist::GIST_AM_OID {
            storage::gist::build::build_empty(x.cluster(), loc, storage::Fork::Init)?;
        } else if heap.relpersistence == b'u' && am == storage::hash::HASH_AM_OID {
            let ix = snap.hash_index(ioid, loc);
            storage::hash::insert::build_empty(x, &ix, storage::Fork::Init)?;
        } else if heap.relpersistence == b'u' && am == storage::spgist::SPGIST_AM_OID {
            storage::spgist::insert::build_empty(x.cluster(), loc, storage::Fork::Init)?;
        } else if heap.relpersistence == b'u' && am == storage::brin::BRIN_AM_OID {
            let ppr = snap.brin_pages_per_range(ioid);
            storage::brin::build_empty(x.cluster(), loc, storage::Fork::Init, ppr)?;
        } else if am == crate::EXT_AM_KIND {
            // an extension's ambuildempty: the server's index build does it
        } else if heap.relpersistence == b'u' && am == storage::gin::GIN_AM_OID {
            storage::gin::build::build_empty(x.cluster(), loc, storage::Fork::Init)?;
        } else if heap.relpersistence == b'u' {
            let all = snap.index_allequalimage(ioid);
            storage::heapam::init_block(x.cluster(), loc, storage::Fork::Init, |p| {
                btree_metapage(p, all)
            })?;
        }
        Ok((ioid, snap))
    }

    /// `index_update_stats`: `relhasindex` and, if `reltuples` is known,
    /// `relpages`/`reltuples` (and the visibility map counts of a table).
    pub fn index_update_stats(
        &self,
        x: &Transaction,
        relid: Oid,
        hasindex: bool,
        reltuples: f64,
        autovacuum: bool,
    ) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?.clone();
        let mut reltuples = reltuples;
        if reltuples == 0.0 && rel.reltuples < 0.0 {
            reltuples = -1.0;
        }
        let mut update_stats = reltuples >= 0.0;
        if rel.relkind != b'i' && !autovacuum {
            update_stats = false;
        }
        let off = |v: &str| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "false" | "off" | "no" | "0" | "f" | "n"
            )
        };
        if rel.relkind != b'i'
            && (rel.reloptions.iter().flatten())
                .any(|o| o.strip_prefix("autovacuum_enabled=").is_some_and(off))
        {
            update_stats = false;
        }
        let c = x.cluster();
        let (pages, allvisible, allfrozen) = if update_stats {
            let loc = self.locator(c, relid)?;
            let n = c.nblocks(loc)? as i32;
            let (v, f) = if rel.relkind == b'i' {
                (0, 0)
            } else {
                match storage::heapam::visibilitymap_count(c, loc)? {
                    // ponytail: no visibility map yet (P2-9); keep what
                    // VACUUM counted, as stock's map would still say.
                    (0, 0) => (
                        rel.relallvisible.clamp(0, n) as u32,
                        rel.relallfrozen.clamp(0, n) as u32,
                    ),
                    vf => vf,
                }
            };
            (n, v as i32, f as i32)
        } else {
            (0, 0, 0)
        };
        let dirty = rel.relhasindex != hasindex
            || (update_stats
                && (rel.relpages != pages
                    || rel.reltuples != reltuples as f32
                    || rel.relallvisible != allvisible
                    || rel.relallfrozen != allfrozen));
        let mut rows = self.rows.clone();
        if dirty {
            self.update_class_inplace(x, &mut rows, relid, |_, e| {
                e.set("relhasindex", boolean(hasindex));
                if update_stats {
                    e.set("relpages", int4(pages));
                    e.set("reltuples", Some(Datum::from_f32(reltuples as f32)));
                    e.set("relallvisible", int4(allvisible));
                    e.set("relallfrozen", int4(allfrozen));
                }
            })?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `pg_index.indisvalid` (a partitioned index made with ONLY is
    /// invalid until every partition has its index).
    pub fn set_index_valid(
        &self,
        x: &Transaction,
        index: Oid,
        valid: bool,
    ) -> Result<CatalogSnapshot> {
        self.set_index_flag(x, index, "indisvalid", valid)
    }

    /// `index_set_state_flags(INDEX_CREATE_SET_READY)`: writers insert
    /// into index `index` from now on.
    pub fn set_index_ready(&self, x: &Transaction, index: Oid) -> Result<CatalogSnapshot> {
        self.set_index_flag(x, index, "indisready", true)
    }

    fn set_index_flag(
        &self,
        x: &Transaction,
        index: Oid,
        flag: &str,
        on: bool,
    ) -> Result<CatalogSnapshot> {
        self.set_index_flags(x, index, &[(flag, on)])
    }

    /// `pg_index` boolean flags of index `index`, in one update
    /// (`index_set_state_flags`: `INDEX_DROP_CLEAR_VALID` is indisvalid,
    /// indisclustered, indisreplident false; `INDEX_DROP_SET_DEAD`
    /// indisready, indislive false).
    pub fn set_index_flags(
        &self,
        x: &Transaction,
        index: Oid,
        flags: &[(&str, bool)],
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgIndex>(
            x,
            |i| i.indexrelid == index,
            |_, e| {
                for &(f, on) in flags {
                    e.set(f, boolean(on));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        rows.index.swap_in(new);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `index_concurrently_set_dead`'s catalog part: the index's predicate
    /// locks move to its table, and writers stop touching it
    /// (`INDEX_DROP_SET_DEAD`).
    // matches src/backend/catalog/index.c index_concurrently_set_dead
    pub fn index_set_dead(&self, x: &Transaction, index: Oid) -> Result<CatalogSnapshot> {
        let c = x.cluster();
        if let Some(i) = self.index(index) {
            let (loc, heap) = (self.locator(c, index)?, self.locator(c, i.indrelid)?);
            storage::predicate::transfer_to_heap(c, &loc, &heap);
        }
        self.set_index_flags(x, index, &[("indisready", false), ("indislive", false)])
    }

    /// `index_concurrently_swap` (REINDEX CONCURRENTLY): index `new` takes
    /// the place of `old` (its name, partition flag, constraint flags,
    /// constraints, triggers, comment, parent index, dependencies and
    /// statistics) and becomes valid; `old`, named `old_name`, gets `new`'s
    /// and becomes invalid.
    // matches src/backend/catalog/index.c index_concurrently_swap
    pub fn index_concurrently_swap(
        &self,
        x: &Transaction,
        new: Oid,
        old: Oid,
        old_name: &str,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let (oc, nc) = (self.rel_row(old)?.clone(), self.rel_row(new)?.clone());
        self.update_class(x, &mut rows, old, |_, e| {
            e.set("relname", name(old_name));
            e.set("relispartition", boolean(nc.relispartition));
        })?;
        self.update_class(x, &mut rows, new, |_, e| {
            e.set("relname", name(&oc.relname));
            e.set("relispartition", boolean(oc.relispartition));
        })?;
        // index_concurrently_create_copy: the copy keeps the columns' statistics targets
        let targets: std::collections::HashMap<i16, Option<i16>> = self
            .columns(old)
            .iter()
            .map(|a| (a.attnum, a.attstattarget))
            .collect();
        self.update_atts(
            x,
            &mut rows,
            |a| a.attrelid == new,
            |a, e| {
                e.set(
                    "attstattarget",
                    targets.get(&a.attnum).copied().flatten().and_then(int2),
                )
            },
        )?;
        let oi = self.index(old).expect("old index").clone();
        let new_rows = self.update::<PgIndex>(
            x,
            |i| i.indexrelid == old || i.indexrelid == new,
            |i, e| {
                let n = i.indexrelid == new;
                e.set("indisprimary", boolean(n && oi.indisprimary));
                e.set("indisexclusion", boolean(n && oi.indisexclusion));
                e.set("indimmediate", boolean(!n || oi.indimmediate));
                e.set("indisreplident", boolean(n && oi.indisreplident));
                e.set("indisclustered", boolean(n && oi.indisclustered));
                e.set("indisvalid", boolean(n));
            },
        )?;
        rows.index.swap_in(new_rows);
        // the index's constraint and the foreign keys using it, and their triggers
        let cons = self.update::<crate::PgConstraint>(
            x,
            |c| c.conindid == old,
            |_, e| e.set("conindid", oid(new)),
        )?;
        rows.constraint.swap_in(cons);
        let trigs = self.update::<crate::PgTrigger>(
            x,
            |t| t.tgconstrindid == old,
            |_, e| e.set("tgconstrindid", oid(new)),
        )?;
        crate::tablecmds::swap_in(&mut rows.trigger, trigs, |r| r.oid);
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let swap = |v: &mut Option<Datum>| {
            let id = v.as_ref().map_or(0, |d| d.as_oid());
            if id == old {
                *v = oid(new);
            } else if id == new {
                *v = oid(old);
            }
        };
        // the comment
        let desc = self.tuple_desc(PG_DESCRIPTION);
        let loc = self.write_locator(x, PG_DESCRIPTION)?;
        for mut v in self.delete_where(x, PG_DESCRIPTION, desc.len(), |v| {
            o(v, 0) == old && o(v, 1) == PG_CLASS && v[2].as_ref().is_some_and(|d| d.as_i32() == 0)
        })? {
            v[0] = oid(new);
            self.tuple_insert(x, PG_DESCRIPTION, loc, &desc, &v)?;
        }
        // the parent index
        if oc.relispartition {
            let inh = self.update::<crate::PgInherits>(
                x,
                |i| i.inhrelid == old,
                |_, e| e.set("inhrelid", oid(new)),
            )?;
            rows.inherits.retain(|i| i.inhrelid != old);
            rows.inherits.extend(inh);
        }
        // changeDependenciesOf / changeDependenciesOn, both ways
        let desc = self.tuple_desc(PG_DEPEND);
        let loc = self.write_locator(x, PG_DEPEND)?;
        let ours = |v: &[Option<Datum>], c: usize| {
            o(v, c) == PG_CLASS && (o(v, c + 1) == old || o(v, c + 1) == new)
        };
        for mut v in self.delete_where(x, PG_DEPEND, desc.len(), |v| ours(v, 0) || ours(v, 3))? {
            if o(&v, 0) == PG_CLASS {
                swap(&mut v[1]);
            }
            if o(&v, 3) == PG_CLASS {
                swap(&mut v[4]);
            }
            self.tuple_insert(x, PG_DEPEND, loc, &desc, &v)?;
        }
        x.command_counter_increment()?;
        // CopyStatistics (pgstat_copy_relation_stats: no per-index stats kept)
        let stats: Vec<crate::rawtuple::Tuple> = (self.rows.statistic.0.iter())
            .filter(|(k, _)| k.0 == old)
            .map(|(_, t)| {
                let mut t = (**t).clone();
                t[0] = oid(new);
                t
            })
            .collect();
        let snap = CatalogSnapshot::new(self.db, rows);
        if stats.is_empty() {
            return Ok(snap);
        }
        snap.put_statistics(x, stats)
    }

    /// `IndexSetParentIndex` + `ConstraintSetParentConstraint`: index
    /// `child` (of table `table`) becomes a partition of index `parent`,
    /// its constraint (if both have one) of the parent's.
    pub fn attach_index(
        &self,
        x: &Transaction,
        child: Oid,
        parent: Oid,
        table: Oid,
    ) -> Result<CatalogSnapshot> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        rows.inherits.push(w.insert_row(vec![
            ("inhrelid", oid(child)),
            ("inhparent", oid(parent)),
            ("inhseqno", int4(1)),
            ("inhdetachpending", boolean(false)),
        ])?);
        self.set_has_subclass(x, &mut rows, parent)?;
        self.update_class(x, &mut rows, child, |_, e| {
            e.set("relispartition", boolean(true))
        })?;
        w.depend((PG_CLASS, child, 0), (PG_CLASS, parent, 0), b'P')?;
        w.depend((PG_CLASS, child, 0), (PG_CLASS, table, 0), b'S')?;
        let con_of = |i: Oid| {
            self.rows
                .constraint
                .iter()
                .find(|c| c.conindid == i && matches!(c.contype, b'p' | b'u'))
                .map(|c| c.oid)
        };
        if let (Some(cc), Some(pc)) = (con_of(child), con_of(parent)) {
            let new = self.update::<crate::PgConstraint>(
                x,
                |c| c.oid == cc,
                |_, e| {
                    e.set("conparentid", oid(pc));
                    e.set("conislocal", boolean(false));
                    e.set("coninhcount", int2(1));
                },
            )?;
            rows.constraint.swap_in(new);
            w.depend((PG_CONSTRAINT, cc, 0), (PG_CONSTRAINT, pc, 0), b'P')?;
            w.depend((PG_CONSTRAINT, cc, 0), (PG_CLASS, table, 0), b'S')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `IndexSetParentIndex(child, InvalidOid)` (DETACH PARTITION): the
    /// index and its constraint are their table's own again.
    pub fn detach_index(&self, x: &Transaction, child: Oid) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_INHERITS, 1, |v| o(v, 0) == child)?;
        let mut rows = self.rows.clone();
        rows.inherits.retain(|i| i.inhrelid != child);
        self.update_class(x, &mut rows, child, |_, e| {
            e.set("relispartition", boolean(false))
        })?;
        let con = (self.rows.constraint.iter())
            .find(|c| c.conindid == child && c.conparentid != 0)
            .map(|c| c.oid);
        let dep = |v: &[Option<Datum>], class: Oid, obj: Oid| {
            o(v, 0) == class
                && o(v, 1) == obj
                && v[6]
                    .as_ref()
                    .is_some_and(|d| matches!(d.as_char(), b'P' | b'S'))
        };
        self.delete_where(x, PG_DEPEND, 7, |v| {
            dep(v, PG_CLASS, child) || con.is_some_and(|c| dep(v, PG_CONSTRAINT, c))
        })?;
        if let Some(cc) = con {
            let new = self.update::<crate::PgConstraint>(
                x,
                |c| c.oid == cc,
                |_, e| {
                    e.set("conparentid", oid(0));
                    e.set("conislocal", boolean(true));
                    e.set("coninhcount", int2(0));
                    e.set("connoinherit", boolean(true));
                },
            )?;
            rows.constraint.swap_in(new);
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Set `pg_index.indcheckxmin` (a build found a broken HOT chain).
    pub fn set_index_checkxmin(&self, x: &Transaction, index: Oid) -> Result<CatalogSnapshot> {
        let new = self.update::<PgIndex>(
            x,
            |i| i.indexrelid == index,
            |_, e| e.set("indcheckxmin", boolean(true)),
        )?;
        let mut rows = self.rows.clone();
        rows.index.swap_in(new);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// A BRIN index's `pages_per_range` reloption.
    pub fn brin_pages_per_range(&self, index: Oid) -> u32 {
        (self
            .rel(index)
            .iter()
            .flat_map(|r| r.reloptions.iter().flatten()))
        .find_map(|o| o.strip_prefix("pages_per_range=")?.parse().ok())
        .unwrap_or(storage::brin::DEFAULT_PAGES_PER_RANGE)
    }

    /// Hash index `index` stored at `loc` (its hash function's OID and
    /// fillfactor, for `hashbuildempty`).
    pub fn hash_index(&self, index: Oid, loc: RelFileLocator) -> storage::hash::HashIndex {
        let rel = self.rel(index);
        let procid = (self.index(index))
            .and_then(|i| self.opclass(*i.indclass.first()?))
            .and_then(|o| self.amproc(o.opcfamily, o.opcintype, o.opcintype, 1))
            .map_or(0, |p| p.amproc);
        storage::hash::HashIndex {
            loc,
            name: rel.map_or(String::new(), |r| r.relname.clone()),
            procid,
            fillfactor: (rel.iter().flat_map(|r| r.reloptions.iter().flatten()))
                .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
                .unwrap_or(storage::hash::HASH_DEFAULT_FILLFACTOR),
        }
    }

    /// `_bt_allequalimage`: whether every key column's opclass says equal
    /// values are bitwise equal (so deduplication is safe).
    pub fn index_allequalimage(&self, index: Oid) -> bool {
        let Some(ind) = self.index(index) else {
            return false;
        };
        if ind.indnatts != ind.indnkeyatts {
            return false;
        }
        ind.indclass.iter().enumerate().all(|(i, &opc)| {
            let Some(o) = self.opclass(opc) else {
                return false;
            };
            let Some(p) = self
                .amproc(o.opcfamily, o.opcintype, o.opcintype, 4)
                .and_then(|p| self.proc(p.amproc))
            else {
                return false;
            };
            match p.prosrc.as_str() {
                "btequalimage" => true,
                "btvarstrequalimage" => {
                    let coll = ind.indcollation.get(i).copied().unwrap_or(0);
                    self.collation(coll).is_some_and(|c| c.collisdeterministic)
                }
                _ => false,
            }
        })
    }

    /// The btree descriptor of index `index` (its relcache entry); a
    /// catalog index's is kept across snapshots while its locator holds.
    pub fn btree(&self, c: &storage::Cluster, index: Oid) -> Result<std::sync::Arc<BtIndex>> {
        if index >= storage::xact::FIRST_NORMAL_OBJECT_ID {
            return Ok(self.btree_with(c, index, &|_| Ok(None))?.into());
        }
        let cache = &self.rows.catalog_btrees.0;
        if let Some(b) = cache.get(&index)
            && b.loc == self.locator(c, index)?
        {
            return Ok(b);
        }
        let b: std::sync::Arc<BtIndex> = self.btree_with(c, index, &|_| Ok(None))?.into();
        cache.insert(index, b.clone());
        Ok(b)
    }

    /// [`Self::btree_with`] of a user index, kept for the next statement
    /// on this snapshot (catalog indexes' locators may move with the
    /// relation map, so they are built each time; so is one that needed
    /// `user`, whose comparison may hold on to these catalogs).
    pub fn btree_cached(
        &self,
        c: &storage::Cluster,
        index: Oid,
        user: &dyn Fn(Oid) -> Result<Option<types::Support>>,
    ) -> Result<BtIndex> {
        if index < storage::xact::FIRST_NORMAL_OBJECT_ID {
            return self.btree_with(c, index, user);
        }
        Ok((*self.btree_shared(c, index, user)?).clone())
    }

    /// [`Self::btree_cached`] without copying the descriptor (the planner
    /// asks for every index of every table it plans).
    pub fn btree_shared(
        &self,
        c: &storage::Cluster,
        index: Oid,
        user: &dyn Fn(Oid) -> Result<Option<types::Support>>,
    ) -> Result<std::sync::Arc<BtIndex>> {
        if index < storage::xact::FIRST_NORMAL_OBJECT_ID {
            return Ok(self.btree_with(c, index, user)?.into());
        }
        if let Some(b) = self.btrees.get(&index) {
            return Ok(b);
        }
        let asked = std::cell::Cell::new(false);
        let b: std::sync::Arc<BtIndex> = self
            .btree_with(c, index, &|p| {
                asked.set(true);
                user(p)
            })?
            .into();
        if !asked.get() {
            self.btrees.insert(index, b.clone());
        }
        Ok(b)
    }

    /// [`Self::btree`], with `user` building the comparison of an opclass
    /// whose support function 1 isn't built in (a user-defined function).
    pub fn btree_with(
        &self,
        c: &storage::Cluster,
        index: Oid,
        user: &dyn Fn(Oid) -> Result<Option<types::Support>>,
    ) -> Result<BtIndex> {
        let rel = self.rel_row(index)?;
        let ind = self
            .index(index)
            .ok_or_else(|| crate::lookup_failed(index))?;
        let heap = self.rel_row(ind.indrelid)?;
        let mut keys = Vec::new();
        for i in 0..ind.indnkeyatts as usize {
            let opc = ind.indclass[i];
            let o = self.opclass(opc).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for opclass %u", opc
                )
            })?;
            let typid = self.columns(index).get(i).map_or(0, |a| a.atttypid);
            let coll = ind.indcollation.get(i).copied().unwrap_or(0);
            let cmp = self
                .amproc(o.opcfamily, o.opcintype, o.opcintype, 1)
                .map(|p| match self.collated_builtin(p.amproc, coll) {
                    Some(f) => Ok(Some(f)),
                    None => match self.cmp_support(p.amproc, typid)? {
                        Some(f) => Ok(Some(f)),
                        None => user(p.amproc),
                    },
                })
                .transpose()?
                .flatten()
                .ok_or_else(|| {
                    error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "btree operator class \"%s\" is not supported yet", &o.opcname
                    )
                })?;
            let opt = ind.indoption.get(i).copied().unwrap_or(0);
            keys.push(KeyCol {
                cmp,
                desc: opt & INDOPTION_DESC != 0,
                nulls_first: opt & INDOPTION_NULLS_FIRST != 0,
            });
        }
        let opt = |name: &str| {
            (rel.reloptions.iter().flatten())
                .find_map(|o| o.strip_prefix(name)?.strip_prefix('=').map(String::from))
        };
        let fillfactor = opt("fillfactor")
            .and_then(|v| v.parse().ok())
            .unwrap_or(storage::nbtree::BTREE_DEFAULT_FILLFACTOR);
        let deduplicate = opt("deduplicate_items").is_none_or(|v| {
            matches!(
                v.to_ascii_lowercase().as_str(),
                "on" | "true" | "yes" | "1" | "t" | "y"
            )
        });
        let loc = self.locator(c, index)?;
        let atts: Vec<_> = self.columns(index).iter().map(|a| a.attr()).collect();
        Ok(BtIndex {
            loc,
            name: rel.relname.clone(),
            heap_name: heap.relname.clone(),
            shapes: storage::dbenc::index_shapes(c, loc.db, &atts),
            atts,
            keys,
            unique: ind.indisunique,
            nulls_not_distinct: ind.indnullsnotdistinct,
            fillfactor,
            deduplicate,
            enc: storage::dbenc::of(c, loc.db),
        })
    }

    /// `index_drop`: the index's rows; its file goes at commit.
    pub fn drop_index(&self, x: &Transaction, index: Oid) -> Result<CatalogSnapshot> {
        // A partitioned index takes its partitions along.
        if self.rel(index).is_some_and(|r| r.relkind == b'I') {
            let mut cur = CatalogSnapshot::new(self.db, self.rows.clone());
            for child in self.inheritance_children(index) {
                cur = cur.drop_index(x, child)?;
                x.command_counter_increment()?;
            }
            return cur.drop_index_rows(x, index);
        }
        let (c, loc) = (x.cluster(), self.locator(x.cluster(), index)?);
        if let Some(i) = self.index(index) {
            storage::predicate::transfer_to_heap(c, &loc, &self.locator(c, i.indrelid)?);
        }
        x.drop_storage(loc);
        self.drop_index_rows(x, index)
    }

    fn drop_index_rows(&self, x: &Transaction, index: Oid) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_INHERITS, 1, |v| o(v, 0) == index)?;
        let me = |v: &[Option<Datum>], c: usize| o(v, c) == PG_CLASS && o(v, c + 1) == index;
        self.delete_where(x, PG_CLASS, 1, |v| o(v, 0) == index)?;
        self.delete_where(x, PG_ATTRIBUTE, 1, |v| o(v, 0) == index)?;
        self.delete_where(x, PG_INDEX, 1, |v| o(v, 0) == index)?;
        self.delete_where(x, PG_STATISTIC, 1, |v| o(v, 0) == index)?;
        self.delete_where(x, PG_DEPEND, 5, |v| me(v, 0) || me(v, 3))?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o(v, 0) == self.db.oid && o(v, 1) == PG_CLASS && o(v, 2) == index
        })?;
        self.delete_where(x, PG_DESCRIPTION, 2, |v| {
            o(v, 0) == index && o(v, 1) == PG_CLASS
        })?;
        self.delete_seclabels(x, |c, i, _| c == PG_CLASS && i == index)?;
        let mut rows = self.rows.clone();
        // a DEFERRABLE constraint's unique_key_recheck trigger
        let recheck = self.proc_named("unique_key_recheck");
        let trigs: Vec<Oid> = (self.rows.trigger.iter())
            .filter(|t| t.tgconstrindid == index && t.tgfoid == recheck)
            .map(|t| t.oid)
            .collect();
        self.delete_triggers(x, &mut rows, &trigs, &[])?;
        rows.inherits.retain(|i| i.inhrelid != index);
        rows.class.retain(|c| c.oid != index);
        rows.attribute.remove_rels([index]);
        rows.index.retain(|i| i.indexrelid != index);
        rows.acls
            .retain(|k, _| !(matches!(k.0, PG_CLASS | PG_ATTRIBUTE) && k.1 == index));
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// REINDEX's catalog part (`RelationSetNewRelfilenumber` on an index):
    /// a new, empty file; the caller builds into it and updates the stats.
    /// `spc`: also move the index there (0: the database's default).
    pub fn reindex_new_file(
        &self,
        x: &Transaction,
        index: Oid,
        spc: Option<Oid>,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.set_new_relfilenode_in(x, &mut rows, index, spc)?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
