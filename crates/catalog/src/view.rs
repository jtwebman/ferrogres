//! CREATE [OR REPLACE] VIEW's catalog rows: the relation (view.c
//! `DefineVirtualRelation`, through `heap_create_with_catalog`) and its
//! `_RETURN` rule (rewriteDefine.c `InsertRule`: the pg_rewrite row, an
//! internal dependency on the view and normal ones on what the query
//! uses). DROP VIEW is `drop_table`.

use crate::ddl::*;
use crate::{CatalogSnapshot, CreateTable, PgRewrite};
use errors::Result;
use storage::{Oid, Transaction};

impl CatalogSnapshot {
    /// Create view `def` (its columns from the query) whose ON SELECT
    /// action is `action` (`nodeToString` of the query list) using the
    /// objects `refs` (`(classid, objid, objsubid)`, deduplicated).
    pub fn create_view(
        &self,
        x: &Transaction,
        def: &CreateTable,
        action: &str,
        refs: &[(Oid, Oid, i32)],
    ) -> Result<(Oid, CatalogSnapshot)> {
        let (relid, mut rows) = self.create_relation(x, def, def.kind)?;
        let w = Writer { snap: self, x };
        let rule = self.new_oid(x, |o| self.rows.rewrite.iter().any(|r| r.oid == o))?;
        rows.rewrite.push(w.insert_row::<PgRewrite>(vec![
            ("oid", oid(rule)),
            ("rulename", name("_RETURN")),
            ("ev_class", oid(relid)),
            ("ev_type", ch(b'1')),
            ("ev_enabled", ch(b'O')),
            ("is_instead", boolean(true)),
            ("ev_qual", text("<>")),
            ("ev_action", text(action)),
        ])?);
        w.depend((PG_REWRITE, rule, 0), (PG_CLASS, relid, 0), b'i')?;
        for &r in refs {
            w.depend((PG_REWRITE, rule, 0), r, b'n')?;
        }
        Ok((relid, CatalogSnapshot::new(self.db, rows)))
    }

    /// CREATE OR REPLACE VIEW of an existing view (`StoreViewQuery` with
    /// `replace`): the rule's new action and normal dependencies.
    pub fn replace_view_query(
        &self,
        x: &Transaction,
        relid: Oid,
        action: &str,
        refs: &[(Oid, Oid, i32)],
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgRewrite>(
            x,
            |r| r.ev_class == relid && r.ev_type == b'1',
            |_, e| e.set("ev_action", text(action)),
        )?;
        let Some(rule) = new.first().map(|r| r.oid) else {
            return Err(crate::lookup_failed(relid));
        };
        crate::tablecmds::swap_in(&mut rows.rewrite, new, |r| r.oid);
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_DEPEND, 7, |v| {
            o(v, 0) == PG_REWRITE
                && o(v, 1) == rule
                && v[6].as_ref().is_some_and(|d| d.as_char() == b'n')
        })?;
        let w = Writer { snap: self, x };
        for &r in refs {
            w.depend((PG_REWRITE, rule, 0), r, b'n')?;
        }
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

impl CatalogSnapshot {
    /// `SetMatViewPopulatedState`.
    pub fn set_matview_populated(
        &self,
        x: &Transaction,
        relid: Oid,
        populated: bool,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        self.update_class(x, &mut rows, relid, |_, e| {
            e.set("relispopulated", boolean(populated))
        })?;
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}

/// A rule to store (rewriteDefine.c `InsertRule`); `qual` and `action`
/// are `nodeToString` text.
#[derive(Clone, Debug, Default)]
pub struct NewRule {
    pub relid: Oid,
    pub name: String,
    /// `'1'` SELECT .. `'4'` DELETE.
    pub ev_type: u8,
    pub is_instead: bool,
    pub qual: String,
    pub action: String,
    /// What the actions use, then what the qualification uses
    /// (`recordDependencyOnExpr` of each).
    pub action_refs: Vec<(Oid, Oid, i32)>,
    pub qual_refs: Vec<(Oid, Oid, i32)>,
    /// CREATE OR REPLACE of this existing rule.
    pub replace: Option<Oid>,
}

impl CatalogSnapshot {
    /// `InsertRule` + `SetRelationRuleStatus`.
    pub fn create_rule(&self, x: &Transaction, r: &NewRule) -> Result<(Oid, CatalogSnapshot)> {
        let mut rows = self.rows.clone();
        let w = Writer { snap: self, x };
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        let rule = match r.replace {
            Some(rule) => {
                let new = self.update::<PgRewrite>(
                    x,
                    |w| w.oid == rule,
                    |_, e| {
                        e.set("ev_type", ch(r.ev_type));
                        e.set("is_instead", boolean(r.is_instead));
                        e.set("ev_qual", text(&r.qual));
                        e.set("ev_action", text(&r.action));
                    },
                )?;
                crate::tablecmds::swap_in(&mut rows.rewrite, new, |r| r.oid);
                self.delete_where(x, PG_DEPEND, 2, |v| {
                    o(v, 0) == PG_REWRITE && o(v, 1) == rule
                })?;
                rule
            }
            None => {
                let rule = self.new_oid(x, |o| self.rows.rewrite.iter().any(|r| r.oid == o))?;
                rows.rewrite.push(w.insert_row::<PgRewrite>(vec![
                    ("oid", oid(rule)),
                    ("rulename", name(&r.name)),
                    ("ev_class", oid(r.relid)),
                    ("ev_type", ch(r.ev_type)),
                    ("ev_enabled", ch(b'O')),
                    ("is_instead", boolean(r.is_instead)),
                    ("ev_qual", text(&r.qual)),
                    ("ev_action", text(&r.action)),
                ])?);
                rule
            }
        };
        let me = (PG_REWRITE, rule, 0);
        let kind = if r.ev_type == b'1' { b'i' } else { b'a' };
        w.depend(me, (PG_CLASS, r.relid, 0), kind)?;
        for &d in r.action_refs.iter().chain(&r.qual_refs) {
            w.depend(me, d, b'n')?;
        }
        if !self.rel_row(r.relid)?.relhasrules {
            self.update_class(x, &mut rows, r.relid, |_, e| {
                e.set("relhasrules", boolean(true))
            })?;
        }
        Ok((rule, CatalogSnapshot::new(self.db, rows)))
    }

