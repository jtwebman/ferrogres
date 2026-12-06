//! CHECK, PRIMARY KEY and UNIQUE constraint rows (pg_constraint.c
//! `CreateConstraintEntry`, heap.c `StoreRelCheck`/`SetRelationNumChecks`/
//! `MergeWithExistingConstraint`, index.c `index_constraint_create`,
//! tablecmds.c `ATExecDropConstraint`/`ATExecValidateConstraint`).
//!
//! The query crate cooks the expressions, picks names and checks for
//! conflicts; these write the rows. A deferrable constraint gets its
//! `unique_key_recheck` trigger (`CatalogSnapshot::create_index`).

use crate::ddl::*;
use crate::index::sort_deps;
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PG_TRIGGER, PgConstraint};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// A CHECK constraint, cooked.
#[derive(Clone, Debug, PartialEq)]
pub struct NewCheck {
    pub name: String,
    /// `nodeToString` of the expression.
    pub conbin: String,
    /// The columns the expression uses (`conkey`), in first-use order.
    pub conkey: Vec<i16>,
    /// What the expression uses, `(classid, objid, objsubid)`.
    pub deps: Vec<(Oid, Oid, i32)>,
    pub is_local: bool,
    pub inhcount: i16,
    pub no_inherit: bool,
    pub enforced: bool,
    pub validated: bool,
}

/// A PRIMARY KEY, UNIQUE or EXCLUDE constraint on a new or existing
/// index.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct IndexConstraint {
    pub name: String,
    pub primary: bool,
    pub deferrable: bool,
    pub initdeferred: bool,
    /// `conexclop`: the operator per key column (EXCLUDE, WITHOUT OVERLAPS).
    pub exclop: Option<Vec<Oid>>,
    /// `conperiod`: WITHOUT OVERLAPS.
    pub period: bool,
}

/// A FOREIGN KEY constraint, checked and resolved by the caller
/// (tablecmds.c `ATAddForeignKeyConstraint`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewForeignKey {
    pub name: String,
    /// The referencing table and columns.
    pub relid: Oid,
    pub fkattnum: Vec<i16>,
    /// The referenced table, its unique index and columns.
    pub pkrel: Oid,
    pub index: Oid,
    pub pkattnum: Vec<i16>,
    /// PK = FK, PK = PK and FK = FK equality operators per column.
    pub pfeqop: Vec<Oid>,
    pub ppeqop: Vec<Oid>,
    pub ffeqop: Vec<Oid>,
    /// `FKCONSTR_ACTION_*` / `FKCONSTR_MATCH_*` codes.
    pub upd_action: u8,
    pub del_action: u8,
    pub match_type: u8,
    /// ON DELETE SET NULL/DEFAULT's column list.
    pub del_set_cols: Vec<i16>,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub enforced: bool,
    pub validated: bool,
    /// `conparentid`: a partition's (or referenced partition's) copy of
    /// this constraint.
    pub parent: Oid,
    /// Which side a copy is for (tablecmds.c `addFkConstraintSides`).
    pub side: FkSide,
    /// `conperiod`: the last key column is a PERIOD.
    pub period: bool,
}

/// tablecmds.c `addFkConstraintSides`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FkSide {
    #[default]
    Both,
    Referenced,
    Referencing,
}

impl NewForeignKey {
    /// The definition stored in foreign key row `c` (`DeconstructFkConstraintRow`).
    pub fn from_row(c: &PgConstraint) -> NewForeignKey {
        NewForeignKey {
            name: c.conname.clone(),
            relid: c.conrelid,
            fkattnum: c.conkey.clone().unwrap_or_default(),
            pkrel: c.confrelid,
            index: c.conindid,
            pkattnum: c.confkey.clone().unwrap_or_default(),
            pfeqop: c.conpfeqop.clone().unwrap_or_default(),
            ppeqop: c.conppeqop.clone().unwrap_or_default(),
            ffeqop: c.conffeqop.clone().unwrap_or_default(),
            upd_action: c.confupdtype,
            del_action: c.confdeltype,
            match_type: c.confmatchtype,
            del_set_cols: c.confdelsetcols.clone().unwrap_or_default(),
            deferrable: c.condeferrable,
            initdeferred: c.condeferred,
            enforced: c.conenforced,
            validated: c.convalidated,
            parent: c.conparentid,
            side: FkSide::Both,
            period: c.conperiod,
        }
    }
}

