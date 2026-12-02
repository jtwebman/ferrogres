//! pg_statistic_ext rows (commands/statscmds.c `CreateStatistics`,
//! `AlterStatistics`, `RemoveStatisticsById`) and ALTER STATISTICS's
//! RENAME / OWNER TO / SET SCHEMA. The query crate resolves and checks;
//! these write the rows.

use crate::ddl::*;
use crate::opcmds::{o_, owner_dep};
use crate::rows::make_array;
use crate::tablecmds::swap_in;
use crate::typecmds::DropPlan;
use crate::{CatalogSnapshot, PgStatisticExt};
use errors::Result;
use storage::{Oid, Transaction};
use types::Datum;

/// `pg_statistic_ext`'s OID (`StatisticExtRelationId`).
pub const PG_STATISTIC_EXT: Oid = 3381;
/// `pg_statistic_ext_data`'s OID (`StatisticExtDataRelationId`).
pub const PG_STATISTIC_EXT_DATA: Oid = 3429;

/// A statistics object to create.
#[derive(Clone, Debug, Default)]
pub struct NewStatExt {
    pub relid: Oid,
    pub name: String,
    pub namespace: Oid,
    pub owner: Oid,
    /// Sorted column numbers.
    pub keys: Vec<i16>,
    /// `d`, `f`, `m`, `e` in that order.
    pub kinds: Vec<u8>,
    /// `nodeToString` of the expression list.
    pub exprs: Option<String>,
    /// Dependencies of the expressions (`recordDependencyOnSingleRelExpr`),
    /// with their dependency type.
    pub expr_refs: Vec<((Oid, Oid, i32), u8)>,
}

impl CatalogSnapshot {
    /// `CreateStatistics`: the row and its dependencies.
    pub fn store_statext(&self, x: &Transaction, s: &NewStatExt) -> Result<(Oid, CatalogSnapshot)> {
        let w = Writer { snap: self, x };
        let mut rows = self.rows.clone();
        let id = self.new_oid(x, |o| self.rows.statistic_ext.iter().any(|r| r.oid == o))?;
        let keys: Vec<Datum> = s.keys.iter().map(|&k| Datum::from_i16(k)).collect();
        let kinds: Vec<Datum> = s.kinds.iter().map(|&k| Datum::from_char(k)).collect();
        rows.statistic_ext.push(w.insert_row::<PgStatisticExt>(vec![
            ("oid", oid(id)),
            ("stxrelid", oid(s.relid)),
            ("stxname", name(&s.name)),
            ("stxnamespace", oid(s.namespace)),
            ("stxowner", oid(s.owner)),
            ("stxkeys", Some(make_array(21, 0, &keys, 2, b's'))),
            ("stxstattarget", None),
            ("stxkind", Some(make_array(18, 1, &kinds, 1, b'c'))),
            ("stxexprs", s.exprs.as_deref().and_then(text)),
        ])?);
        let me = (PG_STATISTIC_EXT, id, 0);
        for &k in &s.keys {
            w.depend(me, (PG_CLASS, s.relid, k as i32), b'a')?;
        }
        if s.keys.is_empty() {
            w.depend(me, (PG_CLASS, s.relid, 0), b'a')?;
        }
        for &(r, t) in &s.expr_refs {
            w.depend(me, r, t)?;
        }
        w.depend(me, (PG_NAMESPACE, s.namespace, 0), b'n')?;
        owner_dep(&w, PG_STATISTIC_EXT, id, s.owner)?;
        Ok((id, CatalogSnapshot::new(self.db, rows)))
    }

