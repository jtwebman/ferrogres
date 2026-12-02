//! pg_event_trigger rows and their dependencies (src/backend/commands/
//! event_trigger.c `insert_event_trigger_tuple`, `AlterEventTrigger`,
//! `AlterEventTriggerOwner_internal`, `RenameEventTrigger`,
//! `RemoveEventTriggerById`). Checks and name lookup are the query crate's.

use crate::ddl::*;
use crate::opcmds::owner_dep;
use crate::tablecmds::swap_in;
use crate::{CatalogSnapshot, DropPlan, PgEventTrigger};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `EventTriggerRelationId`.
pub const PG_EVENT_TRIGGER: Oid = 3466;
const PG_PROC: Oid = 1255;

fn o(v: &[Option<Datum>], i: usize) -> Oid {
    v[i].as_ref().map_or(0, |d| d.as_oid())
}

impl CatalogSnapshot {
    /// EVENTTRIGGERNAME.
    pub fn event_trigger_by_name(&self, n: &str) -> Option<&PgEventTrigger> {
        self.rows.event_trigger.iter().find(|e| e.evtname == n)
    }

    /// EVENTTRIGGEROID.
    pub fn event_trigger(&self, id: Oid) -> Option<&PgEventTrigger> {
        self.rows.event_trigger.iter().find(|e| e.oid == id)
    }

    /// `insert_event_trigger_tuple`: the row, the owner and function
    /// dependencies.
    pub fn evt_insert(
        &self,
        x: &Transaction,
        trigname: &str,
        event: &str,
        owner: Oid,
        funcoid: Oid,
        tags: &[String],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let id = self.new_oid(x, |i| self.event_trigger(i).is_some())?;
        let row: PgEventTrigger = w.insert_row(vec![
            ("oid", oid(id)),
            ("evtname", name(trigname)),
            ("evtevent", name(event)),
            ("evtowner", oid(owner)),
            ("evtfoid", oid(funcoid)),
            ("evtenabled", ch(b'O')),
            ("evttags", text_array(tags)),
        ])?;
        owner_dep(&w, PG_EVENT_TRIGGER, id, owner)?;
        w.depend((PG_EVENT_TRIGGER, id, 0), (PG_PROC, funcoid, 0), b'n')?;
        let mut rows = self.rows.clone();
        rows.event_trigger.push(row);
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// ALTER EVENT TRIGGER ENABLE/DISABLE.
    pub fn evt_set_enabled(&self, x: &Transaction, id: Oid, c: u8) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgEventTrigger>(x, |r| r.oid == id, |_, e| e.set("evtenabled", ch(c)))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.event_trigger, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RenameEventTrigger`'s update.
    pub fn evt_rename(&self, x: &Transaction, id: Oid, n: &str) -> Result<CatalogSnapshot> {
        let new =
            self.update::<PgEventTrigger>(x, |r| r.oid == id, |_, e| e.set("evtname", name(n)))?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.event_trigger, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `AlterEventTriggerOwner_internal`: the owner and its dependency.
    pub fn evt_set_owner(&self, x: &Transaction, id: Oid, owner: Oid) -> Result<CatalogSnapshot> {
        let new = self.update::<PgEventTrigger>(
            x,
            |r| r.oid == id,
            |_, e| e.set("evtowner", oid(owner)),
        )?;
        let mut rows = self.rows.clone();
        swap_in(&mut rows.event_trigger, new, |r| r.oid);
        self.delete_where(x, PG_SHDEPEND, 7, |v| {
            o(v, 0) == self.db.oid
                && o(v, 1) == PG_EVENT_TRIGGER
                && o(v, 2) == id
                && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
        })?;
        owner_dep(&Writer { snap: self, x }, PG_EVENT_TRIGGER, id, owner)?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// The pg_event_trigger rows of the objects in `plan`; their
    /// dependency rows go with the other dropped objects.
    pub(crate) fn drop_event_trigger_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = (plan.objects.iter())
            .filter(|p| p.0.0 == PG_EVENT_TRIGGER && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_where(x, PG_EVENT_TRIGGER, 1, |v| ids.contains(&o(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.event_trigger.retain(|r| !ids.contains(&r.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
