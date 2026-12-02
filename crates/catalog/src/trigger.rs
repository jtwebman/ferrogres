//! pg_trigger rows (commands/trigger.c `CreateTriggerFiringOn`,
//! `renametrig`, `EnableDisableTrigger`; `RemoveTriggerById` is in
//! `drop_type_objects` and `drop_table`).
//!
//! The query crate resolves names, checks the statement and cooks the WHEN
//! expression; these write the rows.

use crate::constraint::constraint_vals;
use crate::ddl::*;
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, PgTrigger};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `pg_trigger`'s OID (`TriggerRelationId`).
pub const PG_TRIGGER: Oid = 2620;
const PG_PROC: Oid = 1255;

/// A trigger to create (or, with `replace`, to write over).
#[derive(Clone, Debug, Default)]
pub struct NewTrigger {
    pub relid: Oid,
    pub name: String,
    pub funcoid: Oid,
    pub tgtype: i16,
    pub constrrelid: Oid,
    /// CREATE CONSTRAINT TRIGGER: a pg_constraint row goes with it.
    pub isconstraint: bool,
    pub deferrable: bool,
    pub initdeferred: bool,
    pub args: Vec<String>,
    /// `UPDATE OF` columns.
    pub attrs: Vec<i16>,
    /// `nodeToString` of the WHEN expression.
    pub qual: Option<String>,
    /// What the WHEN expression uses (`recordDependencyOnExpr`).
    pub qual_deps: Vec<(Oid, Oid, i32)>,
    pub oldtable: Option<String>,
    pub newtable: Option<String>,
    /// CREATE OR REPLACE of this existing trigger.
    pub replace: Option<Oid>,
    /// An internal trigger of this existing constraint (a foreign key's):
    /// named `name_OID`, `tgisinternal`, an internal dependency on the
    /// constraint instead of ones on the tables.
    pub internal_for: Oid,
    /// `tgconstrindid` (the index a foreign key uses).
    pub constrindid: Oid,
    /// A partition's copy of this partitioned table's trigger
    /// (`tgparentid`, with the PARTITION dependencies).
    pub parent: Oid,
    /// `tgenabled` (0: 'O').
    pub enabled: u8,
}

impl CatalogSnapshot {
    /// `CreateTriggerFiringOn`: the pg_trigger row (and a constraint
    /// trigger's pg_constraint row), `relhastriggers`, and the
    /// dependencies.
    pub fn create_trigger(
        &self,
        x: &Transaction,
        t: &NewTrigger,
    ) -> Result<(Oid, CatalogSnapshot)> {
        let rel = self.rel_row(t.relid)?;
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let mut con = 0;
        if t.isconstraint {
            con = self.new_oid(x, |o| self.constraint(o).is_some())?;
            rows.constraint.push(w.insert_row(constraint_vals(
                con,
                &t.name,
                rel.relnamespace,
                b't',
                (t.deferrable, t.initdeferred),
                (true, true),
                t.relid,
                0,
                (true, 0, true),
                &[],
                None,
            ))?);
            w.depend((PG_CONSTRAINT, con, 0), (PG_CLASS, t.relid, 0), b'a')?;
        }
        let trig = match t.replace {
            Some(o) => o,
            None => self.new_oid(x, |o| self.trigger(o).is_some())?,
        };
        let internal = t.internal_for != 0;
        if internal {
            con = t.internal_for;
        }
        let tgname = match internal {
            true => format!("{}_{}", t.name, trig),
            false => t.name.clone(),
        };
        let mut args = Vec::new();
        for a in &t.args {
            args.extend_from_slice(a.as_bytes());
            args.push(0);
        }
        let attrs: Vec<Datum> = t.attrs.iter().map(|&a| Datum::from_i16(a)).collect();
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        if t.replace.is_some() {
            self.delete_where(x, PG_TRIGGER, 1, |v| o(v, 0) == trig)?;
            rows.trigger.retain(|r| r.oid != trig);
        }
        rows.trigger.push(w.insert_row::<PgTrigger>(vec![
            ("oid", oid(trig)),
            ("tgrelid", oid(t.relid)),
            ("tgparentid", oid(t.parent)),
            ("tgname", name(&tgname)),
            ("tgfoid", oid(t.funcoid)),
            ("tgtype", int2(t.tgtype)),
            (
                "tgenabled",
                ch(if t.enabled == 0 { b'O' } else { t.enabled }),
            ),
            ("tgisinternal", boolean(internal)),
            ("tgconstrrelid", oid(t.constrrelid)),
            ("tgconstrindid", oid(t.constrindid)),
            ("tgconstraint", oid(con)),
            ("tgdeferrable", boolean(t.deferrable)),
            ("tginitdeferred", boolean(t.initdeferred)),
            ("tgnargs", int2(t.args.len() as i16)),
            ("tgattr", Some(make_array(21, 0, &attrs, 2, b's'))),
            ("tgargs", Some(Datum::from_bytes(args))),
            ("tgqual", t.qual.as_deref().and_then(text)),
            ("tgoldtable", t.oldtable.as_deref().and_then(name)),
            ("tgnewtable", t.newtable.as_deref().and_then(name)),
        ])?);
        if !rel.relhastriggers {
            self.update_class(x, &mut rows, t.relid, |_, e| {
                e.set("relhastriggers", boolean(true))
            })?;
        }
        if t.replace.is_some() {
            // deleteDependencyRecordsFor (keeping extension membership)
            self.delete_where(x, PG_DEPEND, 7, |v| {
                o(v, 0) == PG_TRIGGER
                    && o(v, 1) == trig
                    && v[6].as_ref().is_none_or(|d| d.as_char() != b'e')
            })?;
        }
        let me = (PG_TRIGGER, trig, 0);
        w.depend(me, (PG_PROC, t.funcoid, 0), b'n')?;
        if internal {
            w.depend(me, (PG_CONSTRAINT, con, 0), b'i')?;
        } else {
            w.depend(me, (PG_CLASS, t.relid, 0), b'a')?;
            if t.constrrelid != 0 {
                w.depend(me, (PG_CLASS, t.constrrelid, 0), b'a')?;
            }
            if con != 0 {
                w.depend((PG_CONSTRAINT, con, 0), me, b'i')?;
            }
            if t.parent != 0 {
                w.depend(me, (PG_TRIGGER, t.parent, 0), b'P')?;
                w.depend(me, (PG_CLASS, t.relid, 0), b'S')?;
            }
        }
        for &a in &t.attrs {
            w.depend(me, (PG_CLASS, t.relid, a as i32), b'n')?;
        }
        let mut deps = t.qual_deps.clone();
        crate::index::sort_deps(&mut deps);
        for d in deps {
            w.depend(me, d, b'n')?;
        }
        Ok((trig, CatalogSnapshot::new(self.db, rows)))
    }