/// The pg_constraint row of a CHECK, PRIMARY KEY or UNIQUE constraint.
#[allow(clippy::too_many_arguments)]
pub(crate) fn constraint_vals(
    con: Oid,
    conname: &str,
    nsp: Oid,
    contype: u8,
    (deferrable, deferred): (bool, bool),
    (enforced, validated): (bool, bool),
    relid: Oid,
    indid: Oid,
    (islocal, inhcount, noinherit): (bool, i16, bool),
    conkey: &[i16],
    conbin: Option<&str>,
) -> Vals {
    let keys: Vec<Datum> = conkey.iter().map(|&k| Datum::from_i16(k)).collect();
    vec![
        ("oid", oid(con)),
        ("conname", name(conname)),
        ("connamespace", oid(nsp)),
        ("contype", ch(contype)),
        ("condeferrable", boolean(deferrable)),
        ("condeferred", boolean(deferred)),
        ("conenforced", boolean(enforced)),
        ("convalidated", boolean(validated)),
        ("conrelid", oid(relid)),
        ("contypid", oid(0)),
        ("conindid", oid(indid)),
        ("conparentid", oid(0)),
        ("confrelid", oid(0)),
        ("confupdtype", ch(b' ')),
        ("confdeltype", ch(b' ')),
        ("confmatchtype", ch(b' ')),
        ("conislocal", boolean(islocal)),
        ("coninhcount", int2(inhcount)),
        ("connoinherit", boolean(noinherit)),
        ("conperiod", boolean(false)),
        (
            "conkey",
            (!conkey.is_empty()).then(|| make_array(21, 1, &keys, 2, b's')),
        ),
        ("confkey", None),
        ("conpfeqop", None),
        ("conppeqop", None),
        ("conffeqop", None),
        ("confdelsetcols", None),
        ("conexclop", None),
        ("conbin", conbin.and_then(text)),
    ]
}