    /// ALTER RULE ... RENAME TO (`RenameRewriteRule`).
    pub fn rename_rule(
        &self,
        x: &Transaction,
        rule: Oid,
        newname: &str,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgRewrite>(
            x,
            |r| r.oid == rule,
            |_, e| e.set("rulename", name(newname)),
        )?;
        crate::tablecmds::swap_in(&mut rows.rewrite, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// ALTER TABLE ENABLE/DISABLE RULE (`EnableDisableRule`).
    pub fn set_rule_enabled(
        &self,
        x: &Transaction,
        rule: Oid,
        fires: u8,
    ) -> Result<CatalogSnapshot> {
        let mut rows = self.rows.clone();
        let new = self.update::<PgRewrite>(
            x,
            |r| r.oid == rule && r.ev_enabled != fires,
            |_, e| e.set("ev_enabled", ch(fires)),
        )?;
        crate::tablecmds::swap_in(&mut rows.rewrite, new, |r| r.oid);
        Ok(CatalogSnapshot::new(self.db, rows))
    }

    /// `RemoveRewriteRuleById` for `rules`, with the pg_depend and
    /// pg_description rows about them.
    pub fn drop_rules(&self, x: &Transaction, rules: &[Oid]) -> Result<CatalogSnapshot> {
        let o = |v: &[Option<types::Datum>], i: usize| v[i].as_ref().map_or(0, |d| d.as_oid());
        self.delete_where(x, PG_REWRITE, 1, |v| rules.contains(&o(v, 0)))?;
        self.delete_where(x, PG_DEPEND, 5, |v| {
            (o(v, 0) == PG_REWRITE && rules.contains(&o(v, 1)))
                || (o(v, 3) == PG_REWRITE && rules.contains(&o(v, 4)))
        })?;
        self.delete_where(x, PG_DESCRIPTION, 2, |v| {
            o(v, 1) == PG_REWRITE && rules.contains(&o(v, 0))
        })?;
        let mut rows = self.rows.clone();
        rows.rewrite.retain(|r| !rules.contains(&r.oid));
        Ok(CatalogSnapshot::new(self.db, rows))
    }
}