    /// `renametrig_internal`.
    pub fn rename_trigger(
        &self,
        x: &Transaction,
        trig: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new =
            self.update::<PgTrigger>(x, |r| r.oid == trig, |_, e| e.set("tgname", name(newname)))?;
        swap_in(&mut rows.trigger, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `TriggerSetParentTrigger(.., InvalidOid, ..)` (DETACH PARTITION): the
    /// partition's copies `trigs` are its own triggers again.
    pub fn detach_triggers(&self, x: &Transaction, trigs: &[Oid]) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgTrigger>(
            x,
            |r| trigs.contains(&r.oid),
            |_, e| e.set("tgparentid", oid(0)),
        )?;
        swap_in(&mut rows.trigger, new, |r| r.oid);
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_TRIGGER
                && trigs.contains(&o(v, 1))
                && v[6]
                    .as_ref()
                    .is_some_and(|d| matches!(d.as_char(), b'P' | b'S'))
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `EnableDisableTrigger`'s update: `tgenabled` of `trigs`.
    pub fn set_triggers_enabled(
        &self,
        x: &Transaction,
        trigs: &[Oid],
        fires: u8,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgTrigger>(
            x,
            |r| trigs.contains(&r.oid) && r.tgenabled != fires,
            |_, e| e.set("tgenabled", ch(fires)),
        )?;
        swap_in(&mut rows.trigger, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveTriggerById` for `trigs` and the constraints of constraint
    /// triggers among `cons`: their rows (pg_depend is the caller's).
    pub(crate) fn delete_triggers(
        &self,
        x: &Transaction,
        rows: &mut crate::Rows,
        trigs: &[Oid],
        cons: &[Oid],
    ) -> Result<()> {
        let o = |v: &[Option<Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        if !trigs.is_empty() {
            self.delete_where(x, PG_TRIGGER, 1, |v| trigs.contains(&o(v, 0)))?;
            rows.trigger.retain(|t| !trigs.contains(&t.oid));
        }
        let tcons: Vec<Oid> = (cons.iter().copied())
            .filter(|&c| self.constraint(c).is_some_and(|c| c.contype == b't'))
            .collect();
        if !tcons.is_empty() {
            self.delete_where(x, PG_CONSTRAINT, 1, |v| tcons.contains(&o(v, 0)))?;
            rows.constraint.retain(|c| !tcons.contains(&c.oid));
        }
        // their own dependencies (on columns, which may go next)
        self.delete_where(x, PG_DEPEND, 2, |v| {
            (o(v, 0) == PG_TRIGGER && trigs.contains(&o(v, 1)))
                || (o(v, 0) == PG_CONSTRAINT && tcons.contains(&o(v, 1)))
        })?;
        Ok(())
    }
}