    /// Set these pg_class columns of `relid` (the statistics restore
    /// functions' update).
    pub fn update_rel_columns(
        &self,
        x: &Transaction,
        relid: Oid,
        cols: &[(&'static str, Option<Datum>)],
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| {
            for (c, v) in cols {
                e.set(c, v.clone());
            }
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER STATISTICS ... SET STATISTICS.
    pub fn set_statext_target(
        &self,
        x: &Transaction,
        id: Oid,
        target: Option<i16>,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgStatisticExt>(
            x,
            |r| r.oid == id,
            |_, e| e.set("stxstattarget", target.and_then(int2)),
        )?;
        swap_in(&mut rows.statistic_ext, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// RENAME / OWNER TO / SET SCHEMA: set these columns, and move the
    /// dependencies that follow.
    pub fn alter_statext(&self, x: &Transaction, id: Oid, vals: &Vals) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let old = self
            .statext(id)
            .ok_or_else(|| crate::lookup_failed(id))?
            .clone();
        let new: PgStatisticExt = self.update_catalog_row(x, PG_STATISTIC_EXT, id, vals)?;
        let w = Writer { snap: self, x };
        if new.stxnamespace != old.stxnamespace {
            self.delete_where(x, PG_DEPEND, 6, |v| {
                o_(v, 0) == PG_STATISTIC_EXT
                    && o_(v, 1) == id
                    && o_(v, 3) == PG_NAMESPACE
                    && o_(v, 4) == old.stxnamespace
            })?;
            w.depend(
                (PG_STATISTIC_EXT, id, 0),
                (PG_NAMESPACE, new.stxnamespace, 0),
                b'n',
            )?;
        }
        if new.stxowner != old.stxowner {
            self.delete_where(x, PG_SHDEPEND, 7, |v| {
                o_(v, 0) == self.db.oid
                    && o_(v, 1) == PG_STATISTIC_EXT
                    && o_(v, 2) == id
                    && v[6].as_ref().map(|d| d.as_char()) == Some(b'o')
            })?;
            owner_dep(&w, PG_STATISTIC_EXT, id, new.stxowner)?;
        }
        crate::opcmds::replace(&mut rows.statistic_ext, |r| r.oid == id, new);
        x.command_counter_increment()?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveStatisticsById` of the dropped objects in `plan` (and
    /// their data rows).
    pub(crate) fn drop_statext_objects(
        &self,
        x: &Transaction,
        plan: &DropPlan,
    ) -> Result<CatalogSnapshot> {
        let ids: Vec<Oid> = (plan.objects.iter())
            .filter(|p| p.0.0 == PG_STATISTIC_EXT && p.0.2 == 0)
            .map(|p| p.0.1)
            .collect();
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        self.delete_statext_rows(x, &ids)
    }

    pub fn drop_statexts(&self, x: &Transaction, ids: &[Oid]) -> Result<CatalogSnapshot> {
        if ids.is_empty() {
            return Ok(CatalogSnapshot::new(self.db, self.rows.clone()));
        }
        let snap = self.delete_statext_rows(x, ids)?;
        self.delete_where(x, PG_DEPEND, 2, |v| {
            o_(v, 0) == PG_STATISTIC_EXT && ids.contains(&o_(v, 1))
        })?;
        self.delete_where(x, PG_SHDEPEND, 3, |v| {
            o_(v, 0) == self.db.oid && o_(v, 1) == PG_STATISTIC_EXT && ids.contains(&o_(v, 2))
        })?;
        self.delete_where(x, PG_DESCRIPTION, 2, |v| {
            o_(v, 1) == PG_STATISTIC_EXT && ids.contains(&o_(v, 0))
        })?;
        Ok(snap)
    }

    /// The rows only (the caller deletes the dependency rows).
    fn delete_statext_rows(&self, x: &Transaction, ids: &[Oid]) -> Result<CatalogSnapshot> {
        self.delete_where(x, PG_STATISTIC_EXT_DATA, 1, |v| ids.contains(&o_(v, 0)))?;
        self.delete_where(x, PG_STATISTIC_EXT, 1, |v| ids.contains(&o_(v, 0)))?;
        let mut rows = self.rows.clone();
        rows.statistic_ext.retain(|r| !ids.contains(&r.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