impl CatalogSnapshot {
    /// `StoreRelCheck` + `SetRelationNumChecks`: the row, its dependencies
    /// (auto on the columns, normal on what the expression uses) and
    /// `relchecks`.
    pub fn add_check(&self, x: &Transaction, relid: Oid, c: &NewCheck) -> Result<CatalogSnapshot> {
        let rel = self.rel_row(relid)?;
        let nsp = rel.relnamespace;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let con = self.new_oid(x, |o| self.constraint(o).is_some())?;
        rows.constraint.push(w.insert_row(constraint_vals(
            con,
            &c.name,
            nsp,
            b'c',
            (false, false),
            (c.enforced, c.validated),
            relid,
            0,
            (c.is_local, c.inhcount, c.no_inherit),
            &c.conkey,
            Some(&c.conbin),
        ))?);
        let me = (PG_CONSTRAINT, con, 0);
        if c.conkey.is_empty() {
            w.depend(me, (PG_CLASS, relid, 0), b'a')?;
        }
        for &k in &c.conkey {
            w.depend(me, (PG_CLASS, relid, k as i32), b'a')?;
        }
        let mut deps = c.deps.clone();
        sort_deps(&mut deps);
        for d in deps {
            w.depend(me, d, b'n')?;
        }
        self.update_class(x, &mut rows, relid, |r, e| {
            e.set("relchecks", int2(r.relchecks + 1))
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `addFkConstraint`: the pg_constraint row and its dependencies (a
    /// copy's on its parent too). The triggers are the caller's.
    pub fn add_foreign_key(
        &self,
        x: &Transaction,
        fk: &NewForeignKey,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let rel = self.rel_row(fk.relid)?;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let con = self.new_oid(x, |o| self.constraint(o).is_some())?;
        let int2s = |v: &[i16]| {
            let d: Vec<Datum> = v.iter().map(|&k| Datum::from_i16(k)).collect();
            Some(make_array(21, 1, &d, 2, b's'))
        };
        let oids = |v: &[Oid]| {
            let d: Vec<Datum> = v.iter().map(|&k| Datum::from_oid(k)).collect();
            Some(make_array(26, 1, &d, 4, b'i'))
        };
        let mut vals = constraint_vals(
            con,
            &fk.name,
            rel.relnamespace,
            b'f',
            (fk.deferrable, fk.initdeferred),
            (fk.enforced, fk.validated),
            fk.relid,
            fk.index,
            match fk.parent {
                0 => (true, 0, rel.relkind != b'p'),
                _ => (false, 1, false),
            },
            &fk.fkattnum,
            None,
        );
        for (k, v) in vals.iter_mut() {
            *v = match *k {
                "confrelid" => oid(fk.pkrel),
                "conparentid" => oid(fk.parent),
                "confupdtype" => ch(fk.upd_action),
                "confdeltype" => ch(fk.del_action),
                "confmatchtype" => ch(fk.match_type),
                "confkey" => int2s(&fk.pkattnum),
                "conpfeqop" => oids(&fk.pfeqop),
                "conppeqop" => oids(&fk.ppeqop),
                "conffeqop" => oids(&fk.ffeqop),
                "confdelsetcols" if !fk.del_set_cols.is_empty() => int2s(&fk.del_set_cols),
                "conperiod" => boolean(fk.period),
                _ => continue,
            };
        }
        rows.constraint.push(w.insert_row(vals)?);
        let me = (PG_CONSTRAINT, con, 0);
        let mut auto: Vec<(Oid, Oid, i32)> = fk
            .fkattnum
            .iter()
            .map(|&k| (PG_CLASS, fk.relid, k as i32))
            .collect();
        sort_deps(&mut auto);
        for d in auto {
            w.depend(me, d, b'a')?;
        }
        let mut normal: Vec<(Oid, Oid, i32)> = fk
            .pkattnum
            .iter()
            .map(|&k| (PG_CLASS, fk.pkrel, k as i32))
            .collect();
        normal.push((PG_CLASS, fk.index, 0));
        for i in 0..fk.pfeqop.len() {
            for op in [fk.pfeqop[i], fk.ppeqop[i], fk.ffeqop[i]] {
                normal.push((crate::PG_OPERATOR, op, 0));
            }
        }
        sort_deps(&mut normal);
        for d in normal {
            w.depend(me, d, b'n')?;
        }
        if fk.parent != 0 {
            let p = (PG_CONSTRAINT, fk.parent, 0);
            match fk.side {
                FkSide::Referenced => w.depend(me, p, b'i')?,
                _ => {
                    w.depend(me, p, b'P')?;
                    w.depend(me, (PG_CLASS, fk.relid, 0), b'S')?;
                }
            }
        }
        Ok((con, CatalogSnapshot::new(self.db, rows)))
    }

    /// `createForeignKeyActionTriggers` + `createForeignKeyCheckTriggers`
    /// for constraint `con` of a plain pair of tables (ALTER CONSTRAINT
    /// ... ENFORCED).
    pub fn create_fk_triggers(
        &self,
        x: &Transaction,
        fk: &NewForeignKey,
        con: Oid,
    ) -> Result<CatalogSnapshot> {
        let (_, snap) = self.create_fk_action_triggers(x, fk, con, (0, 0))?;
        Ok(snap.create_fk_check_triggers(x, fk, con, (0, 0))?.1)
    }

    /// `createForeignKeyActionTriggers`: the ON DELETE and ON UPDATE
    /// triggers on `fk.pkrel` (copies of `parents`' if set); their OIDs.
    pub fn create_fk_action_triggers(
        &self,
        x: &Transaction,
        fk: &NewForeignKey,
        con: Oid,
        parents: (Oid, Oid),
    ) -> Result<((Oid, Oid), CatalogSnapshot)> {
        self.fk_triggers(x, fk, con, true, parents)
    }

    /// `createForeignKeyCheckTriggers`: the INSERT and UPDATE triggers on
    /// `fk.relid`; their OIDs.
    pub fn create_fk_check_triggers(
        &self,
        x: &Transaction,
        fk: &NewForeignKey,
        con: Oid,
        parents: (Oid, Oid),
    ) -> Result<((Oid, Oid), CatalogSnapshot)> {
        self.fk_triggers(x, fk, con, false, parents)
    }

    fn fk_triggers(
        &self,
        x: &Transaction,
        fk: &NewForeignKey,
        con: Oid,
        action_side: bool,
        parents: (Oid, Oid),
    ) -> Result<((Oid, Oid), CatalogSnapshot)> {
        let mut snap = CatalogSnapshot::new(self.db, self.rows.clone());
        // trigger.h TRIGGER_TYPE_ROW, _INSERT, _DELETE, _UPDATE (AFTER = 0)
        const ROW: i16 = 1;
        const INSERT: i16 = 4;
        const DELETE: i16 = 8;
        const UPDATE: i16 = 16;
        let action = |a: u8, del: bool| match a {
            b'r' => (
                if del {
                    "RI_FKey_restrict_del"
                } else {
                    "RI_FKey_restrict_upd"
                },
                false,
            ),
            b'c' => (
                if del {
                    "RI_FKey_cascade_del"
                } else {
                    "RI_FKey_cascade_upd"
                },
                false,
            ),
            b'n' => (
                if del {
                    "RI_FKey_setnull_del"
                } else {
                    "RI_FKey_setnull_upd"
                },
                false,
            ),
            b'd' => (
                if del {
                    "RI_FKey_setdefault_del"
                } else {
                    "RI_FKey_setdefault_upd"
                },
                false,
            ),
            _ => (
                if del {
                    "RI_FKey_noaction_del"
                } else {
                    "RI_FKey_noaction_upd"
                },
                true,
            ),
        };
        let (del_fn, del_defer) = action(fk.del_action, true);
        let (upd_fn, upd_defer) = action(fk.upd_action, false);
        let all = [
            (
                fk.pkrel,
                fk.relid,
                "RI_ConstraintTrigger_a",
                del_fn,
                DELETE,
                del_defer,
            ),
            (
                fk.pkrel,
                fk.relid,
                "RI_ConstraintTrigger_a",
                upd_fn,
                UPDATE,
                upd_defer,
            ),
            (
                fk.relid,
                fk.pkrel,
                "RI_ConstraintTrigger_c",
                "RI_FKey_check_ins",
                INSERT,
                true,
            ),
            (
                fk.relid,
                fk.pkrel,
                "RI_ConstraintTrigger_c",
                "RI_FKey_check_upd",
                UPDATE,
                true,
            ),
        ];
        let trigs = if action_side { &all[..2] } else { &all[2..] };
        let mut made = [0; 2];
        for (k, &(on, other, tname, func, event, defer)) in trigs.iter().enumerate() {
            let t = crate::NewTrigger {
                relid: on,
                name: tname.into(),
                funcoid: snap.proc_named(func),
                tgtype: ROW | event,
                constrrelid: other,
                deferrable: defer && fk.deferrable,
                initdeferred: defer && fk.initdeferred,
                internal_for: con,
                constrindid: fk.index,
                parent: if k == 0 { parents.0 } else { parents.1 },
                ..Default::default()
            };
            let (o, next) = snap.create_trigger(x, &t)?;
            made[k] = o;
            snap = next;
            x.command_counter_increment()?;
        }
        Ok(((made[0], made[1]), snap))
    }

    /// `ConstraintSetParentConstraint`: foreign key `con` becomes a copy
    /// of `parent` on partition `table`, or (`parent` 0) its table's own.
    pub fn set_fk_parent(
        &self,
        x: &Transaction,
        con: Oid,
        parent: Oid,
        table: Oid,
    ) -> Result<CatalogSnapshot> {
        let c = self
            .constraint(con)
            .ok_or_else(|| crate::lookup_failed(con))?;
        let inh = c.coninhcount + if parent != 0 { 1 } else { -1 };
        let new = self.update::<PgConstraint>(
            x,
            |c| c.oid == con,
            |_, e| {
                e.set("conislocal", boolean(parent == 0));
                e.set("coninhcount", int2(inh));
                e.set("conparentid", oid(parent));
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.constraint, new, |r| r.oid);
        let w = Writer { snap: self, x };
        let me = (PG_CONSTRAINT, con, 0);
        if parent != 0 {
            w.depend(me, (PG_CONSTRAINT, parent, 0), b'P')?;
            w.depend(me, (PG_CLASS, table, 0), b'S')?;
        } else {
            let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
            self.delete_where(x, PG_DEPEND, 7, |v| {
                o(v, 0) == PG_CONSTRAINT
                    && o(v, 1) == con
                    && v[6]
                        .as_ref()
                        .is_some_and(|d| matches!(d.as_char(), b'P' | b'S'))
            })?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `TriggerSetParentTrigger(.., parent, table)` (attaching a partition's
    /// foreign key to its parent's).
    pub fn set_trigger_parent(
        &self,
        x: &Transaction,
        trig: Oid,
        parent: Oid,
        table: Oid,
    ) -> Result<CatalogSnapshot> {
        if parent == 0 {
            return self.detach_triggers(x, &[trig]);
        }
        let new = self.update::<crate::PgTrigger>(
            x,
            |t| t.oid == trig,
            |_, e| e.set("tgparentid", oid(parent)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.trigger, new, |r| r.oid);
        let w = Writer { snap: self, x };
        w.depend((PG_TRIGGER, trig, 0), (PG_TRIGGER, parent, 0), b'P')?;
        w.depend((PG_TRIGGER, trig, 0), (PG_CLASS, table, 0), b'S')?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Delete triggers `trigs` (`DropForeignKeyConstraintTriggers`).
    pub fn drop_triggers(&self, x: &Transaction, trigs: &[Oid]) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.delete_triggers(x, &mut rows, trigs, &[])?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// Change a constraint's inheritance state and flags (what merging a
    /// definition into an existing constraint does).
    pub fn set_constraint_state(
        &self,
        x: &Transaction,
        con: Oid,
        (islocal, inhcount, noinherit): (bool, i16, bool),
        enforce: bool,
    ) -> Result<CatalogSnapshot> {
        let new = self.update::<PgConstraint>(
            x,
            |c| c.oid == con,
            |_, e| {
                e.set("conislocal", boolean(islocal));
                e.set("coninhcount", int2(inhcount));
                e.set("connoinherit", boolean(noinherit));
                if enforce {
                    e.set("conenforced", boolean(true));
                    e.set("convalidated", boolean(true));
                }
            },
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.constraint, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// VALIDATE CONSTRAINT's catalog part (`convalidated`).
    pub fn validate_constraint(&self, x: &Transaction, con: Oid) -> Result<CatalogSnapshot> {
        self.set_convalidated(x, con, true)
    }

    /// Set `convalidated` (false: a NOT VALID not-null constraint).
    pub fn set_convalidated(&self, x: &Transaction, con: Oid, v: bool) -> Result<CatalogSnapshot> {
        let new = self.update::<PgConstraint>(
            x,
            |c| c.oid == con,
            |_, e| e.set("convalidated", boolean(v)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.constraint, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveConstraintById` + `index_drop` of a CHECK, PRIMARY KEY or
    /// UNIQUE constraint: the row, its dependencies and comments, the
    /// index it owns, `relchecks`.
    pub fn drop_constraint(&self, x: &Transaction, con: Oid) -> Result<CatalogSnapshot> {
        // a partition's copy of a foreign key dropped already
        let Some(c) = self.constraint(con).cloned() else {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        };
        let mut rows = self.rows.clone();
        if c.contype == b'f' {
            // its partitions' copies (PARTITION and INTERNAL dependencies)
            let all = self.fk_and_copies(con);
            // the RI triggers on both tables (internal to the constraints)
            let trigs: Vec<Oid> = (self.rows.trigger.iter())
                .filter(|t| all.contains(&t.tgconstraint))
                .map(|t| t.oid)
                .collect();
            self.delete_triggers(x, &mut rows, &trigs, &[])?;
            for &k in all.iter().rev() {
                self.remove_constraint(x, &mut rows, k)?;
            }
        } else {
            self.remove_constraint(x, &mut rows, con)?;
        }
        if c.contype == b'c' && c.contypid == 0 {
            self.update_class(x, &mut rows, c.conrelid, |r, e| {
                e.set("relchecks", int2(r.relchecks - 1))
            })?;
        }
        let snap = CatalogSnapshot::new(self.db, rows);
        if c.conindid != 0 && c.contype != b'f' {
            return snap.drop_index(x, c.conindid);
        }
        Ok(snap)
    }

    /// Constraint `con` and the copies made from it, recursively.
    pub fn fk_and_copies(&self, con: Oid) -> Vec<Oid> {
        let mut all = vec![con];
        let mut i = 0;
        while i < all.len() {
            let p = all[i];
            all.extend(
                (self.rows.constraint.iter())
                    .filter(|k| k.conparentid == p)
                    .map(|k| k.oid),
            );
            i += 1;
        }
        all
    }

    /// `index_constraint_create` for an existing unique index (ADD
    /// CONSTRAINT ... USING INDEX): the index's automatic dependencies go,
    /// it is renamed to the constraint's name and marked primary or
    /// deferrable as asked.
    pub fn constraint_using_index(
        &self,
        x: &Transaction,
        index: Oid,
        c: &IndexConstraint,
    ) -> Result<CatalogSnapshot> {
        let ind = self
            .index(index)
            .ok_or_else(|| crate::lookup_failed(index))?
            .clone();
        let rel = self.rel_row(ind.indrelid)?;
        let nsp = rel.relnamespace;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        // REMOVE_OLD_DEPS
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_CLASS
                && o(v, 1) == index
                && o(v, 3) == PG_CLASS
                && v[6].as_ref().is_some_and(|d| d.as_char() == b'a')
        })?;
        let con = self.new_oid(x, |o| self.constraint(o).is_some())?;
        let keys: Vec<i16> = ind.indkey[..ind.indnkeyatts as usize].to_vec();
        rows.constraint.push(w.insert_row(constraint_vals(
            con,
            &c.name,
            nsp,
            if c.primary { b'p' } else { b'u' },
            (c.deferrable, c.initdeferred),
            (true, true),
            ind.indrelid,
            index,
            (true, 0, true),
            &keys,
            None,
        ))?);
        let me = (PG_CONSTRAINT, con, 0);
        for &k in &ind.indkey {
            w.depend(me, (PG_CLASS, ind.indrelid, k as i32), b'a')?;
        }
        w.depend((PG_CLASS, index, 0), me, b'i')?;
        let new = self.update::<crate::PgIndex>(
            x,
            |i| i.indexrelid == index,
            |_, e| {
                if c.primary {
                    e.set("indisprimary", boolean(true));
                }
                if c.deferrable {
                    e.set("indimmediate", boolean(false));
                }
            },
        )?;
        swap_in(&mut rows.index, new, |r| r.indexrelid);
        let mut snap = CatalogSnapshot::new(self.db, rows);
        if c.deferrable {
            x.command_counter_increment()?;
            snap = snap.unique_recheck_trigger(x, index, c)?;
        }
        if c.name != self.rel_row(index)?.relname {
            return snap.rename_relation(x, index, &c.name);
        }
        Ok(snap)
    }
}
