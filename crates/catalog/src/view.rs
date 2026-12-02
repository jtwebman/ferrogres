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
